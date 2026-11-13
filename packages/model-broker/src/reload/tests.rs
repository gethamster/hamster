use super::*;
use crate::tests::{
    Fixture, REFUSED, TERMINAL, TEST_CA, config_value, ingress, only_tenant, request_as,
    write_config, write_private,
};
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use tower::ServiceExt;

/// A configuration of `tenants`, each with its own authority file in `directory`. Each
/// tenant's Studio is a closed local port: a request its binding admits gets 503, and
/// nothing leaves this host.
fn tenants_config(directory: &Path, tenants: &[&str]) -> serde_json::Value {
    let mut config = config_value(Path::new("/unused"));
    let template = config["tenants"][0].take();
    config["tenants"] = tenants
        .iter()
        .map(|id| {
            let authority = directory.join(format!("{id}.authority"));
            write_private(
                &authority,
                format!("{id}-studio-authority-{}", "x".repeat(32)).as_bytes(),
            );
            let mut tenant = template.clone();
            tenant["tenant_id"] = json!(id);
            tenant["ingress_token_sha256"] =
                json!(hex::encode(Sha256::digest(ingress(id).as_bytes())));
            tenant["studio_url"] = json!(format!("https://{REFUSED}/"));
            tenant["studio_authority_file"] = json!(authority);
            tenant["connections"][0]["federation"]["tenant"] = json!(id);
            tenant
        })
        .collect();
    config
}

/// Gives `tenant` billing with its outbox at `directory/outbox`, and so a completion
/// outbox at `directory/outbox/completions`.
fn bill(directory: &Path, tenant: &mut serde_json::Value, outbox: &str) {
    let id = tenant["tenant_id"].as_str().unwrap().to_owned();
    let authority = directory.join(format!("{id}.billing"));
    write_private(
        &authority,
        format!("{id}-billing-authority-{}", "y".repeat(32)).as_bytes(),
    );
    tenant["billing"] = json!({"url":format!("https://{REFUSED}/"),"ca_pem":TEST_CA,"authority_file":authority,"outbox_dir":directory.join(outbox)});
}

/// Gives every tenant of `config` billing in `directory/<id>-billing`.
fn with_billing(directory: &Path, config: &mut serde_json::Value) {
    for tenant in config["tenants"].as_array_mut().unwrap() {
        let outbox = format!("{}-billing", tenant["tenant_id"].as_str().unwrap());
        bill(directory, tenant, &outbox);
    }
}

/// The SHA-256 of the file at `path`, in lowercase hex.
fn digest(path: &Path) -> String {
    hex::encode(Sha256::digest(std::fs::read(path).unwrap()))
}

/// Every path under `directory`, to compare a tree before and after.
fn tree(directory: &Path) -> std::collections::BTreeSet<PathBuf> {
    let mut paths = std::collections::BTreeSet::new();
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            paths.extend(tree(&path));
        }
        paths.insert(path);
    }
    paths
}

async fn status(broker: &Broker, request: Request<Body>) -> StatusCode {
    broker
        .clone()
        .router()
        .oneshot(request)
        .await
        .unwrap()
        .status()
}

fn without_permit(id: &str) -> Request<Body> {
    let mut request = request_as(id);
    request.headers_mut().remove("authorization");
    request
}

