//! Inspect only receive-pack's command prelude, then stream its pack unchanged.
use super::*;
use axum::body::{Body, BodyDataStream, Bytes};
use bytes::BytesMut;
use futures::{StreamExt, stream};

const MAX_PRELUDE: usize = 1024 * 1024;
const MAX_COMMANDS: usize = 4096;

pub(super) async fn receive(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    match Config::from_env() {
        Ok(config) => match receive_request(&state, &headers, body, &config, None, None).await {
            Ok(response) => response,
            Err(status) => status.into_response(),
        },
        Err(status) => status.into_response(),
    }
}

pub(super) async fn receive_request(
    state: &AppState,
    headers: &HeaderMap,
    body: Body,
    config: &Config,
    identity: Option<&ZitadelClient>,
    address: Option<&str>,
) -> Result<Response, StatusCode> {
    let headers = normalized_headers(headers)?;
    let target = receive_target(&headers)?;
    let client = transport()?;
    let caller = caller(state, &client, config, &headers, &target, address).await?;
    if !caller.write() {
        return Err(StatusCode::FORBIDDEN);
    }
    let prelude = tokio::time::timeout(Duration::from_secs(30), read_commands(body))
        .await
        .map_err(|_| StatusCode::REQUEST_TIMEOUT)??;
    if let Caller::Host(principal) = &caller
        && !only_moves_threads(&prelude)
        && is_delivery(&client, config, principal).await?
    {
        return refuse(prelude, DELIVERY_REFUSAL).await;
    }
    if let Caller::Thread(thread) = &caller
        && let Some(reason) = thread_refusal(state, thread, &prelude.updates).await?
    {
        return refuse(prelude, reason).await;
    }
    let bases = base_refs(
        state,
        target.repository.as_deref().ok_or(StatusCode::FORBIDDEN)?,
    )
    .await?;
    // Nobody deletes the base branch. A repository Studio never enrolled records no base
    // branch, so its default one, main, keeps that guard.
    let deletes_base = if bases.is_empty() {
        prelude.deletes(DEFAULT_BASE)
    } else {
        bases.iter().any(|base| prelude.deletes(base))
    };
    if deletes_base {
        return Err(StatusCode::FORBIDDEN);
    }
    let base = bases.iter().any(|base| prelude.refs.contains(base));
    let actor =
        authorize_verified(state, &headers, config, identity, &target, &caller, base).await?;
    let mut delegated = None;
    if let Some(actor) = actor {
        // A person pushes branches. Tags, other refs and `threads/*` are not theirs, and the
        // base branch moves by approving a change, except for an Admin.
        if let Some(reason) = person_refusal(&prelude) {
            return refuse(prelude, reason).await;
        }
        if base {
            if !may_push_base(state, config, actor, &target).await? {
                return refuse(prelude, BASE_REFUSAL).await;
            }
            delegated = Some(merger_authorization(&client, config).await?);
        }
    }
    let author = match &caller {
        Caller::Thread(thread) => Some(thread.actor),
        _ => actor,
    };
    if let Some(author) = author.filter(|_| !prelude.updates.is_empty()) {
        audit_attempt(
            state,
            config,
            &target,
            author,
            &prelude.updates,
            delegated.is_some(),
            &caller,
        )
        .await?;
    }
    let forwarded = member::forwarded(&headers, config, &target, &caller)?;
    let repository = target.repository.as_deref().ok_or(StatusCode::FORBIDDEN)?;
    // Releases lists keep what they read from Our Git while this number stays. It moves when
    // a push starts, so a push the client drops still counts, and again when the answer ends,
    // so a list read between the push and its end cannot keep the old state.
    let counted = !prelude.updates.is_empty();
    if counted {
        bump_refs(&state.pool, repository).await;
    }
    let response = forward(&forwarded, config, repository, prelude, delegated).await?;
    if !counted {
        return Ok(response);
    }
    let (parts, body) = response.into_parts();
    let pool = state.pool.clone();
    let repository = repository.to_owned();
    let tail = stream::once(async move {
        bump_refs(&pool, &repository).await;
    })
    .filter_map(|()| async { None::<Result<Bytes, axum::Error>> });
    Ok(Response::from_parts(
        parts,
        Body::from_stream(body.into_data_stream().chain(tail)),
    ))
}

