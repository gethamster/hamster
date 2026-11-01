use crate::tests::fixture;
use axum::{Router, body::Body, extract::State, http::Request};
use std::{path::PathBuf, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

async fn front(
    State(app): State<crate::App>,
    mut request: Request<Body>,
) -> axum::response::Response {
    // Model the TLS sidecar's HTTP/2 authority -> HTTP/1 Host conversion.
    if !request.headers().contains_key("host")
        && let Some(authority) = request.uri().authority()
    {
        let value = authority.as_str().parse().expect("fixture authority");
        request.headers_mut().insert("host", value);
    }
    let host = crate::policy::single(request.headers(), "host").expect("fixture Host");
    let router =
        if crate::policy::preview_host(host, "tryhamster.dev", &app.config.preview_host_prefix) {
            crate::public_router(app)
        } else {
            crate::control_router(app)
        };
    router.oneshot(request).await.expect("fixture router")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chromium_real_form_host_cookie_cookie_tossing_and_revocation() {
    browser_handoff("pv").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chromium_cohort_form_host_cookie_and_revocation() {
    browser_handoff("pv-r012345abcdef").await;
}

async fn browser_handoff(prefix: &str) {
    let mut f = fixture();
    std::sync::Arc::get_mut(&mut f.app.config)
        .expect("unshared config")
        .preview_host_prefix = prefix.into();
    let prefix = prefix.to_owned();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    f.app.web = root.join("web/dist");
    assert!(
        f.app.web.join("index.html").is_file(),
        "build preview web assets before the browser gate"
    );
    let server =
        crate::wire_tests::Server::new(Router::new().fallback(front).with_state(f.app)).await;
    let target = url::Url::parse(&server.origin)
        .expect("fixture URL")
        .port()
        .expect("fixture port");
    let proxy = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("fixture proxy");
    let config = serde_json::json!({"proxy":format!("http://{}",proxy.local_addr().expect("address")),
        "preview_host_prefix":prefix,"conversation":f.conversation,"cookie_name":crate::policy::session_name("https://tenant-a.tryhamster.dev")});
    let stop = CancellationToken::new();
    let proxy_stop = stop.clone();
    let proxy_task = tokio::spawn(async move {
        loop {
            let accepted =
                tokio::select! {_=proxy_stop.cancelled()=>break, accepted=proxy.accept()=>accepted};
            let Ok((mut browser, _)) = accepted else {
                break;
            };
            let stop = proxy_stop.clone();
            let prefix = prefix.clone();
            tokio::spawn(async move {
                let request = async {
                    let mut bytes = Vec::new();
                    while !bytes.ends_with(b"\r\n\r\n") && bytes.len() < 8192 {
                        let byte = browser.read_u8().await?;
                        bytes.push(byte);
                    }
                    let text = String::from_utf8_lossy(&bytes);
                    let authority = text.split_whitespace().nth(1).unwrap_or("");
                    let allowed = authority.strip_suffix(":443").is_some_and(|host| {
                        host == "tenant-a.tryhamster.dev"
                            || crate::policy::preview_host(host, "tryhamster.dev", &prefix)
                    });
                    if !text.starts_with("CONNECT ") || !allowed {
                        browser
                            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
                            .await?;
                        return Ok::<(), std::io::Error>(());
                    }
                    let mut upstream =
                        tokio::net::TcpStream::connect(("127.0.0.1", target)).await?;
                    browser
                        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                        .await?;
                    tokio::io::copy_bidirectional(&mut browser, &mut upstream).await?;
                    Ok(())
                };
                tokio::select! {_=stop.cancelled()=>{},_=tokio::time::timeout(Duration::from_secs(60),request)=>{}}
            });
        }
    });
    let result = tokio::time::timeout(
        Duration::from_secs(60),
        tokio::process::Command::new("node")
            .arg(root.join("web/browser-test.mjs"))
            .env("PREVIEW_BROWSER_FIXTURE", config.to_string())
            .kill_on_drop(true)
            .output(),
    )
    .await;
    stop.cancel();
    proxy_task.abort();
    let result = result
        .expect("bounded browser gate")
        .expect("node browser gate");
    assert!(
        result.status.success(),
        "browser fixture failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let report: serde_json::Value =
        serde_json::from_slice(&result.stdout).expect("browser evidence JSON");
    assert_eq!(report["status"], "PASS");
}
