//! A one-shot TCP proxy forwards a real write and deliberately loses its response.
use super::*;
use anyhow::Context;
use std::net::{TcpListener, TcpStream};
pub(super) fn discard(
    client: &reqwest::blocking::Client,
    base: &str,
    token: &str,
    path: &str,
    payload: &Value,
) -> Result<Value> {
    discard_with_cookie(client, base, token, path, payload, None)
}
pub(super) fn discard_with_cookie(
    client: &reqwest::blocking::Client,
    base: &str,
    token: &str,
    path: &str,
    payload: &Value,
    cookie: Option<&str>,
) -> Result<Value> {
    let upstream = url::Url::parse(base)?;
    ensure!(
        upstream.host_str() == Some("127.0.0.1"),
        "fault proxy upstream must be loopback"
    );
    let upstream_port = upstream
        .port()
        .ok_or_else(|| anyhow::anyhow!("fault proxy upstream port absent"))?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let local = listener.local_addr()?;
    let job = thread::spawn(move || -> Result<Value> {
        let started = Instant::now();
        let mut downstream = loop {
            match listener.accept() {
                Ok((s, _)) => break s,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    ensure!(
                        started.elapsed() < Duration::from_secs(15),
                        "fault proxy accept timed out"
                    );
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => anyhow::bail!("fault proxy accept failed"),
            }
        };
        // macOS inherits the listener's nonblocking flag on accepted sockets.
        downstream.set_nonblocking(false)?;
        downstream.set_read_timeout(Some(Duration::from_secs(15)))?;
        downstream.set_write_timeout(Some(Duration::from_secs(5)))?;
        let mut request = Vec::new();
        let mut buffer = [0u8; 8192];
        let body_start;
        loop {
            ensure!(
                started.elapsed() < Duration::from_secs(15),
                "fault proxy request deadline"
            );
            let n = downstream
                .read(&mut buffer)
                .context("fault proxy downstream headers read failed")?;
            ensure!(n > 0, "fault proxy incomplete headers");
            request.extend_from_slice(&buffer[..n]);
            ensure!(
                request.len() as u64 <= LIMIT,
                "fault proxy request too large"
            );
            if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                body_start = end + 4;
                break;
            }
        }
        let headers = std::str::from_utf8(&request[..body_start])?;
        let length = headers
            .lines()
            .find_map(|line| {
                line.split_once(':')
                    .filter(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                    .map(|(_, value)| value.trim().parse::<usize>())
            })
            .ok_or_else(|| anyhow::anyhow!("fault proxy requires content length"))??;
        ensure!(
            length as u64 <= LIMIT && body_start + length <= LIMIT as usize,
            "fault proxy body too large"
        );
        while request.len() < body_start + length {
            ensure!(
                started.elapsed() < Duration::from_secs(15),
                "fault proxy body deadline"
            );
            let n = downstream
                .read(&mut buffer)
                .context("fault proxy downstream body read failed")?;
            ensure!(n > 0, "fault proxy incomplete body");
            request.extend_from_slice(&buffer[..n]);
        }
        let mut target = TcpStream::connect_timeout(
            &std::net::SocketAddr::from(([127, 0, 0, 1], upstream_port)),
            Duration::from_secs(5),
        )
        .context("fault proxy upstream connection failed")?;
        target.set_read_timeout(Some(Duration::from_secs(2)))?;
        target.set_write_timeout(Some(Duration::from_secs(5)))?;
        target
            .write_all(&request)
            .context("fault proxy upstream request write failed")?;
        let mut response = Vec::new();
        loop {
            ensure!(
                started.elapsed() < Duration::from_secs(60),
                "fault proxy response deadline"
            );
            match target.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => response.extend_from_slice(&buffer[..n]),
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    continue;
                }
                Err(error) => return Err(error.into()),
            }
            ensure!(
                response.len() as u64 <= LIMIT,
                "fault proxy response too large"
            );
        }
        ensure!(
            response.len() as u64 <= LIMIT,
            "fault proxy response too large"
        );
        let end = response
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or_else(|| anyhow::anyhow!("fault proxy response invalid"))?
            + 4;
        ensure!(
            std::str::from_utf8(&response[..end])?
                .lines()
                .next()
                .is_some_and(|s| s.contains(" 200 ") || s.contains(" 202 ")),
            "fault proxy upstream write did not succeed"
        );
        Ok(serde_json::from_slice(&response[end..])?)
    });
    let mut request = client
        .post(format!("http://{local}{path}"))
        .header("Connection", "close")
        .bearer_auth(token)
        .json(payload);
    if let Some(cookie) = cookie {
        request = request.header("cookie", cookie);
    }
    let outcome = request.send();
    ensure!(
        outcome.is_err(),
        "fault proxy unexpectedly delivered response"
    );
    job.join()
        .map_err(|_| anyhow::anyhow!("fault proxy thread failed"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "macos")]
    #[test]
    fn accepted_macos_socket_inherits_nonblocking_listener_mode() {
        use std::os::fd::AsRawFd;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let _client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let started = Instant::now();
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        started.elapsed() < Duration::from_secs(5),
                        "Mac socket accept deadline"
                    );
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("Mac socket accept failed: {error}"),
            }
        };
        let before = unsafe { libc::fcntl(stream.as_raw_fd(), libc::F_GETFL) };
        assert_ne!(before & libc::O_NONBLOCK, 0);
        stream.set_nonblocking(false).unwrap();
        let after = unsafe { libc::fcntl(stream.as_raw_fd(), libc::F_GETFL) };
        assert_eq!(after & libc::O_NONBLOCK, 0);
    }
    fn upstream(status: u16) -> (String, thread::JoinHandle<Result<Vec<u8>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let job = thread::spawn(move || fixture_response(listener, status));
        (origin, job)
    }
    fn fixture_response(listener: TcpListener, status: u16) -> Result<Vec<u8>> {
        let started = Instant::now();
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    ensure!(
                        started.elapsed() < Duration::from_secs(10),
                        "test upstream accept deadline"
                    );
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => return Err(error.into()),
            }
        };
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_secs(1)))?;
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        let mut request = Vec::new();
        let mut buffer = [0; 4096];
        loop {
            ensure!(
                started.elapsed() < Duration::from_secs(20),
                "test upstream read deadline"
            );
            let n = match stream.read(&mut buffer) {
                Ok(n) => n,
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            ensure!(n > 0, "test upstream request ended before complete body");
            request.extend_from_slice(&buffer[..n]);
            ensure!(
                request.len() as u64 <= LIMIT,
                "test upstream request oversized"
            );
            if let Some(end) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
                let length = std::str::from_utf8(&request[..end])?
                    .lines()
                    .find_map(|line| {
                        line.split_once(":")
                            .filter(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                            .map(|(_, value)| value.trim().parse::<usize>())
                    })
                    .ok_or_else(|| anyhow::anyhow!("test upstream length absent"))??;
                if request.len() >= end + 4 + length {
                    break;
                }
            }
        }
        let body = br#"{"persisted":true}"#;
        stream.write_all(
            format!(
                "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .as_bytes(),
        )?;
        stream.write_all(body)?;
        Ok(request)
    }
    #[test]
    fn accepted_browser_write_loses_response_and_preserves_cookie_and_key() {
        let (origin, job) = upstream(202);
        let client = super::super::release_support::http().unwrap();
        let result = discard_with_cookie(
            &client,
            &origin,
            "private-fixture",
            "/write",
            &json!({"key":"original"}),
            Some("session=fixture"),
        )
        .unwrap();
        assert_eq!(result["persisted"], true);
        let bytes = String::from_utf8(job.join().unwrap().unwrap()).unwrap();
        assert!(bytes.contains("cookie: session=fixture"));
        assert!(bytes.contains("{\"key\":\"original\"}"));
    }
    #[test]
    fn rejected_upstream_write_cannot_be_successful_lost_response_evidence() {
        let (origin, job) = upstream(401);
        let client = super::super::release_support::http().unwrap();
        let error = discard(
            &client,
            &origin,
            "private-fixture",
            "/write",
            &json!({"key":"original"}),
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "fault proxy upstream write did not succeed"
        );
        let request = String::from_utf8(job.join().unwrap().unwrap()).unwrap();
        assert!(request.contains("{\"key\":\"original\"}"));
        assert!(
            discard(
                &client,
                "http://foreign.example:123",
                "private-fixture",
                "/write",
                &json!({})
            )
            .is_err()
        );
    }
    #[test]
    fn upstream_fixture_exits_on_eof_instead_of_waiting_for_body_forever() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client
            .write_all(b"POST /write HTTP/1.1\r\nContent-Length: 18\r\n\r\n{}")
            .unwrap();
        drop(client);
        let started = Instant::now();
        assert!(
            fixture_response(listener, 200)
                .unwrap_err()
                .to_string()
                .contains("ended before complete body")
        );
        assert!(started.elapsed() < Duration::from_secs(2));
    }
    #[test]
    fn upstream_fixture_exits_when_proxy_never_connects() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let started = Instant::now();
        assert_eq!(
            fixture_response(listener, 200).unwrap_err().to_string(),
            "test upstream accept deadline"
        );
        assert!(started.elapsed() < Duration::from_secs(12));
    }
    #[test]
    fn parallel_proxy_exercises_require_actual_upstream_responses() {
        let client = super::super::release_support::http().unwrap();
        thread::scope(|scope| {
            let jobs: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        for status in [202, 401, 202, 401] {
                            let (origin, fixture) = upstream(status);
                            let outcome = discard(
                                &client,
                                &origin,
                                "fixture",
                                "/write",
                                &json!({"key":"original"}),
                            );
                            let received = fixture.join().unwrap();
                            assert!(
                                received.is_ok(),
                                "upstream fixture failed: {received:?}; proxy outcome: {outcome:?}"
                            );
                            let bytes = received.unwrap();
                            assert!(bytes.ends_with(b"{\"key\":\"original\"}"));
                            if status == 202 {
                                assert_eq!(outcome.unwrap()["persisted"], true);
                            } else {
                                assert_eq!(
                                    outcome.unwrap_err().to_string(),
                                    "fault proxy upstream write did not succeed"
                                );
                            }
                        }
                    })
                })
                .collect();
            for job in jobs {
                job.join().unwrap();
            }
        });
    }
}
