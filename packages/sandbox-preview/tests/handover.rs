//! What the published preview service does with a stop request (SIGTERM), with and
//! without a handover time. A rollout that starts the next instance beside this one
//! still sends this one new connections for a moment after it asks it to stop.
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    os::unix::fs::OpenOptionsExt,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const HANDOVER: Duration = Duration::from_secs(3);
const OK: &str = "HTTP/1.1 200 OK";

struct Preview {
    process: Child,
    control: u16,
    public: u16,
    _directory: tempfile::TempDir,
}

impl Drop for Preview {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("a free port")
        .port()
}

fn start(handover: Option<&str>) -> Preview {
    let directory = tempfile::tempdir().expect("fixture directory");
    let path = directory.path().join("config.json");
    let certificate = rcgen::generate_simple_self_signed(vec!["fixture".into()])
        .expect("fixture certificate")
        .cert
        .pem();
    let config = serde_json::json!({"schema_version":1,"domain":"tryhamster.dev","access_origin":format!("https://sandbox-access.internal.{}", "tryhamster.dev"),"access_ca_pem":certificate,"tenants":[]});
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)
        .expect("private configuration")
        .write_all(config.to_string().as_bytes())
        .expect("configuration write");
    let (control, public) = (free_port(), free_port());
    let mut command = Command::new(env!("CARGO_BIN_EXE_system-sandbox-preview"));
    command
        .env_clear()
        .env("SANDBOX_PREVIEW_CONFIG", &path)
        .env("SANDBOX_PREVIEW_WEB_DIR", directory.path())
        .env(
            "SANDBOX_PREVIEW_CONTROL_BIND",
            format!("127.0.0.1:{control}"),
        )
        .env("SANDBOX_PREVIEW_PUBLIC_BIND", format!("127.0.0.1:{public}"))
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(handover) = handover {
        command.env("SYSTEM_SHUTDOWN_HANDOVER_SECONDS", handover);
    }
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        command.env("LLVM_PROFILE_FILE", profile);
    }
    let preview = Preview {
        process: command.spawn().expect("the preview service starts"),
        control,
        public,
        _directory: directory,
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    while !preview.answers() {
        assert!(Instant::now() < deadline, "the service never answered");
        std::thread::sleep(Duration::from_millis(20));
    }
    preview
}

/// The status line of one `GET /healthz` on a new connection.
fn status(port: u16) -> std::io::Result<String> {
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(2))?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.write_all(b"GET /healthz HTTP/1.1\r\nHost: preview\r\nConnection: close\r\n\r\n")?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer)?;
    Ok(answer.lines().next().unwrap_or_default().to_owned())
}

impl Preview {
    /// Whether the control and the public listener both answer a new connection.
    fn answers(&self) -> bool {
        [self.control, self.public]
            .into_iter()
            .all(|port| status(port).ok().as_deref() == Some(OK))
    }

    fn request_stop(&self) {
        let sent = Command::new("kill")
            .args(["-TERM", &self.process.id().to_string()])
            .status()
            .expect("kill runs");
        assert!(sent.success(), "SIGTERM was sent");
    }

    /// Waits for the service to exit and returns how long that took.
    fn stopped(&mut self, within: Duration) -> Duration {
        let started = Instant::now();
        loop {
            if let Some(exit) = self.process.try_wait().expect("the service's state") {
                assert!(exit.success(), "the service stopped with {exit}");
                return started.elapsed();
            }
            assert!(
                started.elapsed() < within,
                "the service still ran {within:?} after the wait began"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn a_service_with_a_handover_time_serves_new_connections_on_both_listeners_after_a_stop_request() {
    let mut preview = start(Some(&HANDOVER.as_secs().to_string()));
    preview.request_stop();
    let requested = Instant::now();
    let mut answered = 0;
    // Every connection opened in the first two of the three seconds is served.
    while requested.elapsed() < HANDOVER - Duration::from_secs(1) {
        assert!(preview.answers(), "a listener refused during the handover");
        answered += 1;
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(answered >= 10, "only {answered} checks ran");
    assert!(
        preview.process.try_wait().expect("state").is_none(),
        "the service stopped before its handover time ended"
    );
    // Nothing is open, so the shutdown that follows the handover ends at once.
    preview.stopped(Duration::from_secs(15));
    assert!(requested.elapsed() >= HANDOVER);
    assert!(status(preview.control).is_err() && status(preview.public).is_err());
}

#[test]
fn a_service_without_a_handover_time_stops_at_the_stop_request() {
    for handover in [None, Some("")] {
        let mut preview = start(handover);
        preview.request_stop();
        let took = preview.stopped(Duration::from_secs(15));
        assert!(
            took < HANDOVER - Duration::from_secs(1),
            "the stop took {took:?}"
        );
    }
}