async fn readiness(broker: &Broker) -> (StatusCode, serde_json::Value) {
    let response = broker
        .clone()
        .router()
        .oneshot(Request::get("/readyz").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 1024).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

/// The readiness answer of a broker that loaded the file with digest `loaded`.
fn ready(
    loaded: &str,
    candidate: Option<&str>,
    accepted: Option<bool>,
) -> (StatusCode, serde_json::Value) {
    (
        StatusCode::OK,
        json!({"configuration_sha256": loaded, "candidate_sha256": candidate, "candidate_accepted": accepted}),
    )
}

/// Collects what the broker logs on this thread while it lives.
struct Logs {
    written: Arc<Mutex<Vec<u8>>>,
    _guard: tracing::subscriber::DefaultGuard,
}
struct LogWriter(Arc<Mutex<Vec<u8>>>);
impl std::io::Write for LogWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl Logs {
    fn capture() -> Self {
        let written = Arc::new(Mutex::new(Vec::new()));
        let writer = written.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .with_writer(move || LogWriter(writer.clone()))
            .finish();
        Self {
            written,
            _guard: tracing::subscriber::set_default(subscriber),
        }
    }
    fn lines(&self, message: &str) -> Vec<String> {
        String::from_utf8(self.written.lock().unwrap().clone())
            .unwrap()
            .lines()
            .filter(|line| line.contains(message))
            .map(str::to_owned)
            .collect()
    }
    /// No line carries a credential or an authority.
    fn assert_no_secret(&self) {
        let all = self.lines("");
        assert!(
            all.iter().all(|line| !line.contains("authority-")
                && !line.contains(&ingress("one"))
                && !line.contains(&ingress("two"))),
            "{all:#?}"
        );
    }
}

const DELTA: &str = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\n";

/// Admits a call from the fixture's tenant "one", loads a file of `tenants` while the
/// call's response streams, then lets the provider finish. The call streams to its end
/// and settles with the binding it was admitted with: the fixture's Studio, which the
/// file does not name.
async fn reload_during_a_call(tenants: &[&str]) -> (Fixture, tempfile::TempDir) {
    let mut f = Fixture::new().await;
    f.claim(f.lease()).await;
    f.completion().await;
    let release = Arc::new(tokio::sync::Notify::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let held = release.clone();
    let app = axum::Router::new().route(
        "/v1/responses",
        axum::routing::post(move || {
            let held = held.clone();
            async move {
                let stream = async_stream::stream! {
                    yield Ok::<_, std::io::Error>(bytes::Bytes::from_static(DELTA.as_bytes()));
                    held.notified().await;
                    yield Ok(bytes::Bytes::from_static(TERMINAL.as_bytes()));
                };
                (
                    [("content-type", "text/event-stream")],
                    Body::from_stream(stream),
                )
            }
        }),
    );
    let provider = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    only_tenant(&mut f.broker).connections[0].endpoint = format!("http://{address}/v1/responses");
    let response = f
        .broker
        .clone()
        .router()
        .oneshot(f.request())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let directory = tempfile::tempdir().unwrap();
    let path = write_config(directory.path(), &tenants_config(directory.path(), tenants));
    f.broker.watcher(path.clone()).tick();
    assert_eq!(f.broker.table().inputs.sha256, digest(&path));
    release.notify_one();
    assert_eq!(
        to_bytes(response.into_body(), 8192).await.unwrap(),
        format!("{DELTA}{TERMINAL}")
    );
    assert_eq!(f.receipt().await["outcome"], "completed");
    provider.abort();
    (f, directory)
}

async fn claims(f: &Fixture) -> usize {
    f.studio
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == "/internal/models/claim")
        .count()
}

#[tokio::test]
async fn a_changed_valid_file_is_loaded_without_a_restart_and_spares_the_call_in_progress() {
    let (f, _directory) = reload_during_a_call(&["one", "two"]).await;
    // The new table admits both tenants, each with its new binding: a Studio that refuses
    // the connection.
    assert_eq!(
        status(&f.broker, request_as("one")).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        status(&f.broker, request_as("two")).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(claims(&f).await, 1);
}

#[tokio::test]
async fn a_removed_tenant_finishes_its_call_in_progress_and_is_unknown_after() {
    let (f, _directory) = reload_during_a_call(&["two"]).await;
    assert_eq!(
        status(&f.broker, request_as("one")).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status(&f.broker, request_as("two")).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(claims(&f).await, 1);
}

#[tokio::test]
async fn a_rejected_file_keeps_the_running_table_and_is_logged_once_per_file() {
    let directory = tempfile::tempdir().unwrap();
    let path = write_config(
        directory.path(),
        &tenants_config(directory.path(), &["one"]),
    );
    let loaded = digest(&path);
    let broker = Broker::load(&path).unwrap();
    let mut watcher = broker.watcher(path.clone());
    let logs = Logs::capture();
    // The file adds tenant "two" but names tenant "one" twice: the whole file is refused.
    let mut config = tenants_config(directory.path(), &["one", "two"]);
    let one = config["tenants"][0].clone();
    config["tenants"].as_array_mut().unwrap().push(one);
    write_config(directory.path(), &config);
    let duplicate = digest(&path);
    for _ in 0..3 {
        watcher.tick();
    }
    assert_eq!(readiness(&broker).await, ready(&loaded, None, None));
    assert_eq!(
        status(&broker, request_as("one")).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        status(&broker, request_as("two")).await,
        StatusCode::UNAUTHORIZED
    );
    // Another rejected file is logged once more.
    write_private(&path, b"{\"tenants\":");
    let truncated = digest(&path);
    for _ in 0..3 {
        watcher.tick();
    }
    let rejected = logs.lines("configuration_rejected");
    assert_eq!(rejected.len(), 2, "{rejected:#?}");
    assert!(rejected[0].contains(&duplicate) && rejected[0].contains("duplicate tenant"));
    assert!(rejected[1].contains(&truncated) && rejected[1].contains("line 1 column 11"));
    // A valid file is loaded and logged with its digest and its tenant count.
    write_config(
        directory.path(),
        &tenants_config(directory.path(), &["one", "two"]),
    );
    watcher.tick();
    let installed = logs.lines("configuration_loaded");
    assert_eq!(installed.len(), 1, "{installed:#?}");
    assert!(installed[0].contains(&digest(&path)) && installed[0].contains("tenants=2"));
    logs.assert_no_secret();
}

/// A tenant whose binding is unchanged is the running tenant itself after a reload: the
/// same limits, outboxes and credential sources. A changed binding starts new credential
/// sources and keeps the tenant's limits and outboxes.
#[tokio::test]
async fn a_kept_tenant_keeps_its_runtime_and_a_changed_one_keeps_its_limits() {
    let directory = tempfile::tempdir().unwrap();
    let mut config = tenants_config(directory.path(), &["one", "two"]);
    with_billing(directory.path(), &mut config);
    let mut first = config.clone();
    first["tenants"].as_array_mut().unwrap().truncate(1);
    let path = write_config(directory.path(), &first);
    let broker = Broker::load(&path).unwrap();
    let mut watcher = broker.watcher(path.clone());
    let before = broker.table().tenants[0].clone();
    // A request without a call permit uses the rate window and is refused before Studio.
    for _ in 0..60 {
        assert_eq!(
            status(&broker, without_permit("one")).await,
            StatusCode::UNAUTHORIZED
        );
    }
    write_config(directory.path(), &config);
    watcher.tick();
    assert_eq!(broker.table().inputs.sha256, digest(&path));
    let kept = broker.table().tenants[0].clone();
    assert!(Arc::ptr_eq(&before, &kept));
    assert!(Arc::ptr_eq(&before.limits, &kept.limits));
    assert!(Arc::ptr_eq(
        &before.connections[0].source,
        &kept.connections[0].source
    ));
    assert_eq!(
        status(&broker, request_as("one")).await,
        StatusCode::TOO_MANY_REQUESTS
    );
    // A new model allowlist changes the binding.
    config["tenants"][0]["connections"][0]["models"] = json!(["gpt-test", "gpt-other"]);
    write_config(directory.path(), &config);
    watcher.tick();
    let changed = broker.table().tenants[0].clone();
    assert!(!Arc::ptr_eq(
        &before.connections[0].source,
        &changed.connections[0].source
    ));
    assert!(Arc::ptr_eq(&before.limits, &changed.limits));
    assert!(Arc::ptr_eq(
        before.completions.as_ref().unwrap(),
        changed.completions.as_ref().unwrap()
    ));
    assert!(Arc::ptr_eq(
        &before.billing.as_ref().unwrap().outbox,
        &changed.billing.as_ref().unwrap().outbox
    ));
    assert_eq!(
        status(&broker, request_as("one")).await,
        StatusCode::TOO_MANY_REQUESTS
    );
}

/// A call in progress holds the tenant it was admitted with, and so its outboxes. Each
/// sequence here once gave that call and the new table two outboxes on one directory,
/// each with its own lock, so both could send one receipt.
#[tokio::test]
async fn an_outbox_directory_has_one_outbox_and_one_delivery_whatever_reloads_do() {
    let cases: [(&str, &[&[(&str, &str)]]); 3] = [
        (
            "removed and added again",
            &[&[("one", "one-billing")], &[], &[("one", "one-billing")]],
        ),
        (
            "renamed, same directory",
            &[&[("one", "shared")], &[("three", "shared")]],
        ),
        (
            "moved away and back",
            &[&[("one", "a")], &[("one", "b")], &[("one", "a")]],
        ),
    ];
    for (case, steps) in cases {
        let directory = tempfile::tempdir().unwrap();
        let config_of = |tenants: &[(&str, &str)]| {
            let ids: Vec<&str> = tenants.iter().map(|(id, _)| *id).collect();
            let mut config = tenants_config(directory.path(), &ids);
            for (tenant, (_, outbox)) in config["tenants"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .zip(tenants)
            {
                bill(directory.path(), tenant, outbox);
            }
            config
        };
        let path = write_config(directory.path(), &config_of(steps[0]));
        let broker = Broker::load(&path).unwrap();
        let mut watcher = broker.watcher(path.clone());
        let held = broker.table().tenants[0].clone();
        for step in &steps[1..] {
            write_config(directory.path(), &config_of(step));
            watcher.tick();
            assert_eq!(broker.table().inputs.sha256, digest(&path), "{case}");
        }
        let now = broker.table().tenants[0].clone();
        let (held_billing, now_billing) = (
            &held.billing.as_ref().unwrap().outbox,
            &now.billing.as_ref().unwrap().outbox,
        );
        // A pending receipt that the call and the new table flush at once is sent once.
        std::fs::write(
            directory.path().join(steps[0][0].1).join("receipt.json"),
            b"{}",
        )
        .unwrap();
        let delivered = AtomicUsize::new(0);
        let deliver = |_| async {
            delivered.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(20)).await;
            Ok(())
        };
        let _ = tokio::join!(held_billing.flush(&deliver), now_billing.flush(&deliver));
        assert_eq!(delivered.load(Ordering::SeqCst), 1, "{case}");
        assert!(Arc::ptr_eq(held_billing, now_billing), "{case}");
        assert!(
            Arc::ptr_eq(
                held.completions.as_ref().unwrap(),
                now.completions.as_ref().unwrap()
            ),
            "{case}"
        );
    }
}

/// A delivery round sends what the loaded tenants hold. A tenant a reload removed is not
/// in it: its receipts stay in its directory.
#[tokio::test]
async fn a_delivery_round_sends_only_what_loaded_tenants_hold() {
    let directory = tempfile::tempdir().unwrap();
    let mut config = tenants_config(directory.path(), &["one", "two"]);
    with_billing(directory.path(), &mut config);
    let path = write_config(directory.path(), &config);
    let broker = Broker::load(&path).unwrap();
    let mut watcher = broker.watcher(path.clone());
    for id in ["one", "two"] {
        std::fs::write(
            directory
                .path()
                .join(format!("{id}-billing"))
                .join("receipt.json"),
            b"{}",
        )
        .unwrap();
    }
    config["tenants"].as_array_mut().unwrap().remove(0);
    write_config(directory.path(), &config);
    watcher.tick();
    let logs = Logs::capture();
    deliver_pending(&broker.table()).await;
    // Tenant two's billing authority refuses the connection; tenant one's is not tried.
    assert_eq!(
        logs.lines("Hosted inference receipt delivery requires retry")
            .len(),
        1
    );
    assert!(directory.path().join("one-billing/receipt.json").exists());
}

#[tokio::test]
async fn a_broker_with_no_tenants_is_ready_and_refuses_every_call() {
    let directory = tempfile::tempdir().unwrap();
    let path = write_config(directory.path(), &tenants_config(directory.path(), &[]));
    let broker = Broker::load(&path).unwrap();
    assert_eq!(readiness(&broker).await, ready(&digest(&path), None, None));
    assert_eq!(
        status(&broker, request_as("one")).await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test(start_paused = true)]
async fn readiness_reports_what_the_watcher_loaded_and_judged() {
    let directory = tempfile::tempdir().unwrap();
    let path = write_config(
        directory.path(),
        &tenants_config(directory.path(), &["one"]),
    );
    let broker = Broker::load(&path).unwrap();
    broker.watch(path.clone());
    assert_eq!(readiness(&broker).await, ready(&digest(&path), None, None));
    write_config(
        directory.path(),
        &tenants_config(directory.path(), &["one", "two"]),
    );
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_eq!(readiness(&broker).await, ready(&digest(&path), None, None));
    // A file with no tenants is valid: it is loaded and the broker stays ready. The same
    // tick judges a candidate, and the body shows both.
    write_config(directory.path(), &tenants_config(directory.path(), &[]));
    let candidate = directory.path().join(CANDIDATE);
    write_private(
        &candidate,
        &serde_json::to_vec(&tenants_config(directory.path(), &["two"])).unwrap(),
    );
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(
        readiness(&broker).await,
        ready(&digest(&path), Some(&digest(&candidate)), Some(true))
    );
}

#[tokio::test]
async fn a_file_rewritten_while_it_is_read_loads_whole_or_not_at_all() {
    use std::io::Write;
    let directory = tempfile::tempdir().unwrap();
    let path = write_config(
        directory.path(),
        &tenants_config(directory.path(), &["one"]),
    );
    let old = std::fs::read(&path).unwrap();
    let new = serde_json::to_vec(&tenants_config(directory.path(), &["one", "two"])).unwrap();
    let broker = Broker::load(&path).unwrap();
    let mut watcher = broker.watcher(path.clone());
    let tables = [
        (hex::encode(Sha256::digest(&old)), vec!["one"]),
        (hex::encode(Sha256::digest(&new)), vec!["one", "two"]),
    ];
    let loaded = |broker: &Broker| {
        let table = broker.table();
        let ids: Vec<_> = table.tenants.iter().map(|t| t.id.as_str()).collect();
        tables
            .iter()
            .position(|(sha256, tenants)| *sha256 == table.inputs.sha256 && *tenants == ids)
            .expect("the loaded table is one whole file")
    };
    // A file cut off halfway is refused.
    write_private(&path, &new[..new.len() / 2]);
    watcher.tick();
    assert_eq!(loaded(&broker), 0);
    // A writer rewrites the file in place, in two parts, while the broker reads it.
    let writer = std::thread::spawn({
        let path = path.clone();
        let (old, new) = (old.clone(), new.clone());
        move || {
            for _ in 0..200 {
                for bytes in [&old, &new] {
                    let mut file = std::fs::OpenOptions::new()
                        .write(true)
                        .truncate(true)
                        .open(&path)
                        .unwrap();
                    let (head, tail) = bytes.split_at(bytes.len() / 2);
                    file.write_all(head).unwrap();
                    std::thread::yield_now();
                    file.write_all(tail).unwrap();
                }
            }
        }
    });
    while !writer.is_finished() {
        watcher.tick();
        loaded(&broker);
    }
    writer.join().unwrap();
    watcher.tick();
    assert_eq!(loaded(&broker), 1);
}

#[tokio::test]
async fn a_candidate_is_judged_without_side_effects_and_loads_once_promoted() {
    let directory = tempfile::tempdir().unwrap();
    let path = write_config(
        directory.path(),
        &tenants_config(directory.path(), &["one"]),
    );
    let loaded = digest(&path);
    let broker = Broker::load(&path).unwrap();
    let mut watcher = broker.watcher(path.clone());
    let candidate = directory.path().join(CANDIDATE);
    let mut config = tenants_config(directory.path(), &["one", "two"]);
    with_billing(directory.path(), &mut config);
    let bytes = serde_json::to_vec(&config).unwrap();
    write_private(&candidate, &bytes);
    let before = tree(directory.path());
    watcher.tick();
    assert_eq!(
        readiness(&broker).await,
        ready(&loaded, Some(&digest(&candidate)), Some(true))
    );
    // Judging created no outbox directory, and the new tenant is not served.
    assert_eq!(tree(directory.path()), before);
    assert_eq!(
        status(&broker, request_as("two")).await,
        StatusCode::UNAUTHORIZED
    );
    // Promotion writes the same bytes as the configuration file, which the next tick loads.
    write_private(&path, &bytes);
    watcher.tick();
    assert_eq!(
        readiness(&broker).await,
        ready(&digest(&candidate), Some(&digest(&candidate)), Some(true))
    );
    assert_eq!(
        status(&broker, request_as("two")).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    std::fs::remove_file(&candidate).unwrap();
    watcher.tick();
    assert_eq!(readiness(&broker).await, ready(&digest(&path), None, None));
}

#[tokio::test]
async fn a_refused_candidate_changes_nothing_and_is_logged_once() {
    let directory = tempfile::tempdir().unwrap();
    let path = write_config(
        directory.path(),
        &tenants_config(directory.path(), &["one"]),
    );
    let loaded = digest(&path);
    let broker = Broker::load(&path).unwrap();
    let mut watcher = broker.watcher(path.clone());
    let logs = Logs::capture();
    // The candidate adds tenant "two" but names tenant "one" twice.
    let candidate = directory.path().join(CANDIDATE);
    let mut config = tenants_config(directory.path(), &["one", "two"]);
    let one = config["tenants"][0].clone();
    config["tenants"].as_array_mut().unwrap().push(one);
    write_private(&candidate, &serde_json::to_vec(&config).unwrap());
    let refused = digest(&candidate);
    for _ in 0..3 {
        watcher.tick();
    }
    assert_eq!(
        readiness(&broker).await,
        ready(&loaded, Some(&refused), Some(false))
    );
    assert_eq!(
        status(&broker, request_as("two")).await,
        StatusCode::UNAUTHORIZED
    );
    let rejected = logs.lines("candidate_rejected");
    assert_eq!(rejected.len(), 1, "{rejected:#?}");
    assert!(rejected[0].contains(&refused) && rejected[0].contains("duplicate tenant"));
    // A candidate that replaces it is judged again.
    write_private(
        &candidate,
        &serde_json::to_vec(&tenants_config(directory.path(), &["one", "two"])).unwrap(),
    );
    watcher.tick();
    assert_eq!(
        readiness(&broker).await,
        ready(&loaded, Some(&digest(&candidate)), Some(true))
    );
    assert_eq!(logs.lines("candidate_rejected").len(), 1);
    logs.assert_no_secret();
}

#[tokio::test]
async fn a_candidate_is_read_with_the_private_bounded_rules() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let path = write_config(
        directory.path(),
        &tenants_config(directory.path(), &["one"]),
    );
    let loaded = digest(&path);
    let broker = Broker::load(&path).unwrap();
    let mut watcher = broker.watcher(path.clone());
    let candidate = directory.path().join(CANDIDATE);
    let bytes = serde_json::to_vec(&tenants_config(directory.path(), &["one", "two"])).unwrap();
    write_private(&candidate, &bytes);
    std::fs::set_permissions(&candidate, std::fs::Permissions::from_mode(0o644)).unwrap();
    watcher.tick();
    assert_eq!(readiness(&broker).await, ready(&loaded, None, Some(false)));
    write_private(&candidate, &vec![b' '; 1024 * 1024 + 1]);
    watcher.tick();
    assert_eq!(readiness(&broker).await, ready(&loaded, None, Some(false)));
    write_private(&candidate, &bytes);
    watcher.tick();
    assert_eq!(
        readiness(&broker).await,
        ready(&loaded, Some(&digest(&candidate)), Some(true))
    );
}

/// A refusal caused by an authority file, not by the configuration's bytes, is judged
/// again when that file changes: for the candidate and for the live file alike.
#[tokio::test]
async fn a_refusal_for_a_missing_authority_file_lifts_when_the_file_appears() {
    let directory = tempfile::tempdir().unwrap();
    let path = write_config(
        directory.path(),
        &tenants_config(directory.path(), &["one"]),
    );
    let loaded = digest(&path);
    let broker = Broker::load(&path).unwrap();
    let mut watcher = broker.watcher(path.clone());
    let logs = Logs::capture();
    let config = tenants_config(directory.path(), &["one", "two"]);
    let authority = directory.path().join("two.authority");
    let token = std::fs::read(&authority).unwrap();
    std::fs::remove_file(&authority).unwrap();
    let candidate = directory.path().join(CANDIDATE);
    write_private(&candidate, &serde_json::to_vec(&config).unwrap());
    let judged = digest(&candidate);
    watcher.tick();
    watcher.tick();
    assert_eq!(
        readiness(&broker).await,
        ready(&loaded, Some(&judged), Some(false))
    );
    write_private(&authority, &token);
    watcher.tick();
    assert_eq!(digest(&candidate), judged);
    assert_eq!(
        readiness(&broker).await,
        ready(&loaded, Some(&judged), Some(true))
    );
    assert_eq!(logs.lines("candidate_rejected").len(), 1);
    // The live file: refused while the authority file is missing, loaded once it appears.
    std::fs::remove_file(&candidate).unwrap();
    std::fs::remove_file(&authority).unwrap();
    write_config(directory.path(), &config);
    watcher.tick();
    watcher.tick();
    assert_eq!(broker.table().inputs.sha256, loaded);
    assert_eq!(
        status(&broker, request_as("two")).await,
        StatusCode::UNAUTHORIZED
    );
    write_private(&authority, &token);
    watcher.tick();
    assert_eq!(broker.table().inputs.sha256, digest(&path));
    assert_eq!(
        status(&broker, request_as("two")).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(logs.lines("configuration_rejected").len(), 1);
}
