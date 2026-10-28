use super::{Config, Identity, Store};
use anyhow::{Result, anyhow, ensure};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use std::{
    fs::OpenOptions,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::{Arc, Mutex, mpsc},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
type Auth = Hmac<Sha256>;
pub fn token(path: &Path) -> Result<String> {
    for parent in path
        .parent()
        .ok_or_else(|| anyhow!("invalid admission credential"))?
        .ancestors()
    {
        ensure!(
            !std::fs::symlink_metadata(parent)
                .map_err(|_| anyhow!("admission credential unavailable"))?
                .file_type()
                .is_symlink(),
            "invalid admission credential"
        );
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| anyhow!("admission credential unavailable"))?;
    ensure!(file.metadata()?.is_file(), "invalid admission credential");
    let mut bytes = String::new();
    file.take(4097)
        .read_to_string(&mut bytes)
        .map_err(|_| anyhow!("invalid admission credential"))?;
    let value = bytes.trim();
    ensure!(
        (32..=4096).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_graphic()),
        "invalid admission credential"
    );
    Ok(value.into())
}
fn authorized(candidate: &str, secret: &str) -> bool {
    let Ok(mut expected) = Auth::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    let Ok(mut actual) = Auth::new_from_slice(candidate.as_bytes()) else {
        return false;
    };
    expected.update(b"system-registry-admission-v1");
    actual.update(b"system-registry-admission-v1");
    expected
        .verify_slice(&actual.finalize().into_bytes())
        .is_ok()
}
struct Request {
    method: String,
    path: String,
    authorization: String,
    body: Vec<u8>,
}
fn request(stream: &mut TcpStream) -> Result<Request> {
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 1024];
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let end = loop {
        ensure!(std::time::Instant::now() < deadline, "request timeout");
        let count = stream.read(&mut buffer)?;
        ensure!(count > 0, "incomplete request");
        bytes.extend_from_slice(&buffer[..count]);
        if let Some(index) = bytes.windows(4).position(|b| b == b"\r\n\r\n") {
            ensure!(index <= 8192, "request headers too large");
            break index + 4;
        }
        ensure!(bytes.len() <= 8192, "request headers too large");
    };
    let text = std::str::from_utf8(&bytes[..end])?;
    let mut lines = text.split("\r\n");
    let mut start = lines.next().unwrap_or("").split(' ');
    let method = start.next().unwrap_or("").to_string();
    let path = start.next().unwrap_or("").to_string();
    ensure!(
        start.next() == Some("HTTP/1.1") && start.next().is_none(),
        "invalid request"
    );
    let mut headers = std::collections::BTreeMap::new();
    for line in lines.filter(|l| !l.is_empty()) {
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| anyhow!("invalid request headers"))?;
        ensure!(
            !name.is_empty() && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'),
            "invalid request headers"
        );
        ensure!(
            headers
                .insert(name.to_ascii_lowercase(), value.trim().to_string())
                .is_none(),
            "duplicate request headers"
        );
    }
    ensure!(
        !headers.contains_key("transfer-encoding"),
        "unsupported request encoding"
    );
    let length = headers
        .get("content-length")
        .map(|s| s.parse::<usize>())
        .transpose()?
        .unwrap_or(0);
    ensure!(length <= 16384, "request body too large");
    while bytes.len() < end + length {
        ensure!(std::time::Instant::now() < deadline, "request timeout");
        let count = stream.read(&mut buffer)?;
        ensure!(count > 0, "incomplete request");
        bytes.extend_from_slice(&buffer[..count]);
    }
    ensure!(bytes.len() == end + length, "unexpected request data");
    Ok(Request {
        method,
        path,
        authorization: headers.remove("authorization").unwrap_or_default(),
        body: bytes[end..].to_vec(),
    })
}
fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}
fn route(req: Request, store: &Store, secret: &str) -> (u16, Value) {
    if req.method == "GET" && req.path == "/healthz" {
        return (200, json!({"service":"system-admission","status":"ok"}));
    }
    if !req
        .authorization
        .strip_prefix("Bearer ")
        .is_some_and(|candidate| authorized(candidate, secret))
    {
        return (401, json!({"error":"authentication required"}));
    }
    let result = (|| -> Result<Value> {
        let time = now()?;
        if req.method == "POST" && req.path == "/v1/reservations" {
            let identity: Identity = serde_json::from_slice(&req.body)
                .map_err(|_| anyhow!("invalid reservation identity"))?;
            return Ok(serde_json::to_value(store.reserve(identity, time)?)?);
        }
        let path = req
            .path
            .strip_prefix("/v1/reservations/")
            .ok_or_else(|| anyhow!("route not found"))?;
        let segments: Vec<_> = path.split('/').collect();
        let id = segments[0];
        ensure!(
            id.len() == 64
                && id
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)),
            "route not found"
        );
        match (req.method.as_str(), segments.as_slice()) {
            ("GET", [_]) => Ok(serde_json::to_value(store.get(id, time)?)?),
            ("POST", [_, operation @ ("renew" | "release")]) => {
                ensure!(
                    serde_json::from_slice::<Value>(&req.body).ok() == Some(json!({})),
                    "invalid reservation operation"
                );
                Ok(serde_json::to_value(
                    store.transition(id, operation, time)?,
                )?)
            }
            _ => Err(anyhow!("route not found")),
        }
    })();
    match result {
        Ok(value) => (200, value),
        Err(error) => {
            let text = error.to_string();
            let (status, message) = match text.as_str() {
                "reservation identity conflict" => (409, "reservation identity conflict"),
                "route not found" | "reservation not found" => (404, "reservation not found"),
                "reservation is not active" => (409, "reservation is not active"),
                "admission ledger busy" => (503, "admission temporarily unavailable"),
                "invalid reservation identity" | "invalid reservation operation" => {
                    (400, "invalid reservation request")
                }
                _ => (503, "admission temporarily unavailable"),
            };
            (status, json!({"error":message}))
        }
    }
}
fn handle(mut stream: TcpStream, store: &Store, secret: &str) {
    // A timeout does not override O_NONBLOCK inherited from the listener on macOS.
    if stream.set_nonblocking(false).is_err() {
        return;
    }
    let (status, value) = match request(&mut stream) {
        Ok(req) => route(req, store, secret),
        Err(_) => (400, json!({"error":"invalid admission request"})),
    };
    let body = value.to_string();
    let _ = write!(
        stream,
        "HTTP/1.1 {status} Result\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n{body}",
        body.len()
    );
}
pub fn serve(config_path: &Path) -> Result<()> {
    serve_until(config_path, &std::sync::atomic::AtomicBool::new(false))
}
fn serve_until(config_path: &Path, shutdown: &std::sync::atomic::AtomicBool) -> Result<()> {
    serve_with_listener(config_path, shutdown, None)
}
fn serve_with_listener(
    config_path: &Path,
    shutdown: &std::sync::atomic::AtomicBool,
    reserved_listener: Option<TcpListener>,
) -> Result<()> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(config_path)
        .map_err(|_| anyhow!("admission configuration unavailable"))?;
    ensure!(
        file.metadata()?.is_file() && file.metadata()?.len() <= 65536,
        "admission configuration too large"
    );
    let config: Config =
        serde_json::from_reader(file).map_err(|_| anyhow!("invalid admission configuration"))?;
    let secret = Arc::new(token(&config.token_file)?);
    let listener = match reserved_listener {
        Some(listener) => listener,
        None => TcpListener::bind(config.listen)
            .map_err(|_| anyhow!("admission listener unavailable"))?,
    };
    listener.set_nonblocking(true)?;
    let store = Arc::new(Store::new(config)?);
    // Reconcile expired leases durably before declaring readiness.
    store.reconcile(now()?)?;
    let (sender, receiver) = mpsc::sync_channel::<TcpStream>(16);
    let receiver = Arc::new(Mutex::new(receiver));
    let mut workers = Vec::new();
    for _ in 0..4 {
        let receiver = receiver.clone();
        let store = store.clone();
        let secret = secret.clone();
        workers.push(std::thread::spawn(move || {
            loop {
                let stream = match receiver.lock() {
                    Ok(queue) => queue.recv(),
                    Err(_) => return,
                };
                match stream {
                    Ok(stream) => handle(stream, &store, &secret),
                    Err(_) => return,
                }
            }
        }));
    }
    let mut window = std::time::Instant::now();
    let mut requests = 0;
    while !shutdown.load(std::sync::atomic::Ordering::Acquire) {
        match listener.accept() {
            Ok((mut stream, _)) => {
                // Normalize before either worker dispatch or the bounded rate-limit write.
                if stream.set_nonblocking(false).is_err() {
                    continue;
                }
                if window.elapsed() >= Duration::from_secs(1) {
                    window = std::time::Instant::now();
                    requests = 0;
                }
                requests += 1;
                if requests > 120 {
                    let _ = stream.set_write_timeout(Some(Duration::from_millis(50)));
                    let _=stream.write_all(b"HTTP/1.1 429 Rate limited\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    continue;
                }
                let _ = sender.try_send(stream);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(10))
            }
            Err(_) => return Err(anyhow!("admission listener failed")),
        }
    }
    drop(sender);
    for worker in workers {
        let _ = worker.join();
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn auth_is_exact() {
        assert!(authorized("abc", "abc"));
        assert!(!authorized("abcd", "abc"));
        assert!(!authorized("abd", "abc"));
    }
}

