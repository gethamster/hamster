//! App secrets: every secret a person saves inside the app (Slack, project secrets, provider
//! keys, Git export tokens). New secrets are encrypted into Studio's own database
//! ([`super::sealed`]) when the install gives an encryption key. A reference keeps the form it
//! was written in, and each call goes where its form says:
//!
//! - `studio-secret-<id>` is an encrypted row in Studio's database.
//! - Any other reference is in Google Secret Manager, written by earlier releases (or by an
//!   install with no key yet). An operator's installation reaches it with the Google Cloud CLI;
//!   a hosted tenant has one secret of its own (`STUDIO_PROJECT_SECRETS_SECRET`) and keeps each
//!   credential as a version of it, with the pod's own identity. These stay readable until the
//!   one-time move ([`super::secret_move`]) has switched them.
use super::*;
use base64::Engine as _;
use std::{path::PathBuf, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

fn unavailable() -> AppError {
    AppError::Unavailable("Project credential storage is unavailable.".into())
}
fn configuration() -> AppResult<(PathBuf, String)> {
    let command = studio_core::env::var("STUDIO_PROJECT_SECRETS_GCLOUD")
        .map(PathBuf::from)
        .map_err(|_| unavailable())?;
    let project =
        studio_core::env::var("STUDIO_PROJECT_SECRETS_PROJECT").map_err(|_| unavailable())?;
    if !command.is_absolute()
        || project.is_empty()
        || project.len() > 128
        || !project
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(unavailable());
    }
    Ok((command, project))
}
pub(crate) fn available() -> bool {
    super::sealed::available() || google_available()
}
pub(crate) fn google_available() -> bool {
    tenant_secret().is_some() || configuration().is_ok()
}

const SECRET_MANAGER: &str = "https://secretmanager.googleapis.com/v1";
const IDENTITY_TOKEN: &str =
    "http://169.254.169.254/computeMetadata/v1/instance/service-accounts/default/token";

/// `projects/<project>/secrets/<secret>`: the tenant's own secret, when set.
fn tenant_secret() -> Option<String> {
    let name = studio_core::env::var("STUDIO_PROJECT_SECRETS_SECRET").ok()?;
    valid_secret_name(&name).then_some(name)
}
fn valid_secret_name(name: &str) -> bool {
    let part = |value: &str| {
        !value.is_empty()
            && value.len() <= 255
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    matches!(
        name.split('/').collect::<Vec<_>>()[..],
        ["projects", project, "secrets", secret] if part(project) && part(secret)
    )
}

/// One call to the tenant's secret. A failure is logged by status only: a
/// response body can hold credential bytes.
async fn tenant_call(
    api: &str,
    identity: &str,
    method: reqwest::Method,
    path: &str,
    body: Option<Value>,
) -> AppResult<Value> {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    let client = CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_default()
    });
    let failed = |step: &'static str, status: Option<reqwest::StatusCode>| {
        tracing::warn!(step, status = ?status, "project credential storage call failed");
        unavailable()
    };
    // ponytail: one identity token per call; cache it if these calls get frequent.
    let token = client
        .get(identity)
        .header("Metadata-Flavor", "Google")
        .send()
        .await
        .map_err(|_| failed("identity", None))?;
    if !token.status().is_success() {
        return Err(failed("identity", Some(token.status())));
    }
    let token: Value = token.json().await.map_err(|_| failed("identity", None))?;
    let token = token["access_token"]
        .as_str()
        .ok_or_else(|| failed("identity", None))?;
    let mut request = client
        .request(method, format!("{api}/{path}"))
        .bearer_auth(token);
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await.map_err(|_| failed("secret", None))?;
    if !response.status().is_success() {
        return Err(failed("secret", Some(response.status())));
    }
    response.json().await.map_err(|_| failed("secret", None))
}

