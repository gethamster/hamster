//! Bounded authenticated smart HTTP for disposable bare fixture repositories.
use super::*;
use std::{
    net::{TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
pub(super) struct GitHttp {
    pub origin: String,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}
impl GitHttp {
    pub fn start(root: &Path, token: &str) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let cancelled = stop.clone();
        let root = root.to_path_buf();
        let token = token.to_owned();
        let job = thread::spawn(move || {
            while !cancelled.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut socket, _)) => {
                        let _ = serve(&mut socket, &root, &token);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10))
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self {
            origin: format!("http://host.docker.internal:{port}"),
            stop,
            thread: Some(job),
        })
    }
}
impl Drop for GitHttp {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(job) = self.thread.take() {
            let _ = job.join();
        }
    }
}
fn serve(socket: &mut TcpStream, root: &Path, token: &str) -> Result<()> {
    socket.set_nonblocking(false)?;
    socket.set_read_timeout(Some(Duration::from_secs(3)))?;
    socket.set_write_timeout(Some(Duration::from_secs(3)))?;
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 8192];
    let start = Instant::now();
    let end;
    loop {
        ensure!(
            start.elapsed() < Duration::from_secs(5),
            "fixture Git request deadline"
        );
        let n = socket.read(&mut buffer)?;
        ensure!(n > 0, "incomplete fixture Git request");
        bytes.extend_from_slice(&buffer[..n]);
        ensure!(
            bytes.len() as u64 <= 4 * LIMIT,
            "fixture Git request too large"
        );
        if let Some(i) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            end = i + 4;
            break;
        }
    }
    let headers = std::str::from_utf8(&bytes[..end])?.to_owned();
    let mut lines = headers.split("\r\n");
    let line = lines.next().unwrap_or("");
    let mut fields = line.split(' ');
    let method = fields.next().unwrap_or("");
    let path = fields.next().unwrap_or("");
    ensure!(
        matches!(method, "GET" | "POST"),
        "unsupported fixture Git method"
    );
    let auth = lines.clone().find_map(|line| {
        line.split_once(':')
            .filter(|(name, _)| name.eq_ignore_ascii_case("authorization"))
            .map(|(_, v)| v.trim())
    });
    if auth != Some(format!("Bearer {token}").as_str()) {
        socket.write_all(
            b"HTTP/1.1 401 Unauthorized\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
        )?;
        return Ok(());
    }
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let parts: Vec<_> = path.trim_start_matches('/').split('/').collect();
    ensure!(
        parts.len() >= 2
            && [
                "stale-run.git",
                "stale-main.git",
                "lost-response.git",
                "failed-health.git",
                "browser-run.git",
                "admission-reuse.git"
            ]
            .contains(&parts[0])
            && (parts[1] == "git-upload-pack"
                || parts[1] == "git-receive-pack"
                || (parts[1] == "info" && parts.get(2) == Some(&"refs"))),
        "fixture Git path not authorized"
    );
    let length = lines
        .clone()
        .find_map(|line| {
            line.split_once(':')
                .filter(|(n, _)| n.eq_ignore_ascii_case("content-length"))
                .map(|(_, v)| v.trim().parse::<usize>())
        })
        .transpose()?
        .unwrap_or(0);
    ensure!(
        length as u64 <= 4 * LIMIT && length + end <= 4 * LIMIT as usize,
        "fixture Git body too large"
    );
    while bytes.len() < end + length {
        ensure!(
            start.elapsed() < Duration::from_secs(5),
            "fixture Git body deadline"
        );
        let n = socket.read(&mut buffer)?;
        ensure!(n > 0, "fixture Git body incomplete");
        bytes.extend_from_slice(&buffer[..n]);
    }
    let content = lines
        .find_map(|line| {
            line.split_once(':')
                .filter(|(n, _)| n.eq_ignore_ascii_case("content-type"))
                .map(|(_, v)| v.trim())
        })
        .unwrap_or("");
    let mut command = Command::new("git");
    command
        .arg("http-backend")
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin")
        .env("GIT_PROJECT_ROOT", root)
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("REQUEST_METHOD", method)
        .env("PATH_INFO", path)
        .env("QUERY_STRING", query)
        .env("CONTENT_TYPE", content)
        .env("CONTENT_LENGTH", length.to_string())
        .env("REMOTE_USER", "fixture-operator")
        .env("SERVER_PROTOCOL", "HTTP/1.1");
    let output = input(command, bytes[end..end + length].to_vec())?;
    let split = output
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| (i, 4))
        .or_else(|| output.windows(2).position(|w| w == b"\n\n").map(|i| (i, 2)))
        .ok_or_else(|| anyhow::anyhow!("fixture Git CGI header invalid"))?;
    let header = std::str::from_utf8(&output[..split.0])?;
    let body = &output[split.0 + split.1..];
    let status = header
        .lines()
        .find_map(|line| line.strip_prefix("Status: "))
        .unwrap_or("200 OK");
    write!(
        socket,
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    )?;
    for line in header.lines().filter(|l| !l.starts_with("Status:")) {
        write!(socket, "{}\r\n", line.trim_end_matches('\r'))?;
    }
    socket.write_all(b"\r\n")?;
    socket.write_all(body)?;
    Ok(())
}

fn input(mut command: Command, input: Vec<u8>) -> Result<Vec<u8>> {
    let mut child = command
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout
            .take(4 * LIMIT + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = tx.send(result);
    });
    let start = Instant::now();
    let mut output = None;
    loop {
        if let Ok(result) = rx.try_recv() {
            output = Some(result);
        }
        if let Some(status) = child.try_wait()? {
            ensure!(status.success(), "fixture Git CGI failed");
            if let Some(Ok(bytes)) = output {
                ensure!(
                    bytes.len() as u64 <= 4 * LIMIT,
                    "fixture Git output too large"
                );
                return Ok(bytes);
            }
        }
        if start.elapsed() > Duration::from_secs(10) {
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("fixture Git CGI timeout");
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn browser_and_admission_repositories_are_available_only_with_fixture_auth() {
        let directory = tempfile::tempdir().unwrap();
        for case in ["browser-run", "admission-reuse"] {
            let mut command = Command::new("git");
            command
                .args(["init", "--bare", "--quiet"])
                .arg(directory.path().join(format!("{case}.git")));
            bounded(command, Duration::from_secs(5)).unwrap();
        }
        let server = GitHttp::start(directory.path(), "fixture-token").unwrap();
        let port = url::Url::parse(&server.origin).unwrap().port().unwrap();
        let client = super::super::release_support::http().unwrap();
        for case in ["browser-run", "admission-reuse"] {
            let url =
                format!("http://127.0.0.1:{port}/{case}.git/info/refs?service=git-upload-pack");
            assert_eq!(client.get(&url).send().unwrap().status(), 401);
            assert!(
                client
                    .get(&url)
                    .bearer_auth("fixture-token")
                    .send()
                    .unwrap()
                    .status()
                    .is_success()
            );
        }
        assert!(
            client
                .get(format!(
                    "http://127.0.0.1:{port}/foreign.git/info/refs?service=git-upload-pack"
                ))
                .bearer_auth("fixture-token")
                .send()
                .is_err()
        );
    }
}
