//! A private, disposable PostgreSQL server for the frozen Verdict integration tests.
//! No existing database is discovered or modified. Install PostgreSQL server binaries
//! on the machine, or place an extracted distribution in $CARGO_HOME/verdict-test-postgres.
use anyhow::{Context, ensure};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub(crate) struct Server {
    _directory: tempfile::TempDir,
    child: Child,
    ctl: PathBuf,
    data: PathBuf,
    libraries: PathBuf,
    pub url: String,
}

impl Server {
    pub fn start() -> anyhow::Result<Self> {
        let (bin, share, libraries) = distribution()?;
        let directory = tempfile::tempdir()?;
        let data = directory.path().join("data");
        let mut init = Command::new(bin.join("initdb"));
        init.arg("-D")
            .arg(&data)
            .args([
                "--username=postgres",
                "--auth=trust",
                "--no-sync",
                "--encoding=UTF8",
                "--no-locale",
            ])
            .arg("-L")
            .arg(&share)
            .env("LD_LIBRARY_PATH", &libraries);
        let initialized = init
            .output()
            .context("Start the isolated PostgreSQL fixture")?;
        ensure!(
            initialized.status.success(),
            "initdb failed: {}",
            String::from_utf8_lossy(&initialized.stderr)
        );
        // A private Unix socket avoids selecting or ever connecting to an existing server.
        let port = 5432;
        let socket = directory.path().join(format!(".s.PGSQL.{port}"));
        let log = std::fs::File::create(directory.path().join("postgres.log"))?;
        let mut child = Command::new(bin.join("postgres"))
            .arg("-D")
            .arg(&data)
            .args(["-h", "", "-p", &port.to_string(), "-k"])
            .arg(directory.path())
            .args(["-c", "jit=off", "-c", "fsync=off"])
            .env("LD_LIBRARY_PATH", &libraries)
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()?;
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if std::os::unix::net::UnixStream::connect(&socket).is_ok() {
                break;
            }
            if let Some(status) = child.try_wait()? {
                anyhow::bail!("PostgreSQL fixture exited: {status}");
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                anyhow::bail!("PostgreSQL fixture did not start");
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        let encoded: String =
            url::form_urlencoded::byte_serialize(directory.path().to_string_lossy().as_bytes())
                .collect();
        Ok(Self {
            _directory: directory,
            child,
            ctl: bin.join("pg_ctl"),
            data,
            libraries,
            url: format!("postgres://postgres@localhost:{port}/postgres?host={encoded}"),
        })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let stopped = Command::new(&self.ctl)
            .arg("-D")
            .arg(&self.data)
            .args(["-m", "immediate", "-w", "stop"])
            .env("LD_LIBRARY_PATH", &self.libraries)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !stopped {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

fn distribution() -> anyhow::Result<(PathBuf, PathBuf, PathBuf)> {
    let cached = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .map(|p| p.join("verdict-test-postgres/usr"));
    let roots = cached.into_iter().chain([PathBuf::from("/usr")]);
    for root in roots {
        let versions = root.join("lib/postgresql");
        let Ok(entries) = std::fs::read_dir(&versions) else {
            continue;
        };
        for entry in entries.flatten() {
            let version = entry.file_name();
            let bin = entry.path().join("bin");
            let share = root.join("share/postgresql").join(&version);
            if bin.join("initdb").is_file() && bin.join("postgres").is_file() && share.is_dir() {
                return Ok((bin, share, root.join("lib/x86_64-linux-gnu")));
            }
        }
    }
    anyhow::bail!("Install PostgreSQL server binaries for the isolated Verdict tests")
}