/// Give `repository`'s refs a new version. A failure is logged only: a list then shows the
/// push after its short safety-net age.
pub async fn bump_refs(pool: &sqlx::PgPool, repository: &str) {
    if let Err(error) = sqlx::query(
        "INSERT INTO source_repository_refs(full_name,version) VALUES($1,nextval('source_repository_refs_version')) \
         ON CONFLICT (full_name) DO UPDATE SET version=nextval('source_repository_refs_version')",
    )
    .bind(repository)
    .execute(pool)
    .await
    {
        tracing::warn!(%error, "Our Git refs version could not be moved");
    }
}

const BASE_REFUSAL: &str = "The base branch changes only through a change. Push another branch, then raise it as a change on its thread.";
const THREADS_REFUSAL: &str =
    "Branches under threads/ are kept for delivery sandboxes. Push a branch with another name.";
const REF_REFUSAL: &str =
    "You can push branches only. Tags and other refs are managed by releases.";
const DELIVERY_REFUSAL: &str = "You can only create or update branches named threads/<thread-id>, and Hamster opens changes from them.";
const OTHER_BRANCH_REFUSAL: &str =
    "You can only create or update this thread's own branch, and Hamster opens a change from it.";
const IDLE_THREAD_REFUSAL: &str =
    "This thread's work has ended, so its branch takes no new commits.";

/// Whether every ref update creates or moves a thread's branch.
fn only_moves_threads(prelude: &Prelude) -> bool {
    only_moves(&prelude.updates, is_thread_branch)
}

/// Whether `name` is the branch of a thread, `threads/<thread id>` as Hamster writes it. Git
/// cannot check out a repository that has a branch below another one.
fn is_thread_branch(name: &str) -> bool {
    name.strip_prefix("refs/heads/threads/")
        .is_some_and(|thread| Uuid::parse_str(thread).is_ok_and(|id| id.to_string() == thread))
}

/// Whether every ref update creates or moves a ref that `may` accepts.
fn only_moves(updates: &[serde_json::Value], may: impl Fn(&str) -> bool) -> bool {
    updates
        .iter()
        .all(|update| !deletes(update) && update["ref"].as_str().is_some_and(&may))
}

/// Why a thread's own sign-in may not make this push: it creates or moves the thread's own
/// branch, while the thread's work goes on.
async fn thread_refusal(
    state: &AppState,
    thread: &ThreadGit,
    updates: &[serde_json::Value],
) -> Result<Option<&'static str>, StatusCode> {
    let branch = format!("refs/heads/threads/{}", thread.thread);
    if !only_moves(updates, |name| name == branch) {
        return Ok(Some(OTHER_BRANCH_REFUSAL));
    }
    let working = updates.is_empty()
        || crate::agent_access::thread_is_working(&state.pool, thread.thread)
            .await
            .map_err(unavailable)?;
    Ok((!working).then_some(IDLE_THREAD_REFUSAL))
}

/// Whether `principal` is the service whose credential coding sessions push with. A
/// credential the Git service does not know names nobody, and a service that merges is
/// Studio itself.
async fn is_delivery(
    client: &reqwest::Client,
    config: &Config,
    principal: &Principal,
) -> Result<bool, StatusCode> {
    if !config.services.contains(&principal.principal)
        || config.merge_services.contains(&principal.principal)
    {
        return Ok(false);
    }
    for authorization in &config.delivery_authorizations {
        let headers = HeaderMap::from_iter([(header::AUTHORIZATION, authorization.clone())]);
        match authenticate(client, config, &headers).await {
            Ok(delivery) if delivery.principal == principal.principal => return Ok(true),
            Ok(_) | Err(StatusCode::UNAUTHORIZED) => {}
            Err(status) => return Err(status),
        }
    }
    Ok(false)
}

/// Why a person may not push these ref updates, apart from the base branch.
fn person_refusal(prelude: &Prelude) -> Option<&'static str> {
    prelude.updates.iter().find_map(|update| {
        let name = update["ref"].as_str().unwrap_or_default();
        match name.strip_prefix("refs/heads/") {
            None => Some(REF_REFUSAL),
            Some(branch) if branch.starts_with("threads/") => Some(THREADS_REFUSAL),
            Some(_) => None,
        }
    })
}

