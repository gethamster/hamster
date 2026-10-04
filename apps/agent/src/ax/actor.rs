//! Command/file server executed inside one isolated AX actor, never a control-plane pod.
use super::config::{Command, Output};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{Request, StatusCode},
    middleware::{self, Next},
    response::Response,
    routing::{delete, get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::PathBuf, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStdin},
    sync::Mutex,
};
type Error = StatusCode;
const MAX_OUTPUT: usize = 2 * 1024 * 1024;
struct Log {
    bytes: Vec<u8>,
    done: bool,
    overflow: bool,
}
struct Process {
    child: Mutex<Child>,
    stdin: Mutex<Option<ChildStdin>>,
    stdout: Arc<Mutex<Log>>,
    stderr: Arc<Mutex<Log>>,
    digest: String,
}
#[derive(Clone)]
pub struct Actor {
    hash: String,
    processes: Arc<Mutex<BTreeMap<String, Arc<Process>>>>,
    root: PathBuf,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Spawn {
    id: String,
    command: Command,
}
#[derive(Deserialize)]
struct FileQuery {
    path: String,
}
#[derive(Deserialize)]
struct Offset {
    #[serde(default)]
    offset: usize,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Remove {
    path: String,
    force: bool,
    recursive: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    data: Vec<u8>,
}
impl Actor {
    pub fn new(hash: String, root: PathBuf) -> anyhow::Result<Self> {
        anyhow::ensure!(
            hash.len() == 64
                && hash
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
            "actor requires a SHA256 token verifier"
        );
        Ok(Self {
            hash,
            processes: Arc::new(Mutex::new(BTreeMap::new())),
            root,
        })
    }
    fn path(&self, path: &str) -> PathBuf {
        if path.starts_with('/') {
            PathBuf::from(path)
        } else {
            self.root.join(path)
        }
    }
    async fn process(&self, id: &str) -> Result<Arc<Process>, Error> {
        self.processes
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or(StatusCode::NOT_FOUND)
    }
    pub fn router(self) -> Router {
        Router::new()
            .route("/processes", post(spawn))
            .route("/processes/{id}", delete(kill))
            .route("/processes/{id}/release", delete(release))
            .route("/processes/{id}/stdout", get(stdout))
            .route("/processes/{id}/stderr", get(stderr))
            .route("/processes/{id}/wait", get(wait))
            .route(
                "/processes/{id}/stdin",
                axum::routing::put(stdin).delete(close_stdin),
            )
            .route("/files", get(read).put(write).delete(remove))
            .layer(DefaultBodyLimit::max(64 * 1024 * 1024))
            .layer(middleware::from_fn_with_state(self.clone(), authorize))
            .route("/", get(|| async { StatusCode::NO_CONTENT }))
            .route("/healthz", get(|| async { StatusCode::NO_CONTENT }))
            .route(
                "/readyz",
                get(|| async {
                    metadata_ready("http://127.0.0.1:8080/readyz?check=workspace").await
                }),
            )
            .with_state(self)
    }
}
// AX owns workspace preparation. Its fixed task runner serves private metadata
// on 8080; the actor exposes only its readiness status on the template's port 80.
pub(super) async fn metadata_ready(url: &str) -> StatusCode {
    let client = match reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .build()
    {
        Ok(client) => client,
        Err(_) => return StatusCode::SERVICE_UNAVAILABLE,
    };
    match client.get(url).send().await {
        Ok(response) if response.status() == StatusCode::OK => StatusCode::OK,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
}
async fn authorize(
    State(actor): State<Actor>,
    request: Request<axum::body::Body>,
    next: Next,
) -> Result<Response, Error> {
    let token = request
        .headers()
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let hash = super::rpc::hex(&Sha256::digest(token.as_bytes()));
    if hash
        .bytes()
        .zip(actor.hash.bytes())
        .fold(0u8, |difference, (left, right)| difference | (left ^ right))
        != 0
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(next.run(request).await)
}
async fn collect<R: tokio::io::AsyncRead + Unpin>(mut input: R, log: Arc<Mutex<Log>>) {
    let mut chunk = [0; 8192];
    loop {
        match input.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(length) => {
                let mut output = log.lock().await;
                let left = MAX_OUTPUT.saturating_sub(output.bytes.len());
                output.bytes.extend_from_slice(&chunk[..length.min(left)]);
                output.overflow |= length > left;
            }
        }
    }
    log.lock().await.done = true;
}
async fn spawn(State(actor): State<Actor>, Json(body): Json<Spawn>) -> Result<Json<Value>, Error> {
    uuid::Uuid::parse_str(&body.id).map_err(|_| StatusCode::BAD_REQUEST)?;
    let digest = super::rpc::hex(&Sha256::digest(
        serde_json::to_vec(&body.command).map_err(|_| StatusCode::BAD_REQUEST)?,
    ));
    let receipts = actor.root.join(".system-ax-process-receipts");
    let receipt = receipts.join(&body.id);
    let mut processes = actor.processes.lock().await;
    if let Some(existing) = processes.get(&body.id) {
        if existing.digest != digest {
            return Err(StatusCode::CONFLICT);
        }
        return Ok(Json(json!({"id":body.id})));
    }
    if let Ok(previous) = tokio::fs::read_to_string(&receipt).await {
        return Err(if previous == digest {
            StatusCode::GONE
        } else {
            StatusCode::CONFLICT
        });
    }
    if processes.len() >= 128 {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    let mut command = tokio::process::Command::new(&body.command.cmd);
    command
        .args(&body.command.args)
        .current_dir(
            body.command
                .cwd
                .as_deref()
                .map(|path| actor.path(path))
                .unwrap_or(actor.root.clone()),
        )
        .env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("HOME", &actor.root)
        .envs(&body.command.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command.process_group(0);
    let mut child = command.spawn().map_err(|_| StatusCode::BAD_REQUEST)?;
    let input = child
        .stdin
        .take()
        .ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
    let stdout = Arc::new(Mutex::new(Log {
        bytes: vec![],
        done: false,
        overflow: false,
    }));
    let stderr = Arc::new(Mutex::new(Log {
        bytes: vec![],
        done: false,
        overflow: false,
    }));
    tokio::spawn(collect(
        child
            .stdout
            .take()
            .ok_or(StatusCode::INTERNAL_SERVER_ERROR)?,
        stdout.clone(),
    ));
    tokio::spawn(collect(
        child
            .stderr
            .take()
            .ok_or(StatusCode::INTERNAL_SERVER_ERROR)?,
        stderr.clone(),
    ));
    let process = Arc::new(Process {
        child: Mutex::new(child),
        stdin: Mutex::new(Some(input)),
        stdout,
        stderr,
        digest,
    });
    processes.insert(body.id.clone(), process.clone());
    drop(processes);
    if let Some(bytes) = body.command.stdin {
        let writer = process.clone();
        tokio::spawn(async move {
            let mut stdin = writer.stdin.lock().await;
            if let Some(mut input) = stdin.take() {
                let _ = input.write_all(&bytes).await;
            }
        });
    }
    if let Some(timeout) = body.command.timeout_ms {
        tokio::spawn(async move {
            let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout);
            loop {
                if process
                    .child
                    .lock()
                    .await
                    .try_wait()
                    .ok()
                    .flatten()
                    .is_some()
                {
                    break;
                }
                if tokio::time::Instant::now() >= deadline {
                    let _ = kill_process(&process).await;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
    }
    Ok(Json(json!({"id":body.id})))
}
async fn output(
    actor: Actor,
    id: String,
    offset: usize,
    stderr: bool,
) -> Result<Json<Output>, Error> {
    let process = actor.process(&id).await?;
    let log = if stderr {
        &process.stderr
    } else {
        &process.stdout
    };
    let log = log.lock().await;
    if log.overflow {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    if offset > log.bytes.len() {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(Json(Output {
        data: log.bytes[offset..].to_vec(),
        done: log.done,
    }))
}
async fn stdout(
    State(actor): State<Actor>,
    Path(id): Path<String>,
    Query(offset): Query<Offset>,
) -> Result<Json<Output>, Error> {
    output(actor, id, offset.offset, false).await
}
async fn stderr(
    State(actor): State<Actor>,
    Path(id): Path<String>,
    Query(offset): Query<Offset>,
) -> Result<Json<Output>, Error> {
    output(actor, id, offset.offset, true).await
}
async fn wait(State(actor): State<Actor>, Path(id): Path<String>) -> Result<Json<Value>, Error> {
    let process = actor.process(&id).await?;
    let code = process
        .child
        .lock()
        .await
        .try_wait()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map(|status| status.code().unwrap_or(137));
    Ok(Json(json!({"exitCode":code})))
}
async fn stdin(
    State(actor): State<Actor>,
    Path(id): Path<String>,
    Json(body): Json<Input>,
) -> Result<Json<Value>, Error> {
    let process = actor.process(&id).await?;
    let mut input = process.stdin.lock().await;
    input
        .as_mut()
        .ok_or(StatusCode::CONFLICT)?
        .write_all(&body.data)
        .await
        .map_err(|_| StatusCode::CONFLICT)?;
    Ok(Json(json!({"written":true})))
}
async fn close_stdin(
    State(actor): State<Actor>,
    Path(id): Path<String>,
) -> Result<Json<Value>, Error> {
    actor.process(&id).await?.stdin.lock().await.take();
    Ok(Json(json!({"closed":true})))
}
async fn kill_process(process: &Process) -> Result<(), Error> {
    let mut child = process.child.lock().await;
    if child
        .try_wait()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .is_none()
    {
        if let Some(pid) = child.id() {
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
        child
            .kill()
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    }
    Ok(())
}
async fn kill(State(actor): State<Actor>, Path(id): Path<String>) -> Result<Json<Value>, Error> {
    {
        let process = actor.process(&id).await?;
        kill_process(process.as_ref()).await?;
    };
    Ok(Json(json!({"killed":true})))
}
async fn read(State(actor): State<Actor>, Query(query): Query<FileQuery>) -> Result<Bytes, Error> {
    let path = actor.path(&query.path);
    let metadata = tokio::fs::metadata(&path).await.map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            StatusCode::NOT_FOUND
        } else {
            StatusCode::BAD_REQUEST
        }
    })?;
    if !metadata.is_file() || metadata.len() > 64 * 1024 * 1024 {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let mut bytes = Vec::new();
    tokio::fs::File::open(path)
        .await
        .map_err(|_| StatusCode::BAD_REQUEST)?
        .take(64 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    if bytes.len() > 64 * 1024 * 1024 {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    Ok(Bytes::from(bytes))
}
async fn write(
    State(actor): State<Actor>,
    Query(query): Query<FileQuery>,
    bytes: Bytes,
) -> Result<StatusCode, Error> {
    let path = actor.path(&query.path);
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|_| StatusCode::BAD_REQUEST)?;
    }
    tokio::fs::write(path, bytes)
        .await
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    Ok(StatusCode::NO_CONTENT)
}
async fn remove(
    State(actor): State<Actor>,
    Json(body): Json<Remove>,
) -> Result<Json<Value>, Error> {
    let path = actor.path(&body.path);
    let result = if body.recursive && path.is_dir() {
        tokio::fs::remove_dir_all(path).await
    } else {
        tokio::fs::remove_file(path).await
    };
    if let Err(error) = result
        && !(body.force && error.kind() == std::io::ErrorKind::NotFound)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(Json(json!({"removed":true})))
}

async fn release(State(actor): State<Actor>, Path(id): Path<String>) -> Result<Json<Value>, Error> {
    let mut processes = actor.processes.lock().await;
    if let Some(process) = processes.get(&id) {
        kill_process(process).await?;
        let directory = actor.root.join(".system-ax-process-receipts");
        tokio::fs::create_dir_all(&directory)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        // A tiny durable receipt prevents a retired operation from executing again.
        tokio::fs::write(directory.join(&id), &process.digest)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        processes.remove(&id);
    }
    Ok(Json(json!({"released":true})))
}