/// The value carries its project, so a reference cannot read another project's credential.
async fn tenant_store(
    api: &str,
    identity: &str,
    secret: &str,
    project: Uuid,
    value: &str,
) -> AppResult<String> {
    let data = base64::engine::general_purpose::STANDARD.encode(format!("{project}\n{value}"));
    let created = tenant_call(
        api,
        identity,
        reqwest::Method::POST,
        &format!("{secret}:addVersion"),
        Some(json!({"payload": {"data": data}})),
    )
    .await?;
    let version = created["name"]
        .as_str()
        .and_then(|name| name.rsplit('/').next())
        .filter(|version| !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(unavailable)?;
    Ok(format!("system-project-{project}-v{version}"))
}
fn tenant_version(project: Uuid, reference: &str) -> AppResult<&str> {
    reference
        .strip_prefix(&format!("system-project-{project}-v"))
        .filter(|version| {
            !version.is_empty()
                && version.len() <= 20
                && version.bytes().all(|b| b.is_ascii_digit())
        })
        .ok_or(AppError::Forbidden)
}
async fn tenant_read(
    api: &str,
    identity: &str,
    secret: &str,
    project: Uuid,
    reference: &str,
) -> AppResult<String> {
    let version = tenant_version(project, reference)?;
    let found = tenant_call(
        api,
        identity,
        reqwest::Method::GET,
        &format!("{secret}/versions/{version}:access"),
        None,
    )
    .await?;
    let bytes = found["payload"]["data"]
        .as_str()
        .and_then(|data| base64::engine::general_purpose::STANDARD.decode(data).ok())
        .ok_or_else(unavailable)?;
    let text = String::from_utf8(bytes).map_err(|_| unavailable())?;
    text.strip_prefix(&format!("{project}\n"))
        .map(str::to_owned)
        .ok_or(AppError::Forbidden)
}
async fn tenant_revoke(
    api: &str,
    identity: &str,
    secret: &str,
    project: Uuid,
    reference: &str,
) -> AppResult<()> {
    let version = tenant_version(project, reference)?;
    tenant_call(
        api,
        identity,
        reqwest::Method::POST,
        &format!("{secret}/versions/{version}:disable"),
        Some(json!({})),
    )
    .await
    .map(|_| ())
}

async fn run(args: &[&str], input: Option<&str>) -> AppResult<Vec<u8>> {
    let (executable, project) = configuration()?;
    // The CLI's answer is the only record of why a call failed; Studio answered 503 with
    // no reason before. Only its first error line is logged: credential bytes go to stdout.
    let failed = |step: &'static str, detail: String| {
        tracing::warn!(
            command = args.first().copied().unwrap_or_default(),
            action = args.get(2).copied().unwrap_or_default(),
            step,
            detail,
            "project credential storage call failed"
        );
        unavailable()
    };
    let mut command = Command::new(executable);
    command
        .args(args)
        .args(["--project", &project, "--quiet"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command
        .spawn()
        .map_err(|error| failed("spawn", error.kind().to_string()))?;
    let mut stdin = child.stdin.take().ok_or_else(unavailable)?;
    let mut stdout = child.stdout.take().ok_or_else(unavailable)?.take(65_537);
    let mut stderr = child.stderr.take().ok_or_else(unavailable)?.take(8192);
    let result = tokio::time::timeout(Duration::from_secs(30), async {
        let write = async {
            if let Some(value) = input {
                stdin.write_all(value.as_bytes()).await?;
            }
            drop(stdin);
            Ok::<_, std::io::Error>(())
        };
        let read = async {
            let mut bytes = Vec::new();
            stdout.read_to_end(&mut bytes).await?;
            Ok::<_, std::io::Error>(bytes)
        };
        let errors = async {
            let mut bytes = Vec::new();
            stderr.read_to_end(&mut bytes).await?;
            Ok::<_, std::io::Error>(bytes)
        };
        let (_, bytes, errors) = tokio::try_join!(write, read, errors)?;
        let status = child.wait().await?;
        Ok::<_, std::io::Error>((status, bytes, errors))
    })
    .await
    .map_err(|_| failed("timeout", "no answer in 30 seconds".into()))?
    .map_err(|error| failed("io", error.kind().to_string()))?;
    let (status, bytes, errors) = result;
    if !status.success() {
        return Err(failed(
            "exit",
            format!("{status}: {}", first_error(&errors)),
        ));
    }
    if bytes.len() > 65_536 {
        return Err(failed("oversize", String::new()));
    }
    Ok(bytes)
}

/// The CLI's first `ERROR:` line, else its last line, bounded.
fn first_error(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let line = text
        .lines()
        .find(|line| line.starts_with("ERROR:"))
        .or_else(|| text.lines().rev().find(|line| !line.trim().is_empty()))
        .unwrap_or_default();
    line.chars().take(300).collect()
}

/// Each replacement gets a fresh immutable resource; ambiguous creates can be
/// inspected by ID without overwriting any earlier credential version.
pub(crate) async fn store(project: Uuid, version: Uuid, value: &str) -> AppResult<String> {
    if super::sealed::available() || !google_available() {
        return super::sealed::store(project, version, value).await;
    }
    if let Some(secret) = tenant_secret() {
        return tenant_store(SECRET_MANAGER, IDENTITY_TOKEN, &secret, project, value).await;
    }
    let name = format!("system-project-{project}-{version}");
    run(
        &[
            "secrets",
            "create",
            &name,
            "--replication-policy=automatic",
            "--data-file=-",
            "--format=none",
        ],
        Some(value),
    )
    .await?;
    Ok(name)
}
fn validate(project: Uuid, reference: &str) -> AppResult<()> {
    let suffix = reference
        .strip_prefix(&format!("system-project-{project}-"))
        .ok_or(AppError::Forbidden)?;
    Uuid::parse_str(suffix).map_err(|_| AppError::Forbidden)?;
    Ok(())
}
/// A secret version never changes: a replacement is a new reference. Build execution reads
/// the same few references on every dependency preparation request, each a CLI process of
/// about a second, so a read is kept for a minute. Revoking a reference forgets it at once.
const READ_KEPT: Duration = Duration::from_secs(60);
type Kept = std::collections::HashMap<(Uuid, String), (std::time::Instant, String)>;
static READS: std::sync::LazyLock<std::sync::Mutex<Kept>> =
    std::sync::LazyLock::new(Default::default);

fn kept(project: Uuid, reference: &str) -> Option<String> {
    let reads = READS.lock().ok()?;
    let (at, value) = reads.get(&(project, reference.to_owned()))?;
    (at.elapsed() < READ_KEPT).then(|| value.clone())
}
fn keep(project: Uuid, reference: &str, value: &str) {
    if let Ok(mut reads) = READS.lock() {
        reads.retain(|_, (at, _)| at.elapsed() < READ_KEPT);
        if reads.len() < 256 {
            reads.insert(
                (project, reference.to_owned()),
                (std::time::Instant::now(), value.to_owned()),
            );
        }
    }
}
fn forget(project: Uuid, reference: &str) {
    if let Ok(mut reads) = READS.lock() {
        reads.remove(&(project, reference.to_owned()));
    }
}

pub(crate) async fn read(project: Uuid, reference: &str) -> AppResult<String> {
    if super::sealed::is_reference(reference) {
        return super::sealed::read(project, reference).await;
    }
    read_google(project, reference).await
}
/// Reads a reference written to Google Secret Manager.
pub(crate) async fn read_google(project: Uuid, reference: &str) -> AppResult<String> {
    if let Some(secret) = tenant_secret() {
        return tenant_read(SECRET_MANAGER, IDENTITY_TOKEN, &secret, project, reference).await;
    }
    validate(project, reference)?;
    if let Some(value) = kept(project, reference) {
        return Ok(value);
    }
    let bytes = run(
        &["secrets", "versions", "access", "1", "--secret", reference],
        None,
    )
    .await?;
    let value = String::from_utf8(bytes).map_err(|_| unavailable())?;
    keep(project, reference, &value);
    Ok(value)
}
pub(crate) async fn revoke(project: Uuid, reference: &str) -> AppResult<()> {
    if super::sealed::is_reference(reference) {
        return super::sealed::revoke(project, reference).await;
    }
    forget(project, reference);
    if let Some(secret) = tenant_secret() {
        return tenant_revoke(SECRET_MANAGER, IDENTITY_TOKEN, &secret, project, reference).await;
    }
    validate(project, reference)?;
    run(
        &[
            "secrets",
            "versions",
            "disable",
            "1",
            "--secret",
            reference,
            "--format=none",
        ],
        None,
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_cli_call_logs_its_error_line_only() {
        assert_eq!(
            first_error(
                b"Fetching\nERROR: (gcloud.secrets.versions.access) PERMISSION_DENIED: no\nmore"
            ),
            "ERROR: (gcloud.secrets.versions.access) PERMISSION_DENIED: no"
        );
        assert_eq!(first_error(b"a\nlast line\n\n"), "last line");
        assert_eq!(first_error(&[b'x'; 1000]).len(), 300);
    }

    #[test]
    fn a_read_is_kept_for_a_minute_and_a_revoke_forgets_it() {
        let project = Uuid::new_v4();
        assert_eq!(kept(project, "r"), None);
        keep(project, "r", "value");
        assert_eq!(kept(project, "r").as_deref(), Some("value"));
        assert_eq!(kept(Uuid::new_v4(), "r"), None);
        forget(project, "r");
        assert_eq!(kept(project, "r"), None);
    }
    use axum::{
        Json, Router,
        extract::{Path, State},
        http::{HeaderMap, StatusCode},
        routing::{get, post},
    };
    use std::sync::{Arc, Mutex};

    const SECRET: &str = "projects/p/secrets/tenant-demo-credentials";
    /// Stored payloads by version; `None` is a disabled version.
    type Versions = Arc<Mutex<Vec<Option<String>>>>;

    async fn secret(
        State(versions): State<Versions>,
        Path(rest): Path<String>,
        headers: HeaderMap,
        body: Option<Json<Value>>,
    ) -> Result<Json<Value>, StatusCode> {
        if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some("Bearer pod-token") {
            return Err(StatusCode::UNAUTHORIZED);
        }
        let mut versions = versions.lock().expect("versions");
        if rest == format!("{SECRET}:addVersion") {
            let data = body.ok_or(StatusCode::BAD_REQUEST)?.0["payload"]["data"]
                .as_str()
                .ok_or(StatusCode::BAD_REQUEST)?
                .to_owned();
            versions.push(Some(data));
            return Ok(Json(
                json!({"name": format!("{SECRET}/versions/{}", versions.len())}),
            ));
        }
        let (version, action) = rest
            .strip_prefix(&format!("{SECRET}/versions/"))
            .and_then(|tail| tail.split_once(':'))
            .ok_or(StatusCode::NOT_FOUND)?;
        let slot = version
            .parse::<usize>()
            .ok()
            .and_then(|n| versions.get_mut(n.wrapping_sub(1)))
            .ok_or(StatusCode::NOT_FOUND)?;
        match action {
            "access" => slot
                .clone()
                .map(|data| Json(json!({"payload": {"data": data}})))
                .ok_or(StatusCode::FAILED_DEPENDENCY),
            "disable" => {
                *slot = None;
                Ok(Json(json!({})))
            }
            _ => Err(StatusCode::NOT_FOUND),
        }
    }

    async fn google() -> (String, String) {
        let versions = Versions::default();
        let app = Router::new()
            .route(
                "/token",
                get(|headers: HeaderMap| async move {
                    assert_eq!(headers["metadata-flavor"], "Google");
                    Json(json!({"access_token": "pod-token"}))
                }),
            )
            .route("/v1/{*rest}", post(secret).get(secret))
            .with_state(versions);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let origin = format!("http://{}", listener.local_addr().expect("address"));
        tokio::spawn(async move { axum::serve(listener, app).await });
        (format!("{origin}/v1"), format!("{origin}/token"))
    }

    #[tokio::test]
    async fn a_tenant_keeps_each_credential_as_a_version_of_its_own_secret() {
        let (api, identity) = google().await;
        let (project, other) = (Uuid::new_v4(), Uuid::new_v4());
        let first = tenant_store(&api, &identity, SECRET, project, "token-one")
            .await
            .expect("store");
        let second = tenant_store(&api, &identity, SECRET, other, "token-two")
            .await
            .expect("store");
        assert_eq!(first, format!("system-project-{project}-v1"));
        assert_eq!(
            tenant_read(&api, &identity, SECRET, project, &first)
                .await
                .expect("read"),
            "token-one"
        );
        assert_eq!(
            tenant_read(&api, &identity, SECRET, other, &second)
                .await
                .expect("read"),
            "token-two"
        );

        // A reference of another project is refused, also when its version number is forged.
        assert!(matches!(
            tenant_read(&api, &identity, SECRET, project, &second).await,
            Err(AppError::Forbidden)
        ));
        let forged = format!("system-project-{project}-v2");
        assert!(matches!(
            tenant_read(&api, &identity, SECRET, project, &forged).await,
            Err(AppError::Forbidden)
        ));
        assert!(matches!(
            tenant_read(
                &api,
                &identity,
                SECRET,
                project,
                &format!("system-project-{project}-v1/../x")
            )
            .await,
            Err(AppError::Forbidden)
        ));

        tenant_revoke(&api, &identity, SECRET, project, &first)
            .await
            .expect("revoke");
        assert!(matches!(
            tenant_read(&api, &identity, SECRET, project, &first).await,
            Err(AppError::Unavailable(_))
        ));
        assert_eq!(
            tenant_read(&api, &identity, SECRET, other, &second)
                .await
                .expect("read"),
            "token-two"
        );
    }

    #[test]
    fn only_a_plain_secret_name_is_accepted() {
        assert!(valid_secret_name(SECRET));
        for name in [
            "",
            "tenant-demo",
            "projects/p/secrets/",
            "projects/p/secrets/a/versions/1",
            "projects/p/secrets/a?x",
            "projects/../secrets/a",
        ] {
            assert!(!valid_secret_name(name), "{name}");
        }
    }
}