/// Refuses the whole push in Git's own report, so Git shows the reason: every ref is
/// rejected, and with side-band the reason also prints as a `remote:` line. The pack is read
/// to its end first, because a proxy in front of Studio stops an upload once an answer
/// starts. A client that asked for no report gets a plain 403.
async fn refuse(prelude: Prelude, reason: &str) -> Result<Response, StatusCode> {
    let report = report(&prelude, reason);
    let mut stream = stream::iter([Ok::<_, axum::Error>(prelude.carry)]).chain(prelude.stream);
    let drained = tokio::time::timeout(Duration::from_secs(3600), async {
        while let Some(chunk) = stream.next().await {
            if chunk.is_err() {
                break;
            }
        }
    })
    .await;
    let Some(report) = report.filter(|_| drained.is_ok()) else {
        return Err(StatusCode::FORBIDDEN);
    };
    let mut response = Response::new(Body::from(report));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-git-receive-pack-result"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    Ok(response)
}

fn pkt(data: &[u8]) -> Vec<u8> {
    let mut line = format!("{:04x}", data.len() + 4).into_bytes();
    line.extend_from_slice(data);
    line
}

/// The receive-pack report that rejects every ref with `reason`, or `None` when the client
/// did not ask for a report.
fn report(prelude: &Prelude, reason: &str) -> Option<Vec<u8>> {
    let asked = |name: &str| prelude.capabilities.iter().any(|c| c == name);
    if !asked("report-status") && !asked("report-status-v2") {
        return None;
    }
    let mut status = pkt(b"unpack ok\n");
    for update in &prelude.updates {
        let name = update["ref"].as_str().unwrap_or_default();
        status.extend(pkt(format!("ng {name} {reason}\n").as_bytes()));
    }
    status.extend_from_slice(b"0000");
    if !asked("side-band-64k") && !asked("side-band") {
        return Some(status);
    }
    let size = if asked("side-band-64k") { 65515 } else { 995 };
    let mut out = pkt(format!("\u{2}{reason}\n").as_bytes());
    for chunk in status.chunks(size) {
        let mut band = vec![1u8];
        band.extend_from_slice(chunk);
        out.extend(pkt(&band));
    }
    out.extend_from_slice(b"0000");
    Some(out)
}

/// The base branch of a repository no enrollment names.
const DEFAULT_BASE: &str = "refs/heads/main";

/// The refs of the base branches Studio guards in `repository`: each Our Git
/// enrollment of it names one, and every one of them needs Merge Git. A repository
/// Studio never enrolled has none; humans cannot push to it (`scope`), and installation
/// services keep their host-level authority there, except to delete [`DEFAULT_BASE`].
async fn base_refs(state: &AppState, repository: &str) -> Result<Vec<String>, StatusCode> {
    sqlx::query_scalar(
        "SELECT DISTINCT 'refs/heads/'||base_branch FROM our_git_repositories WHERE full_name=$1",
    )
    .bind(repository)
    .fetch_all(&state.pool)
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}

fn normalized_headers(headers: &HeaderMap) -> Result<HeaderMap, StatusCode> {
    let original = one_header(headers, "x-original-uri")?;
    let mut result = headers.clone();
    if !original.starts_with("/git/") {
        let uri =
            HeaderValue::from_str(&format!("/git{original}")).map_err(|_| StatusCode::FORBIDDEN)?;
        result.insert("x-original-uri", uri);
    }
    Ok(result)
}

async fn merger_authorization(
    client: &reqwest::Client,
    config: &Config,
) -> Result<HeaderValue, StatusCode> {
    let token = config
        .merge_authorization
        .clone()
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let headers = HeaderMap::from_iter([(header::AUTHORIZATION, token.clone())]);
    let merger = authenticate(client, config, &headers)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    if !merger.write || !config.merge_services.contains(&merger.principal) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(token)
}

async fn audit_attempt(
    state: &AppState,
    config: &Config,
    target: &Target,
    actor: Uuid,
    updates: &[serde_json::Value],
    delegated: bool,
    caller: &Caller,
) -> Result<(), StatusCode> {
    let mut connection = state
        .pool
        .acquire()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let mut data = serde_json::json!({"repository":target.repository,"updates":updates,"delegatedMerge":delegated,"gitConnectionId":caller.connection(),"outcome":"authorized_attempt"});
    if let Caller::Thread(thread) = caller {
        data["threadId"] = serde_json::json!(thread.thread);
    }
    // Every project connecting the repository sees the push in its own audit trail.
    for (org, project, _) in scope(&mut connection, config, target).await? {
        sqlx::query("INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) VALUES($1,$2,$3,'git.push.authorized',$4)")
            .bind(org).bind(actor).bind(project)
            .bind(&data)
            .execute(&mut *connection).await.map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    }
    Ok(())
}

