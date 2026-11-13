//! What the published broker does with an authority path that would block when opened
//! (a FIFO): at start, at reload and at a stop request, it holds nothing.
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

struct Broker {
    process: Child,
    port: u16,
}

impl Drop for Broker {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

/// A configuration whose one entry names `authority` as its Studio authority file.
fn config(authority: &Path) -> serde_json::Value {
    serde_json::json!({
        "google_subject": "103490330938874148670",
        "google_email": "platform-models@project.iam.gserviceaccount.com",
        "tenants": [{
            "tenant_id": "two",
            "ingress_token_sha256": "c".repeat(64),
            "studio_url": "https://studio.test/",
            "studio_ca_pem": "unused",
            "studio_authority_file": authority,
            "connections": [],
        }],
    })
}

/// Writes `config` as the private configuration file in `directory`, replacing it whole,
/// and returns its SHA-256.
fn write(directory: &Path, config: &serde_json::Value) -> String {
    let bytes = config.to_string();
    let temporary = directory.join("config.tmp");
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temporary)
        .expect("private configuration")
        .write_all(bytes.as_bytes())
        .expect("configuration write");
    std::fs::rename(&temporary, directory.join("config.json")).expect("configuration replace");
    hex::encode(Sha256::digest(bytes.as_bytes()))
}

fn fifo(directory: &Path) -> PathBuf {
    let path = directory.join("two.authority");
    let made = Command::new("mkfifo")
        .args(["-m", "600"])
        .arg(&path)
        .status()
        .expect("mkfifo runs");
    assert!(made.success(), "a FIFO is made");
    path
}

fn start(directory: &Path) -> Broker {
    let port = TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("a free port")
        .port();
    let mut command = Command::new(env!("CARGO_BIN_EXE_system-model-broker"));
    command
        .env_clear()
        .env("MODEL_BROKER_CONFIG_FILE", directory.join("config.json"))
        .env("MODEL_BROKER_BIND_PORT", port.to_string())
        .env("SYSTEM_SHUTDOWN_HANDOVER_SECONDS", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        command.env("LLVM_PROFILE_FILE", profile);
    }
    let broker = Broker {
        process: command.spawn().expect("the broker starts"),
        port,
    };
    readiness_until(&broker, Duration::from_secs(30), |_| true);
    broker
}

/// The body of one `GET /readyz` on a new connection.
fn readiness(port: u16) -> std::io::Result<serde_json::Value> {
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(2))?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.write_all(b"GET /readyz HTTP/1.1\r\nHost: broker\r\nConnection: close\r\n\r\n")?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer)?;
    let body = answer.split("\r\n\r\n").nth(1).unwrap_or_default();
    serde_json::from_str(body).map_err(std::io::Error::other)
}

/// Waits up to `within` for a readiness answer that `wanted` accepts, and returns it.
fn readiness_until(
    broker: &Broker,
    within: Duration,
    wanted: impl Fn(&serde_json::Value) -> bool,
) -> serde_json::Value {
    let deadline = Instant::now() + within;
    loop {
        if let Ok(answer) = readiness(broker.port)
            && wanted(&answer)
        {
            return answer;
        }
        assert!(Instant::now() < deadline, "no such readiness answer");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_broker_started_with_a_blocking_authority_path_serves_and_leaves_its_entry_out() {
    let directory = tempfile::tempdir().expect("fixture directory");
    let loaded = write(directory.path(), &config(&fifo(directory.path())));
    let broker = start(directory.path());
    let answer = readiness_until(&broker, Duration::from_secs(5), |_| true);
    assert_eq!(answer["configuration_sha256"], loaded.as_str());
    assert_eq!(answer["tenants_skipped"], 1);
}

#[test]
fn a_blocking_authority_path_holds_neither_a_later_reload_nor_a_stop_request() {
    let directory = tempfile::tempdir().expect("fixture directory");
    let regular = directory.path().join("regular.authority");
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&regular)
        .and_then(|mut file| file.write_all(b"too-short"))
        .expect("authority file");
    write(directory.path(), &config(&regular));
    let broker = start(directory.path());
    // The watcher reads the configuration every 5 seconds.
    let blocking = write(directory.path(), &config(&fifo(directory.path())));
    readiness_until(&broker, Duration::from_secs(15), |answer| {
        answer["configuration_sha256"] == blocking.as_str()
    });
    let later = write(
        directory.path(),
        &serde_json::json!({
            "google_subject": "103490330938874148670",
            "google_email": "platform-models@project.iam.gserviceaccount.com",
            "tenants": [],
        }),
    );
    let answer = readiness_until(&broker, Duration::from_secs(15), |answer| {
        answer["configuration_sha256"] == later.as_str()
    });
    assert_eq!(answer["tenants_skipped"], 0);

    let mut broker = broker;
    let sent = Command::new("kill")
        .args(["-TERM", &broker.process.id().to_string()])
        .status()
        .expect("kill runs");
    assert!(sent.success(), "SIGTERM was sent");
    let requested = Instant::now();
    loop {
        if let Some(exit) = broker.process.try_wait().expect("the broker's state") {
            assert!(exit.success(), "the broker stopped with {exit}");
            break;
        }
        assert!(
            requested.elapsed() < Duration::from_secs(10),
            "the broker still ran 10 s after SIGTERM, with a handover time of 1 s"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        requested.elapsed() >= Duration::from_secs(1),
        "it served its handover time"
    );
}
