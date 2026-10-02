use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    process::{Child, Command, Stdio},
    time::Duration,
};
use tempfile::TempDir;

struct Server {
    child: Child,
    address: String,
    _assets: TempDir,
}
impl Drop for Server {
    fn drop(&mut self) {
        #[cfg(unix)]
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = Command::new("kill")
                .args(["-TERM", &self.child.id().to_string()])
                .status();
            for _ in 0..100 {
                if self.child.try_wait().ok().flatten().is_some() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Server {
    fn start() -> Self {
        let assets = tempfile::tempdir().unwrap();
        fs::create_dir(assets.path().join("assets")).unwrap();
        fs::write(
            assets.path().join("index.html"),
            "<!doctype html><title>System</title>",
        )
        .unwrap();
        fs::write(
            assets.path().join("assets/index-aB12cd34.js"),
            "console.log('system');".repeat(100),
        )
        .unwrap();
        fs::write(
            assets.path().join("assets/index-aB12cd34.css"),
            "body{color:red}",
        )
        .unwrap();
        fs::write(assets.path().join("assets/font-aB12cd34.woff2"), b"font").unwrap();
        fs::write(assets.path().join("assets/index.js.map"), b"private source").unwrap();
        fs::write(assets.path().join(".env"), b"private config").unwrap();
        fs::write(assets.path().join("secret.ts"), b"private source").unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_system-web"))
            .args(["--bind", "127.0.0.1:0", "--assets"])
            .arg(assets.path())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let address = line
            .trim()
            .strip_prefix("Listening on http://")
            .expect("server startup message")
            .to_owned();
        Self {
            child,
            address,
            _assets: assets,
        }
    }
    fn request(&self, method: &str, path: &str, headers: &str) -> Vec<u8> {
        let mut stream = TcpStream::connect(&self.address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n{headers}\r\n"
        )
        .unwrap();
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes).unwrap();
        bytes
    }
}

#[test]
fn serves_frontend_with_cache_mime_compression_and_head() {
    let server = Server::start();
    let health = String::from_utf8(server.request("GET", "/healthz", "")).unwrap();
    assert!(health.starts_with("HTTP/1.1 204"));
    for (path, mime) in [
        ("/", "text/html"),
        ("/index.html", "text/html"),
        ("/assets/index-aB12cd34.js", "javascript"),
        ("/assets/index-aB12cd34.css", "text/css"),
        ("/assets/font-aB12cd34.woff2", "font/woff2"),
    ] {
        let response = String::from_utf8(server.request("GET", path, "")).unwrap();
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.contains(mime), "{response}");
        assert!(
            response.contains(if path.starts_with("/assets/") {
                "cache-control: public, max-age=31536000, immutable"
            } else {
                "cache-control: no-cache"
            }),
            "{response}"
        );
        assert!(response.contains("x-content-type-options: nosniff"));
    }
    let response =
        String::from_utf8(server.request("HEAD", "/assets/index-aB12cd34.js", "")).unwrap();
    assert!(response.starts_with("HTTP/1.1 200"));
    assert_eq!(response.split_once("\r\n\r\n").unwrap().1, "");
    let compressed = server.request(
        "GET",
        "/assets/index-aB12cd34.js",
        "Accept-Encoding: gzip\r\n",
    );
    assert!(String::from_utf8_lossy(&compressed).contains("content-encoding: gzip"));
    assert!(compressed.len() < 2100);
}

#[test]
fn rejects_non_assets_and_unsafe_paths_without_spa_fallback() {
    let server = Server::start();
    for path in [
        "/missing",
        "/api",
        "/api/health",
        "/v1/config",
        "/assets/missing.js",
        "/.env",
        "/%2eenv",
        "/assets/../index.html",
        "/assets/%2e%2e/index.html",
        "/assets/index.js.map",
        "/secret.ts",
        "/assets/%5c..%5cindex.html",
        "/assets/",
        "/%FF",
        "/assets/%252e%252e/index.html",
    ] {
        let response = String::from_utf8(server.request("GET", path, "")).unwrap();
        assert!(response.starts_with("HTTP/1.1 404"), "{path}: {response}");
        assert!(!response.contains("private"));
    }
    let response = String::from_utf8(server.request("POST", "/", "Content-Length: 0\r\n")).unwrap();
    assert!(response.starts_with("HTTP/1.1 405"));
}

#[test]
fn validates_arguments_and_missing_build_before_listening() {
    let binary = env!("CARGO_BIN_EXE_system-web");
    for args in [
        vec!["--wat"],
        vec!["--bind"],
        vec!["--bind", "bad"],
        vec!["--assets"],
        vec!["--bind", "127.0.0.1:0", "--bind", "127.0.0.1:0"],
    ] {
        assert_eq!(
            Command::new(binary)
                .args(args)
                .output()
                .unwrap()
                .status
                .code(),
            Some(2)
        );
    }
    let empty = tempfile::tempdir().unwrap();
    let output = Command::new(binary)
        .arg("--assets")
        .arg(empty.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("index.html"));
    assert!(
        Command::new(binary)
            .arg("--help")
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        Command::new(binary)
            .arg("--version")
            .output()
            .unwrap()
            .status
            .success()
    );
}

#[cfg(unix)]
#[test]
fn does_not_follow_asset_symlinks_outside_build() {
    let server = Server::start();
    let external = tempfile::tempdir().unwrap();
    fs::write(external.path().join("secret.js"), "private data").unwrap();
    std::os::unix::fs::symlink(
        external.path().join("secret.js"),
        server._assets.path().join("assets/secret.js"),
    )
    .unwrap();
    let response = String::from_utf8(server.request("GET", "/assets/secret.js", "")).unwrap();
    assert!(response.starts_with("HTTP/1.1 404"));
    assert!(!response.contains("private data"));
    let index = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(
        external.path().join("secret.js"),
        index.path().join("index.html"),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_system-web"))
        .arg("--assets")
        .arg(index.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
}

#[cfg(unix)]
#[test]
fn shuts_down_cleanly_on_sigterm() {
    let mut server = Server::start();
    assert!(
        Command::new("kill")
            .args(["-TERM", &server.child.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    for _ in 0..100 {
        if let Some(status) = server.child.try_wait().unwrap() {
            assert!(status.success());
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("server did not exit after SIGTERM");
}
