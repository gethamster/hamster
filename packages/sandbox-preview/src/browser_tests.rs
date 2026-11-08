use crate::tests::{Fixture, fixture, thread_owner, value};
use axum::{Router, body::Body, extract::State, http::Request, response::IntoResponse};
use std::{
    path::PathBuf,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

const TENANT_HOST: &str = "tenant-a.tryhamster.dev";

/// A stand-in for Studio's own sign-in page at `/auth/login`, the open page's
/// redirect target. It shows the URL it was reached at, so the proof screenshot
/// carries the `next` path Studio returns the member to.
fn sign_in(target: &str) -> String {
    format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Sign in</title><style>body{{font:16px system-ui,sans-serif;margin:0;display:grid;place-items:center;min-height:100vh;background:#fafafa;color:#18181b}}main{{width:34rem;padding:2rem;border:1px solid #e4e4e7;border-radius:12px;background:#fff}}h1{{font-size:1.25rem;margin:0 0 .5rem}}p{{color:#52525b;margin:0 0 .75rem;font-size:.875rem}}code{{display:block;font-size:.8rem;word-break:break-all;background:#f4f4f5;padding:.5rem;border-radius:6px}}</style></head><body><main><h1>Studio sign-in (test stand-in)</h1><p>The open page redirected a signed-out member to this URL. After sign-in, Studio returns them to the <b>next</b> path.</p><code id="target">{target}</code></main></body></html>"#
    )
}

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
    if host == TENANT_HOST && request.uri().path() == "/auth/login" {
        let target = request.uri().to_string();
        return axum::response::Html(sign_in(&target)).into_response();
    }
    let router = if crate::policy::preview_host(
        host,
        &app.config.preview_domain,
        &app.config.preview_host_prefix,
    ) {
        crate::public_router(app)
    } else {
        crate::control_router(app)
    };
    router.oneshot(request).await.expect("fixture router")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chromium_real_form_host_cookie_cookie_tossing_and_revocation() {
    control_handoff("pv").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chromium_cohort_form_host_cookie_and_revocation() {
    control_handoff("pv-r012345abcdef").await;
}

async fn control_handoff(prefix: &str) {
    let mut f = fixture();
    Arc::get_mut(&mut f.app.config)
        .expect("unshared config")
        .preview_host_prefix = prefix.into();
    browser_gate(f, "web/browser-test.mjs").await;
}

/// The hosted tenant shape: previews on `tryhamster.io`, a different site from
/// the tenant origin, so the handoff must survive a `SameSite=Strict` cookie.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chromium_open_page_signs_in_wakes_and_hands_off_cross_site_with_live_reload() {
    let mut f = fixture();
    let config = Arc::get_mut(&mut f.app.config).expect("unshared config");
    config.preview_host_prefix = "pv-tenant-a".into();
    config.preview_domain = "tryhamster.io".into();
    thread_owner(&f);
    f.backend.waking.store(1, Ordering::SeqCst);
    f.backend.app.store(true, Ordering::SeqCst);
    browser_gate(f, "web/open-browser-test.mjs").await;
}

async fn browser_gate(mut f: Fixture, script: &str) {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    f.app.web = root.join("web/dist");
    assert!(
        f.app.web.join("index.html").is_file(),
        "build preview web assets before the browser gate"
    );
    let prefix = f.app.config.preview_host_prefix.clone();
    let domain = f.app.config.preview_domain.clone();
    // The open page's code check runs against the service's own session-cap body.
    let sessions_full = value(crate::Error::sessions_full().into_response()).await;
    let fixture = serde_json::json!({"preview_host_prefix":prefix,"preview_domain":domain,
        "conversation":f.conversation,"thread":f.thread,
        "cookie_name":crate::policy::session_name("https://tenant-a.tryhamster.dev"),
        "sessions_full":sessions_full});
    let server =
        crate::wire_tests::Server::new(Router::new().fallback(front).with_state(f.app.clone()))
            .await;
    let target = url::Url::parse(&server.origin)
        .expect("fixture URL")
        .port()
        .expect("fixture port");
    let proxy = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("fixture proxy");
    let mut fixture = fixture;
    fixture["proxy"] = format!("http://{}", proxy.local_addr().expect("address")).into();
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
            let domain = domain.clone();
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
                        host == TENANT_HOST || crate::policy::preview_host(host, &domain, &prefix)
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
                tokio::select! {_=stop.cancelled()=>{},_=tokio::time::timeout(Duration::from_secs(90),request)=>{}}
            });
        }
    });
    let result = tokio::time::timeout(
        Duration::from_secs(90),
        tokio::process::Command::new("node")
            .arg(root.join(script))
            .env("PREVIEW_BROWSER_FIXTURE", fixture.to_string())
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