#[cfg(test)]
mod protocol_tests {
    use super::super::tests::{fixture, identity};
    use super::*;
    fn req(method: &str, path: &str, authorization: &str, body: Value) -> Request {
        Request {
            method: method.into(),
            path: path.into(),
            authorization: authorization.into(),
            body: serde_json::to_vec(&body).unwrap(),
        }
    }
    #[test]
    fn routes_require_auth_bind_idempotence_and_revoke() {
        let (_dir, store) = fixture();
        let secret = "a".repeat(32);
        let auth = format!("Bearer {secret}");
        assert_eq!(
            route(req("GET", "/healthz", "", json!({})), &store, &secret).0,
            200
        );
        assert_eq!(
            route(
                req("GET", "/v1/reservations/x", "", json!({})),
                &store,
                &secret
            )
            .0,
            401
        );
        assert_eq!(
            route(
                req("POST", "/v1/reservations", &auth, json!({})),
                &store,
                &secret
            )
            .0,
            400
        );
        let first = route(
            req(
                "POST",
                "/v1/reservations",
                &auth,
                serde_json::to_value(identity("key")).unwrap(),
            ),
            &store,
            &secret,
        );
        assert_eq!(first.0, 200);
        assert_eq!(first.1["state"], "admitted");
        let id = first.1["id"].as_str().unwrap();
        let path = format!("/v1/reservations/{id}");
        assert_eq!(
            route(req("GET", &path, &auth, json!({})), &store, &secret).1["id"],
            id
        );
        let mut changed = identity("key");
        changed.run_id = "changed".into();
        assert_eq!(
            route(
                req(
                    "POST",
                    "/v1/reservations",
                    &auth,
                    serde_json::to_value(changed).unwrap()
                ),
                &store,
                &secret
            )
            .0,
            409
        );
        assert_eq!(
            route(
                req("POST", &format!("{path}/renew"), &auth, json!({})),
                &store,
                &secret
            )
            .0,
            200
        );
        assert_eq!(
            route(
                req("POST", &format!("{path}/release"), &auth, json!({})),
                &store,
                &secret
            )
            .1["state"],
            "released"
        );
        assert_eq!(
            route(
                req("POST", &format!("{path}/renew"), &auth, json!({})),
                &store,
                &secret
            )
            .0,
            409
        );
        assert_eq!(
            route(
                req("POST", &format!("{path}/release"), &auth, json!({"oops":1})),
                &store,
                &secret
            )
            .0,
            400
        );
        for path in [
            "/other",
            "/v1/reservations/nope",
            "/v1/reservations/../../bad",
        ] {
            assert_eq!(
                route(req("GET", path, &auth, json!({})), &store, &secret).0,
                404
            );
        }
        let path = format!("/v1/reservations/{}", "f".repeat(64));
        assert_eq!(
            route(req("GET", &path, &auth, json!({})), &store, &secret).0,
            404
        );
    }
    fn transport(raw: &str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (_dir, store) = fixture();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            handle(stream, &store, &"a".repeat(32));
        });
        let mut stream = TcpStream::connect(address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream.write_all(raw.as_bytes()).unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        server.join().unwrap();
        response
    }
    #[test]
    fn delayed_headers_on_inherited_nonblocking_socket_wait_for_request() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let (_dir, store) = fixture();
        let mut client = TcpStream::connect(address).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let (accepted, ready) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            // Make macOS inheritance explicit so the regression also runs on Linux.
            stream.set_nonblocking(true).unwrap();
            accepted.send(()).unwrap();
            handle(stream, &store, &"a".repeat(32));
        });
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        std::thread::sleep(Duration::from_millis(75));
        let _ = client.write_all(b"GET /healthz HTTP/1.1\r\nHost: admission\r\n\r\n");
        let _ = client.shutdown(std::net::Shutdown::Write);
        let mut reply = String::new();
        let _ = client.read_to_string(&mut reply);
        server.join().unwrap();
        assert!(
            reply.starts_with("HTTP/1.1 200"),
            "delayed valid request failed: {reply}"
        );
    }
    #[test]
    fn real_http_rejects_smuggling_and_bounds_request_size() {
        assert!(
            transport("GET /healthz HTTP/1.1\r\nHost: admission\r\n\r\n")
                .starts_with("HTTP/1.1 200")
        );
        assert!(
            transport("GET /v1/reservations HTTP/1.1\r\nHost: admission\r\n\r\n")
                .starts_with("HTTP/1.1 401")
        );
        for request in [
            "GET /healthz HTTP/1.0\r\n\r\n",
            "GET /healthz HTTP/1.1\r\nContent-Length: 0\r\nContent-Length: 1\r\n\r\n",
            "GET /healthz HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n",
            "POST /v1/reservations HTTP/1.1\r\nContent-Length: 16385\r\n\r\n",
            "GET /healthz HTTP/1.1\r\nbad header\r\n\r\n",
            "POST /v1/reservations HTTP/1.1\r\nContent-Length: 3\r\n\r\na",
            "GET /healthz HTTP/1.1\r\n\r\nGET /evil HTTP/1.1\r\n\r\n",
        ] {
            assert!(transport(request).starts_with("HTTP/1.1 400"));
        }
        let huge = format!(
            "GET /healthz HTTP/1.1\r\nX-Long: {}\r\n\r\n",
            "a".repeat(9000)
        );
        assert!(transport(&huge).starts_with("HTTP/1.1 400"));
    }
    #[test]
    fn token_files_are_bounded_private_and_not_links() {
        let (dir, store) = fixture();
        assert_eq!(token(&store.config.token_file).unwrap(), "a".repeat(32));
        for value in [
            "short".into(),
            "a".repeat(4097),
            "invalid token with spaces".repeat(2),
        ] {
            std::fs::write(&store.config.token_file, value).unwrap();
            assert!(token(&store.config.token_file).is_err());
        }
        std::fs::remove_file(&store.config.token_file).unwrap();
        std::os::unix::fs::symlink(dir.path().join("registry"), &store.config.token_file).unwrap();
        assert!(token(&store.config.token_file).is_err());
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::super::tests::{fixture, identity};
    use super::*;
    #[test]
    fn native_listener_persists_across_clean_restart() {
        let (dir, store) = fixture();
        // Keep the port reserved across both service instances. Each instance
        // owns a clone so parallel tests cannot steal the address during restart.
        let reserved = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = reserved.local_addr().unwrap();
        let mut config = store.config.clone();
        config.listen = port;
        let path = dir.path().join("config.json");
        std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        let origin = format!("http://{port}");
        let mut saved = String::new();
        for round in 0..2 {
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let child_stop = stop.clone();
            let config_path = path.clone();
            let listener = reserved.try_clone().unwrap();
            let service = std::thread::spawn(move || {
                serve_with_listener(&config_path, &child_stop, Some(listener)).unwrap()
            });
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            loop {
                if client.get(format!("{origin}/healthz")).send().is_ok() {
                    break;
                }
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(10));
            }
            if round == 0 {
                let response: Value = client
                    .post(format!("{origin}/v1/reservations"))
                    .bearer_auth("a".repeat(32))
                    .json(&identity("live"))
                    .send()
                    .unwrap()
                    .json()
                    .unwrap();
                saved = response["id"].as_str().unwrap().into();
                assert_eq!(response["state"], "admitted");
            } else {
                let response: Value = client
                    .get(format!("{origin}/v1/reservations/{saved}"))
                    .bearer_auth("a".repeat(32))
                    .send()
                    .unwrap()
                    .json()
                    .unwrap();
                assert_eq!(response["state"], "admitted");
            }
            stop.store(true, std::sync::atomic::Ordering::Release);
            service.join().unwrap();
            assert_eq!(
                TcpListener::bind(port).unwrap_err().kind(),
                std::io::ErrorKind::AddrInUse,
                "the test must keep its port reserved between service instances"
            );
        }
    }
    #[test]
    fn startup_errors_do_not_expose_paths() {
        let (dir, store) = fixture();
        let path = dir.path().join("config.json");
        let stop = std::sync::atomic::AtomicBool::new(true);
        assert!(
            !serve_until(&path, &stop)
                .unwrap_err()
                .to_string()
                .contains(dir.path().to_str().unwrap())
        );
        std::fs::write(&path, "invalid").unwrap();
        assert!(serve_until(&path, &stop).is_err());
        std::fs::write(&path, serde_json::to_vec(&store.config).unwrap()).unwrap();
        assert!(serve_until(&path, &stop).is_ok());
    }
}
#[cfg(test)]
mod fifo_tests {
    use super::*;
    #[test]
    fn credential_special_file_never_blocks_service() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().canonicalize().unwrap().join("credential");
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(token(&path).is_err());
        });
        assert!(receiver.recv_timeout(Duration::from_millis(200)).unwrap());
    }
}
