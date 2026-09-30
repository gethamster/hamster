//! HTTP acceptance for the three native example executables, in temporary state.
use anyhow::{Result, anyhow, bail, ensure};
use reqwest::{Method, blocking::Client, redirect::Policy};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub fn run(bin_dir: &Path) -> Result<Value> {
    let directory = tempfile::tempdir()?;
    let client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(6))
        .build()
        .map_err(|_| anyhow!("cannot initialize example acceptance client"))?;
    let results = ["hello","calculator","notes"].iter().map(|app| {
        let data = directory.path().join(format!("{app}.sqlite"));
        let running = Running::start(&bin_dir.join(app), &data, &client)?;
        verify(app, running.port, &client)?;
        running.stop()?;
        if *app == "notes" {
            let running = Running::start(&bin_dir.join(app), &data, &client)?;
            ensure!(get(&client,running.port,Method::GET,"/notes",None)?.1.contains("first note &lt;img&gt;"),"Notes did not preserve escaped content across restart");
            running.stop()?;
        }
        Ok(json!({"project":app,"http":true,"health":true,"identity":true,"validation":true,"persistence":if *app == "notes" {json!(true)} else {Value::Null}}))
    }).collect::<Result<Vec<_>>>()?;
    Ok(json!({"schema_version":1,"verified":true,"projects":results}))
}

struct Running {
    child: Child,
    port: u16,
}
impl Running {
    fn start(binary: &Path, data: &Path, client: &Client) -> Result<Self> {
        let reserve = TcpListener::bind("127.0.0.1:0")?;
        let port = reserve.local_addr()?.port();
        drop(reserve);
        let child = Command::new(binary)
            .env("LISTEN_ADDR", format!("127.0.0.1:{port}"))
            .env("SQLITE_PATH", data)
            .env("BUILT_COMMIT", "tested-commit")
            .env("IMAGE_DIGEST", "sha256:tested-image")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| anyhow!("cannot start example executable"))?;
        let mut running = Self { child, port };
        for _ in 0..100 {
            ensure!(
                running.child.try_wait()?.is_none(),
                "example executable exited before becoming healthy"
            );
            if get(client, port, Method::GET, "/healthz", None)
                .is_ok_and(|(status, _)| status == 200)
            {
                return Ok(running);
            }
            thread::sleep(Duration::from_millis(20));
        }
        bail!("example executable did not become healthy")
    }
    fn stop(mut self) -> Result<()> {
        if self.child.try_wait()?.is_some() {
            return Ok(());
        }
        unsafe {
            libc::kill(self.child.id() as i32, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(6);
        while self.child.try_wait()?.is_none() {
            ensure!(Instant::now() < deadline, "example executable did not stop");
            thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn get(
    client: &Client,
    port: u16,
    method: Method,
    path: &str,
    body: Option<&str>,
) -> Result<(u16, String)> {
    let message = client.request(method, format!("http://127.0.0.1:{port}{path}"));
    let message = if let Some(body) = body {
        message.body(body.to_owned())
    } else {
        message
    };
    let response = message
        .send()
        .map_err(|_| anyhow!("example HTTP request failed"))?;
    let status = response.status().as_u16();
    let mut bytes = Vec::new();
    response.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 1024 * 1024,
        "example HTTP response exceeds limit"
    );
    Ok((
        status,
        String::from_utf8(bytes).map_err(|_| anyhow!("example returned invalid UTF-8"))?,
    ))
}

fn verify(app: &str, port: u16, client: &Client) -> Result<()> {
    validate_identity(app, &get(client, port, Method::GET, "/identity", None)?.1)?;
    ensure!(
        get(client, port, Method::GET, "/missing", None)?.0 == 404,
        "unknown example route was not rejected"
    );
    match app {
        "hello" => ensure!(
            get(client, port, Method::GET, "/", None)?
                .1
                .contains("Hello from Local"),
            "Hello greeting missing"
        ),
        "calculator" => {
            ensure!(
                get(client, port, Method::GET, "/calculate?a=2&b=3", None)? == (200, "5\n".into()),
                "Calculator returned wrong sum"
            );
            ensure!(
                get(client, port, Method::GET, "/calculate?a=bad&b=3", None)?.0 == 400,
                "Calculator accepted invalid number"
            );
        }
        "notes" => {
            ensure!(
                get(
                    client,
                    port,
                    Method::POST,
                    "/notes",
                    Some("first note <img>")
                )?
                .0 == 201,
                "Notes creation failed"
            );
            ensure!(
                get(client, port, Method::GET, "/notes", None)?
                    .1
                    .contains("first note &lt;img&gt;"),
                "Notes did not escape stored text"
            );
            ensure!(
                get(
                    client,
                    port,
                    Method::POST,
                    "/notes",
                    Some(&"x".repeat(4097))
                )?
                .0 == 400,
                "Notes accepted oversized content"
            );
        }
        _ => bail!("unknown example project"),
    }
    malformed_request(port)
}

fn validate_identity(app: &str, body: &str) -> Result<()> {
    let identity: Value =
        serde_json::from_str(body).map_err(|_| anyhow!("example identity is not JSON"))?;
    ensure!(
        identity["project"] == app,
        "example project identity differs"
    );
    ensure!(
        identity["built_commit"] == "tested-commit",
        "example commit identity differs"
    );
    ensure!(
        identity["image_digest"] == "sha256:tested-image",
        "example image identity differs"
    );
    Ok(())
}

fn malformed_request(port: u16) -> Result<()> {
    let mut client = TcpStream::connect_timeout(
        &format!("127.0.0.1:{port}").parse()?,
        Duration::from_secs(6),
    )?;
    client.set_read_timeout(Some(Duration::from_secs(6)))?;
    client.set_write_timeout(Some(Duration::from_secs(6)))?;
    client.write_all(b"POST /notes HTTP/1.1\r\nContent-Length: 0\r\nContent-Length: 1\r\n\r\n")?;
    let mut response = Vec::new();
    while !response.windows(2).any(|pair| pair == b"\r\n") {
        ensure!(response.len() < 4096, "example status line exceeds limit");
        let mut chunk = [0; 1024];
        let count = client.read(&mut chunk)?;
        ensure!(count > 0, "example response ended before status line");
        response.extend_from_slice(&chunk[..count]);
    }
    validate_bad_request(&response)
}

fn validate_bad_request(response: &[u8]) -> Result<()> {
    let end = response
        .windows(2)
        .position(|pair| pair == b"\r\n")
        .ok_or_else(|| anyhow!("example response has no status line"))?;
    ensure!(
        &response[..end] == b"HTTP/1.1 400 Bad Request"
            || &response[..end] == b"HTTP/1.0 400 Bad Request",
        "example accepted duplicate Content-Length"
    );
    Ok(())
}

#[cfg(test)]
#[path = "examples_tests.rs"]
mod tests;
