//! Loopback TLS reverse proxy for local dev Bedrock routing.
//!
//! Chief, `minion-owner`, and `system-model-broker` enforce HTTPS with a private CA on
//! their broker and Studio authority endpoints. This proxy terminates TLS on shifted
//! loopback ports using a certificate signed by the local stack's CA (`tls/ca.crt`) and
//! forwards raw TCP streams to the plain HTTP local listeners.
use super::{
    layout::Layout,
    secrets::{private_dir, private_file},
};
use anyhow::{Context, Result, bail};
use std::{
    fs::File,
    future::Future,
    io::BufReader,
    net::SocketAddr,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::copy_bidirectional,
    net::{TcpListener, TcpStream},
    signal::unix::{SignalKind, signal},
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{ServerConfig, crypto::ring},
};

/// Mints `tls/loopback/tls.{crt,key}` signed by `tls/ca.{crt,key}` with SANs for
/// `127.0.0.1` and `localhost`, reusing an existing certificate if already present.
pub fn ensure_cert(layout: &Layout) -> Result<(PathBuf, PathBuf)> {
    super::gateway::ensure_pki(layout)?;
    let dir = layout.path("tls/loopback");
    let cert = dir.join("tls.crt");
    let key = dir.join("tls.key");
    if cert.is_file() && key.is_file() {
        return Ok((cert, key));
    }
    private_dir(&dir)?;
    private_file(&key, b"")?;
    let extensions = dir.join("extensions.cnf");
    private_file(
        &extensions,
        b"basicConstraints=critical,CA:FALSE\n\
          keyUsage=critical,digitalSignature\n\
          extendedKeyUsage=serverAuth\n\
          subjectAltName=IP:127.0.0.1,DNS:localhost\n",
    )?;
    let run = |args: &[&str]| -> Result<()> {
        let output = Command::new("openssl").args(args).output()?;
        anyhow::ensure!(
            output.status.success(),
            "local loopback certificate generation failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        Ok(())
    };
    let key_s = key.to_string_lossy();
    let csr = dir.join("request.csr").to_string_lossy().into_owned();
    run(&[
        "ecparam",
        "-name",
        "secp384r1",
        // macOS LibreSSL otherwise writes explicit curve parameters, which rustls refuses.
        "-param_enc",
        "named_curve",
        "-genkey",
        "-noout",
        "-out",
        &key_s,
    ])?;
    run(&[
        "req",
        "-new",
        "-sha384",
        "-key",
        &key_s,
        "-subj",
        "/CN=System local loopback",
        "-out",
        &csr,
    ])?;
    run(&[
        "x509",
        "-req",
        "-in",
        &csr,
        "-CA",
        &layout.path("tls/ca.crt").to_string_lossy(),
        "-CAkey",
        &layout.path("tls/ca.key").to_string_lossy(),
        "-set_serial",
        &format!("0x{}", uuid::Uuid::new_v4().simple()),
        "-days",
        "365",
        "-sha384",
        "-extfile",
        &extensions.to_string_lossy(),
        "-out",
        &cert.to_string_lossy(),
    ])?;
    Ok((cert, key))
}

/// Builds the supervised hidden subcommand `system dev _tls-proxy ...`.
pub fn command(cert: &Path, key: &Path, forwards: &[(u16, u16)]) -> Result<Command> {
    let exe = std::env::current_exe().context("resolving current system binary")?;
    let mut cmd = super::stack::command(exe);
    cmd.args(["dev", "_tls-proxy", "--cert"])
        .arg(cert)
        .arg("--key")
        .arg(key);
    for (tls_port, plain_port) in forwards {
        cmd.arg("--forward").arg(format!("{tls_port}={plain_port}"));
    }
    Ok(cmd)
}

/// Entrypoint for `system dev _tls-proxy --cert <p> --key <p> --forward <tls>=<plain>...`.
pub fn run_cli(args: &[&str]) -> Result<()> {
    let mut cert = None;
    let mut key = None;
    let mut forwards = Vec::new();
    let mut iter = args.iter().copied();
    while let Some(flag) = iter.next() {
        match flag {
            "--cert" => {
                cert = Some(PathBuf::from(
                    iter.next().context("--cert requires a path")?,
                ))
            }
            "--key" => key = Some(PathBuf::from(iter.next().context("--key requires a path")?)),
            "--forward" => {
                let spec = iter.next().context("--forward requires <tls>=<plain>")?;
                let (tls, plain) = spec
                    .split_once('=')
                    .with_context(|| format!("invalid --forward `{spec}`"))?;
                forwards.push((
                    tls.parse::<u16>()
                        .with_context(|| format!("invalid TLS port in `{spec}`"))?,
                    plain
                        .parse::<u16>()
                        .with_context(|| format!("invalid plain port in `{spec}`"))?,
                ));
            }
            other => bail!("unknown _tls-proxy flag `{other}`"),
        }
    }
    let cert = cert.context("--cert is required")?;
    let key = key.context("--key is required")?;
    anyhow::ensure!(!forwards.is_empty(), "at least one --forward is required");
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(serve(&cert, &key, &forwards))
}

fn load_acceptor(cert_path: &Path, key_path: &Path) -> Result<TlsAcceptor> {
    let certs: Vec<_> = rustls_pemfile::certs(&mut BufReader::new(File::open(cert_path)?))
        .collect::<std::io::Result<_>>()
        .context("reading loopback TLS certificate")?;
    anyhow::ensure!(!certs.is_empty(), "loopback TLS certificate is empty");
    let key = rustls_pemfile::private_key(&mut BufReader::new(File::open(key_path)?))
        .context("reading loopback TLS private key")?
        .context("loopback TLS private key is missing")?;
    let config = ServerConfig::builder_with_provider(Arc::new(ring::default_provider()))
        .with_safe_default_protocol_versions()
        .context("configuring TLS protocol versions")?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .context("building loopback TLS server config")?;
    Ok(TlsAcceptor::from(Arc::new(config)))
}

async fn serve(cert_path: &Path, key_path: &Path, forwards: &[(u16, u16)]) -> Result<()> {
    let acceptor = load_acceptor(cert_path, key_path)?;
    let mut tasks = Vec::with_capacity(forwards.len());
    for &(tls_port, plain_port) in forwards {
        let listener = TcpListener::bind(("127.0.0.1", tls_port))
            .await
            .with_context(|| format!("binding loopback TLS proxy on 127.0.0.1:{tls_port}"))?;
        let acceptor = acceptor.clone();
        tasks.push(tokio::spawn(async move {
            accept_loop(listener, acceptor, plain_port).await;
        }));
    }
    let mut sigterm = signal(SignalKind::terminate())?;
    tokio::select! {
        _ = sigterm.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    for task in tasks {
        task.abort();
    }
    Ok(())
}

/// Pause after a failed accept so the loop does not spin while the cause (for example
/// running out of file descriptors) lasts.
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

async fn accept_loop(listener: TcpListener, acceptor: TlsAcceptor, plain_port: u16) {
    let listener = &listener;
    forward_each(move || listener.accept(), acceptor, plain_port).await;
}

/// Forwards every accepted connection to `plain_port`. A failed accept is logged and
/// retried: one error such as EMFILE must not leave the port dead for the rest of the
/// stack's life.
async fn forward_each<A>(mut accept: impl FnMut() -> A, acceptor: TlsAcceptor, plain_port: u16)
where
    A: Future<Output = std::io::Result<(TcpStream, SocketAddr)>>,
{
    let mut log = AcceptLog::default();
    loop {
        match accept().await {
            Ok((stream, _)) => {
                if let Some(line) = log.accepted() {
                    eprintln!("loopback TLS proxy for 127.0.0.1:{plain_port}: {line}");
                }
                tokio::spawn(forward(acceptor.clone(), stream, plain_port));
            }
            Err(error) => {
                if let Some(line) = log.failed(&error) {
                    eprintln!("loopback TLS proxy for 127.0.0.1:{plain_port}: {line}");
                }
                tokio::time::sleep(ACCEPT_RETRY).await;
            }
        }
    }
}

/// Keeps a lasting accept failure to a few log lines: the first error, each change of
/// error, and the recovery, rather than one line per retry.
#[derive(Default)]
struct AcceptLog {
    last: Option<String>,
    failures: u64,
}

impl AcceptLog {
    fn failed(&mut self, error: &std::io::Error) -> Option<String> {
        self.failures += 1;
        let text = error.to_string();
        if self.last.as_deref() == Some(text.as_str()) {
            return None;
        }
        self.last = Some(text.clone());
        Some(format!("accept failed ({text}); still accepting"))
    }

    fn accepted(&mut self) -> Option<String> {
        self.last.take()?;
        let failures = std::mem::take(&mut self.failures);
        Some(format!("accepting again after {failures} failed accepts"))
    }
}

async fn forward(acceptor: TlsAcceptor, stream: TcpStream, plain_port: u16) {
    let Ok(mut tls) = acceptor.accept(stream).await else {
        return;
    };
    let mut upstream = match TcpStream::connect(("127.0.0.1", plain_port)).await {
        Ok(upstream) => upstream,
        Err(error) => {
            eprintln!("loopback TLS proxy: connecting to 127.0.0.1:{plain_port} failed ({error})");
            return;
        }
    };
    let _ = copy_bidirectional(&mut tls, &mut upstream).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn test_layout_with_ca(dir: &Path) -> Layout {
        let layout = Layout {
            system: dir.join("source"),
            adam_override: None,
            state: dir.to_path_buf(),
            openshell: dir.join("unused-openshell"),
            openshell_gateway: dir.join("unused-gateway"),
        };
        let tls = layout.path("tls");
        fs::create_dir_all(&tls).unwrap();
        let output = Command::new("openssl")
            .args([
                "req",
                "-new",
                "-x509",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:P-384",
                "-pkeyopt",
                "ec_param_enc:named_curve",
                "-nodes",
                "-sha384",
                "-days",
                "1",
                "-subj",
                "/CN=Local loopback test CA",
                "-addext",
                "basicConstraints=critical,CA:TRUE",
                "-keyout",
                tls.join("ca.key").to_str().unwrap(),
                "-out",
                tls.join("ca.crt").to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        layout
    }

    #[test]
    fn loopback_cert_verifies_for_server_and_loopback_sans() {
        let dir = tempfile::tempdir().unwrap();
        let layout = test_layout_with_ca(dir.path());
        let (cert, key) = ensure_cert(&layout).unwrap();
        assert!(cert.is_file() && key.is_file());

        let verify = Command::new("openssl")
            .args([
                "verify",
                "-purpose",
                "sslserver",
                "-CAfile",
                layout.path("tls/ca.crt").to_str().unwrap(),
                cert.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(
            verify.status.success(),
            "{}",
            String::from_utf8_lossy(&verify.stderr)
        );

        let text = Command::new("openssl")
            .args(["x509", "-in", cert.to_str().unwrap(), "-text", "-noout"])
            .output()
            .unwrap();
        let stdout = String::from_utf8(text.stdout).unwrap();
        assert!(stdout.contains("IP Address:127.0.0.1"), "{stdout}");
        assert!(stdout.contains("DNS:localhost"), "{stdout}");

        // Second call reuses the existing certificate without regenerating.
        let original = fs::read(&cert).unwrap();
        let (cert2, _) = ensure_cert(&layout).unwrap();
        assert_eq!(cert2, cert);
        assert_eq!(fs::read(&cert).unwrap(), original);
    }

    /// Plain HTTP upstream answering one `GET /ping` with `pong`.
    async fn pong_upstream() -> (u16, tokio::task::JoinHandle<()>) {
        let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let plain_port = upstream.local_addr().unwrap().port();
        let upstream_task = tokio::spawn(async move {
            let (mut sock, _) = upstream.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let n = sock.read(&mut buf).await.unwrap();
            assert!(
                String::from_utf8_lossy(&buf[..n]).starts_with("GET /ping HTTP/1.1"),
                "{}",
                String::from_utf8_lossy(&buf[..n])
            );
            sock.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\npong",
            )
            .await
            .unwrap();
        });
        (plain_port, upstream_task)
    }

    async fn https_get_ping(layout: &Layout, tls_port: u16) -> String {
        let ca_pem = fs::read(layout.path("tls/ca.crt")).unwrap();
        let ca = reqwest::Certificate::from_pem(&ca_pem).unwrap();
        let client = reqwest::Client::builder()
            .no_proxy()
            .tls_built_in_root_certs(false)
            .add_root_certificate(ca)
            .build()
            .unwrap();
        client
            .get(format!("https://127.0.0.1:{tls_port}/ping"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn tls_proxy_forwards_https_to_plain_http() {
        let dir = tempfile::tempdir().unwrap();
        let layout = test_layout_with_ca(dir.path());
        let (cert, key) = ensure_cert(&layout).unwrap();
        let acceptor = load_acceptor(&cert, &key).unwrap();
        let (plain_port, upstream_task) = pong_upstream().await;

        // TLS proxy listener on an ephemeral port.
        let proxy = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let tls_port = proxy.local_addr().unwrap().port();
        let proxy_task = tokio::spawn(accept_loop(proxy, acceptor, plain_port));

        assert_eq!(https_get_ping(&layout, tls_port).await, "pong");
        upstream_task.await.unwrap();
        proxy_task.abort();
    }

    #[test]
    fn a_lasting_accept_error_logs_once_then_on_change_and_recovery() {
        let emfile = std::io::Error::from_raw_os_error(libc::EMFILE);
        let enfile = std::io::Error::from_raw_os_error(libc::ENFILE);
        let mut log = AcceptLog::default();
        assert_eq!(log.accepted(), None);
        assert!(log.failed(&emfile).unwrap().starts_with("accept failed ("));
        for _ in 0..50 {
            assert_eq!(log.failed(&emfile), None);
        }
        assert!(log.failed(&enfile).is_some());
        assert_eq!(
            log.accepted().as_deref(),
            Some("accepting again after 52 failed accepts")
        );
        assert_eq!(log.accepted(), None);
        assert!(log.failed(&emfile).is_some());
    }

    #[tokio::test]
    async fn tls_proxy_keeps_accepting_after_an_accept_error() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let layout = test_layout_with_ca(dir.path());
        let (cert, key) = ensure_cert(&layout).unwrap();
        let acceptor = load_acceptor(&cert, &key).unwrap();
        let (plain_port, upstream_task) = pong_upstream().await;

        let proxy = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let tls_port = proxy.local_addr().unwrap().port();
        let accepts = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&accepts);
        // The first accept fails as it does when the process runs out of file
        // descriptors; every later one is the real listener's.
        let proxy_task = tokio::spawn(async move {
            let proxy = &proxy;
            let accept = move || {
                let first = counted.fetch_add(1, Ordering::SeqCst) == 0;
                async move {
                    if first {
                        Err(std::io::Error::from_raw_os_error(libc::EMFILE))
                    } else {
                        proxy.accept().await
                    }
                }
            };
            forward_each(accept, acceptor, plain_port).await;
        });

        let body = tokio::time::timeout(Duration::from_secs(10), https_get_ping(&layout, tls_port))
            .await
            .expect("the proxy stopped accepting after one accept error");
        assert_eq!(body, "pong");
        assert!(accepts.load(Ordering::SeqCst) >= 2);
        upstream_task.await.unwrap();
        proxy_task.abort();
    }
}