fn receive_target(headers: &HeaderMap) -> Result<Target, StatusCode> {
    let target = target(headers)?;
    let uri: Uri = one_header(headers, "x-original-uri")?
        .parse()
        .map_err(|_| StatusCode::FORBIDDEN)?;
    if one_header(headers, "x-original-method")? != "POST"
        || target.access != Access::Receive
        || target.repository.is_none()
        || uri.path()
            != format!(
                "/git/{}.git/git-receive-pack",
                target.repository.as_deref().unwrap_or_default()
            )
        || uri.query().is_some()
        || headers
            .get(header::CONTENT_ENCODING)
            .is_some_and(|value| value != "identity")
        || headers
            .get(header::CONTENT_TYPE)
            .is_none_or(|value| value != "application/x-git-receive-pack-request")
    {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(target)
}

struct Prelude {
    bytes: Bytes,
    carry: Bytes,
    stream: BodyDataStream,
    refs: HashSet<String>,
    updates: Vec<serde_json::Value>,
    /// What the client asked for on its first command, such as `report-status`.
    capabilities: Vec<String>,
}
impl Prelude {
    /// Whether any command deletes `name`.
    fn deletes(&self, name: &str) -> bool {
        self.updates
            .iter()
            .any(|update| update["ref"] == name && deletes(update))
    }
}

/// Whether a ref update deletes its ref: its new object ID is all zeros.
fn deletes(update: &serde_json::Value) -> bool {
    update["new"]
        .as_str()
        .is_some_and(|new| new.bytes().all(|b| b == b'0'))
}

#[derive(Default)]
struct Commands {
    bytes: BytesMut,
    cursor: usize,
    length: Option<usize>,
    refs: HashSet<String>,
    updates: Vec<serde_json::Value>,
    capabilities: Vec<String>,
}
impl Commands {
    /// Returns the unconsumed pack bytes once the command flush packet arrives.
    fn feed(&mut self, mut chunk: Bytes) -> Result<Option<Bytes>, StatusCode> {
        loop {
            let wanted = self.cursor + self.length.unwrap_or(4);
            if wanted > MAX_PRELUDE {
                return Err(StatusCode::PAYLOAD_TOO_LARGE);
            }
            let count = (wanted - self.bytes.len()).min(chunk.len());
            self.bytes.extend_from_slice(&chunk.split_to(count));
            if self.bytes.len() < wanted {
                return Ok(None);
            }
            if self.length.is_none() {
                let header = std::str::from_utf8(&self.bytes[self.cursor..wanted])
                    .map_err(|_| StatusCode::BAD_REQUEST)?;
                let length =
                    usize::from_str_radix(header, 16).map_err(|_| StatusCode::BAD_REQUEST)?;
                if length == 0 {
                    return Ok(Some(chunk));
                }
                if !(4..=65520).contains(&length) {
                    return Err(StatusCode::BAD_REQUEST);
                }
                self.length = Some(length);
            } else {
                let payload = &self.bytes[self.cursor + 4..wanted];
                let first = self.refs.is_empty();
                if first && let Some(index) = payload.iter().position(|&b| b == 0) {
                    self.capabilities = String::from_utf8_lossy(&payload[index + 1..])
                        .split_whitespace()
                        .take(64)
                        .map(str::to_owned)
                        .collect();
                }
                let parsed = command(payload, first)?;
                if let Some((old, new, name)) = parsed {
                    if self.refs.len() >= MAX_COMMANDS || !self.refs.insert(name.to_owned()) {
                        return Err(StatusCode::BAD_REQUEST);
                    }
                    self.updates
                        .push(serde_json::json!({"ref":name,"old":old,"new":new}));
                }
                self.cursor = wanted;
                self.length = None;
            }
        }
    }
}

fn command(payload: &[u8], first: bool) -> Result<Option<(&str, &str, &str)>, StatusCode> {
    let payload = payload.strip_suffix(b"\n").unwrap_or(payload);
    let command = if let Some(index) = payload.iter().position(|&b| b == 0) {
        if !first || payload[index + 1..].contains(&0) {
            return Err(StatusCode::BAD_REQUEST);
        }
        &payload[..index]
    } else {
        payload
    };
    let text = std::str::from_utf8(command).map_err(|_| StatusCode::BAD_REQUEST)?;
    let parts: Vec<_> = text.split(' ').collect();
    let oid = |value: &str| {
        matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
    };
    if parts.len() == 2 && parts[0] == "shallow" && oid(parts[1]) {
        return Ok(None);
    }
    if parts.len() != 3
        || !oid(parts[0])
        || !oid(parts[1])
        || parts[0].len() != parts[1].len()
        || (parts[0].bytes().all(|b| b == b'0') && parts[1].bytes().all(|b| b == b'0'))
        || !valid_ref(parts[2])
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(Some((parts[0], parts[1], parts[2])))
}

fn valid_ref(name: &str) -> bool {
    name.starts_with("refs/")
        && !name.ends_with(['/', '.'])
        && !name.contains(['\\', ' ', '~', '^', ':', '?', '*', '['])
        && !name.contains("..")
        && !name.contains("@{")
        && !name.bytes().any(|b| b < 32 || b == 127)
        && name
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"))
}

async fn read_commands(body: Body) -> Result<Prelude, StatusCode> {
    let mut input = body.into_data_stream();
    let mut commands = Commands::default();
    while let Some(chunk) = input.next().await {
        let chunk = chunk.map_err(|_| StatusCode::BAD_REQUEST)?;
        if let Some(carry) = commands.feed(chunk)? {
            // Git probes chunked RPC authentication with exactly one flush packet.
            // It carries no ref updates and must never borrow merge authority.
            if commands.refs.is_empty() {
                if !carry.is_empty() {
                    return Err(StatusCode::BAD_REQUEST);
                }
                while let Some(extra) = input.next().await {
                    if !extra.map_err(|_| StatusCode::BAD_REQUEST)?.is_empty() {
                        return Err(StatusCode::BAD_REQUEST);
                    }
                }
            }
            return Ok(Prelude {
                bytes: commands.bytes.freeze(),
                carry,
                stream: input,
                refs: commands.refs,
                updates: commands.updates,
                capabilities: commands.capabilities,
            });
        }
    }
    Err(StatusCode::BAD_REQUEST)
}

async fn forward(
    headers: &HeaderMap,
    config: &Config,
    repository: &str,
    prelude: Prelude,
    delegated: Option<HeaderValue>,
) -> Result<Response, StatusCode> {
    let client = streaming_transport()?;
    let url = config
        .auth_url
        .join(&format!("/{repository}.git/git-receive-pack"))
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    // The Git service starts its answer to an accepted push before it has read the
    // whole upload. A proxy in front of Studio (nginx) stops sending an upload once
    // the answer starts, and the push then never finishes. Hold an accepting answer
    // until the upload is forwarded.
    let (forwarded, upload_forwarded) = tokio::sync::oneshot::channel::<()>();
    let mut forwarded = Some(forwarded);
    let content = stream::iter([Ok::<_, axum::Error>(prelude.bytes), Ok(prelude.carry)])
        .chain(prelude.stream)
        .chain(stream::poll_fn(move |_| {
            forwarded.take();
            std::task::Poll::Ready(None)
        }));
    let mut request = client.post(url).body(reqwest::Body::wrap_stream(content));
    for name in [header::AUTHORIZATION, header::COOKIE, header::CONTENT_TYPE] {
        if delegated.is_some() && (name == header::AUTHORIZATION || name == header::COOKIE) {
            continue;
        }
        if let Some(value) = headers.get(&name) {
            request = request.header(name, value);
        }
    }
    if let Some(value) = delegated {
        request = request.header(header::AUTHORIZATION, value);
    }
    if let Some(value) = headers.get("git-protocol") {
        request = request.header("git-protocol", value);
    }
    let upstream = request
        .send()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let status = upstream.status();
    // A refusal goes back at once: the Git service may never read the rest. The wait
    // also ends when the upload is dropped unfinished.
    if status.is_success() {
        let _ = upload_forwarded.await;
    }
    let response_headers = upstream.headers().clone();
    let mut response = Response::new(Body::from_stream(upstream.bytes_stream()));
    *response.status_mut() = status;
    for name in [
        header::CONTENT_TYPE,
        header::CACHE_CONTROL,
        header::WWW_AUTHENTICATE,
    ] {
        if let Some(value) = response_headers.get(&name) {
            response.headers_mut().insert(name, value.clone());
        }
    }
    Ok(response)
}

#[cfg(test)]
#[path = "delivery_push_tests.rs"]
mod delivery_push_tests;
#[cfg(test)]
#[path = "receive_tests.rs"]
mod tests;
