//! What the published broker does with a stop request (SIGTERM), with and without a
//! handover time. A rollout that starts the next broker beside this one still sends
//! this one new connections for a moment after it asks it to stop.
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    os::unix::fs::OpenOptionsExt,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const VARIABLE: &str = "SYSTEM_SHUTDOWN_HANDOVER_SECONDS";
const HANDOVER: Duration = Duration::from_secs(3);
const OK: &str = "HTTP/1.1 200 OK";

struct Broker {
    process: Child,
    port: u16,
    _directory: tempfile::TempDir,
}

impl Drop for Broker {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

fn command(directory: &tempfile::TempDir, port: u16, handover: Option<&str>) -> Command {
    let path = directory.path().join("config.json");
    let config = serde_json::json!({
        "google_subject": "103490330938874148670",
        "google_email": "platform-models@project.iam.gserviceaccount.com",
        "tenants": [],
    });
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)
        .expect("private configuration")
        .write_all(config.to_string().as_bytes())
        .expect("configuration write");
    let mut command = Command::new(env!("CARGO_BIN_EXE_system-model-broker"));
    command
        .env_clear()
        .env("MODEL_BROKER_CONFIG_FILE", &path)
        .env("MODEL_BROKER_BIND_PORT", port.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    if let Some(handover) = handover {
        command.env(VARIABLE, handover);
    }
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        command.env("LLVM_PROFILE_FILE", profile);
    }
    command
}

fn start(handover: Option<&str>) -> Broker {
    let directory = tempfile::tempdir().expect("fixture directory");
    let port = TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("a free port")
        .port();
    let process = command(&directory, port, handover)
        .spawn()
        .expect("the broker starts");
    let broker = Broker {
        process,
        port,
        _directory: directory,
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    while status(port).ok().as_deref() != Some(OK) {
        assert!(Instant::now() < deadline, "the broker never answered");
        std::thread::sleep(Duration::from_millis(20));
    }
    broker
}

/// The status line of one `GET /version` on a new connection.
fn status(port: u16) -> std::io::Result<String> {
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(2))?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.write_all(b"GET /version HTTP/1.1\r\nHost: broker\r\nConnection: close\r\n\r\n")?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer)?;
    Ok(answer.lines().next().unwrap_or_default().to_owned())
}

fn request_stop(broker: &Broker) {
    let sent = Command::new("kill")
        .args(["-TERM", &broker.process.id().to_string()])
        .status()
        .expect("kill runs");
    assert!(sent.success(), "SIGTERM was sent");
}

/// Waits for the broker to exit and returns how long that took.
fn stopped(broker: &mut Broker, within: Duration) -> Duration {
    let started = Instant::now();
    loop {
        if let Some(exit) = broker.process.try_wait().expect("the broker's state") {
            assert!(exit.success(), "the broker stopped with {exit}");
            return started.elapsed();
        }
        assert!(
            started.elapsed() < within,
            "the broker still ran {within:?} after the wait began"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_broker_with_a_handover_time_serves_new_connections_after_a_stop_request() {
    let mut broker = start(Some(&HANDOVER.as_secs().to_string()));
    request_stop(&broker);
    let requested = Instant::now();
    let mut answered = 0;
    // Every connection opened in the first two of the three seconds is served.
    while requested.elapsed() < HANDOVER - Duration::from_secs(1) {
        assert_eq!(
            status(broker.port).expect("a connection during the handover"),
            OK
        );
        answered += 1;
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(answered >= 10, "only {answered} checks ran");
    assert!(
        broker.process.try_wait().expect("state").is_none(),
        "the broker stopped before its handover time ended"
    );
    // Nothing is open, so the shutdown that follows the handover ends at once.
    stopped(&mut broker, Duration::from_secs(15));
    assert!(requested.elapsed() >= HANDOVER);
    assert!(status(broker.port).is_err(), "the port still answers");
}

#[test]
fn a_broker_without_a_handover_time_stops_at_the_stop_request() {
    for handover in [None, Some("")] {
        let mut broker = start(handover);
        request_stop(&broker);
        let took = stopped(&mut broker, Duration::from_secs(15));
        assert!(
            took < HANDOVER - Duration::from_secs(1),
            "the stop took {took:?}"
        );
    }
}

#[test]
fn a_broker_does_not_start_with_a_handover_time_it_cannot_keep() {
    for invalid in ["61", "20s"] {
        let directory = tempfile::tempdir().expect("fixture directory");
        let output = command(&directory, 0, Some(invalid))
            .output()
            .expect("the broker runs");
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(
                "SYSTEM_SHUTDOWN_HANDOVER_SECONDS must be a whole number of seconds, at most 60"
            ),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
