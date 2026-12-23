use super::*;
use crate::tests::{
    Fixture, Logs, REFUSED, TERMINAL, TEST_CA, config_value, ingress, only_tenant, request_as,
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

/// The readiness answer of a broker that loaded the file with digest `loaded`, leaving
/// out `skipped` entries, after refusing the file `rejected` as a whole.
fn ready(loaded: &str, skipped: usize, rejected: Option<&str>) -> (StatusCode, serde_json::Value) {
    (
        StatusCode::OK,
        json!({"configuration_sha256": loaded, "tenants_skipped": skipped, "rejected_sha256": rejected}),
    )
}

const DELTA: &str = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\n";

/// Admits a call from the fixture's tenant "one", loads the configuration `config` builds
/// while the call's response streams, then lets the provider finish. The call streams to
/// its end and settles with the binding it was admitted with: the fixture's Studio, which
/// the file does not name.
async fn reload_during_a_call(
    config: impl FnOnce(&Path) -> serde_json::Value,
) -> (Fixture, tempfile::TempDir) {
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
    only_tenant(&mut f.broker).binding.connections[0].endpoint =
        format!("http://{address}/v1/responses");
    let response = f
        .broker
        .clone()
        .router()
        .oneshot(f.request())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let directory = tempfile::tempdir().unwrap();
    let path = write_config(directory.path(), &config(directory.path()));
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
    let (f, _directory) = reload_during_a_call(|dir| tenants_config(dir, &["one", "two"])).await;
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
    let (f, _directory) = reload_during_a_call(|dir| tenants_config(dir, &["two"])).await;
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

/// An entry left out by a reload affects only its own tenant: its calls are refused as an
/// unknown tenant, and another tenant's stream runs to its end.
#[tokio::test]
async fn a_skipped_tenant_is_unknown_and_spares_another_tenant_s_call() {
    let (f, _directory) = reload_during_a_call(|dir| {
        let mut config = tenants_config(dir, &["one", "two"]);
        config["tenants"][1]["connections"][0]["revision"] = json!(0);
        config
    })
    .await;
    assert_eq!(f.broker.table().skipped.len(), 1);
    assert_eq!(
        status(&f.broker, request_as("one")).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        status(&f.broker, request_as("two")).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(claims(&f).await, 1);
}

/// The file's shape and header are judged as a whole: a fault there refuses start, and
/// at reload keeps the last good table and names the refused file in `rejected_sha256`.
#[tokio::test]
async fn a_header_fault_refuses_start_and_a_reload_keeps_the_last_good_table() {
    let directory = tempfile::tempdir().unwrap();
    let mut header_fault = tenants_config(directory.path(), &["one", "two"]);
    header_fault["google_email"] = json!("not-a-service-account");
    let path = write_config(directory.path(), &header_fault);
    assert!(Broker::load(&path).is_err());
    write_config(
        directory.path(),
        &tenants_config(directory.path(), &["one"]),
    );
    let loaded = digest(&path);
    let broker = Broker::load(&path).unwrap();
    let mut watcher = broker.watcher(path.clone());
    let logs = Logs::capture();
    write_config(directory.path(), &header_fault);
    let refused = digest(&path);
    for _ in 0..3 {
        watcher.tick();
    }
    assert_eq!(readiness(&broker).await, ready(&loaded, 0, Some(&refused)));
    assert_eq!(
        status(&broker, request_as("one")).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        status(&broker, request_as("two")).await,
        StatusCode::UNAUTHORIZED
    );
    // Another refused file is logged once more.
    write_private(&path, b"{\"tenants\":");
    let truncated = digest(&path);
    for _ in 0..3 {
        watcher.tick();
    }
    let rejected = logs.lines("configuration_rejected");
    assert_eq!(rejected.len(), 2, "{rejected:#?}");
    assert!(rejected[0].contains(&refused) && rejected[0].contains("invalid platform identity"));
    assert!(rejected[1].contains(&truncated) && rejected[1].contains("line 1 column 11"));
    // A valid file is loaded and logged with its digest and its tenant count; the last
    // refused file stays named.
    write_config(
        directory.path(),
        &tenants_config(directory.path(), &["one", "two"]),
    );
    watcher.tick();
    assert_eq!(
        readiness(&broker).await,
        ready(&digest(&path), 0, Some(&truncated))
    );
    let installed = logs.lines("configuration_loaded");
    assert_eq!(installed.len(), 1, "{installed:#?}");
    assert!(installed[0].contains(&digest(&path)) && installed[0].contains("tenants=2"));
    logs.assert_no_secret();
}

/// An operator lowers every tenant's share in the file, without a new release: the next
/// reload applies it, and counts the calls that already run. A file that asks for more than
/// the broker was measured to carry, or for nothing, is refused as a whole.
#[tokio::test]
async fn a_lowered_share_applies_with_the_next_reload() {
    use crate::proxy::throttle;
    let directory = tempfile::tempdir().unwrap();
    let mut config = tenants_config(directory.path(), &["one"]);
    let path = write_config(directory.path(), &config);
    let broker = Broker::load(&path).unwrap();
    let mut watcher = broker.watcher(path.clone());
    let running = broker.table().tenants[0].clone();
    let mut calls: Vec<_> = (0..3).map(|_| throttle(&running).unwrap()).collect();

    config["calls_at_once"] = 2.into();
    config["calls_per_minute"] = 5.into();
    write_config(directory.path(), &config);
    watcher.tick();
    let lowered = broker.table().tenants[0].clone();
    assert!(throttle(&lowered).is_err(), "3 calls run, 2 may");
    calls.pop();
    assert!(throttle(&lowered).is_err(), "2 calls run");
    calls.clear();
    // Three calls started in this minute; two more may.
    drop(throttle(&lowered).unwrap());
    drop(throttle(&lowered).unwrap());
    assert!(throttle(&lowered).is_err(), "5 calls started this minute");

    let loaded = broker.table().inputs.sha256.clone();
    for (field, value) in [
        ("calls_at_once", 0),
        ("calls_at_once", crate::config::CALLS_AT_ONCE + 1),
        ("calls_per_minute", 0),
        ("calls_per_minute", crate::config::CALLS_PER_MINUTE + 1),
    ] {
        let mut wrong = config.clone();
        wrong[field] = value.into();
        write_config(directory.path(), &wrong);
        watcher.tick();
        assert_eq!(broker.table().inputs.sha256, loaded, "{field} {value}");
        assert_eq!(broker.state().rejected_sha256, Some(digest(&path)));
    }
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
    for _ in 0..crate::config::CALLS_PER_MINUTE {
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
    assert!(Arc::ptr_eq(&before.sources[0], &kept.sources[0]));
    assert_eq!(
        status(&broker, request_as("one")).await,
        StatusCode::TOO_MANY_REQUESTS
    );
    // A new model allowlist changes the binding.
    config["tenants"][0]["connections"][0]["models"] = json!(["gpt-test", "gpt-other"]);
    write_config(directory.path(), &config);
    watcher.tick();
    let changed = broker.table().tenants[0].clone();
    assert!(!Arc::ptr_eq(&before.sources[0], &changed.sources[0]));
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

/// One configuration in a sequence: each tenant's id and billing outbox directory.
type Step<'a> = &'a [(&'a str, &'a str)];

/// The billing configuration of each tenant in `tenants` (id, outbox directory).
fn billed(directory: &Path, tenants: &[(&str, &str)]) -> serde_json::Value {
    let ids: Vec<&str> = tenants.iter().map(|(id, _)| *id).collect();
    let mut config = tenants_config(directory, &ids);
    for (tenant, (_, outbox)) in config["tenants"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .zip(tenants)
    {
        bill(directory, tenant, outbox);
    }
    config
}

/// A call in progress holds the tenant it was admitted with, and so its outboxes. A
/// tenant that names its directory again, by its path or through a symlink to it, gets
/// the same outbox, so the call and the new table share one lock and send a receipt once.
#[tokio::test]
async fn a_tenant_naming_its_directory_again_gets_the_same_outbox_and_one_delivery() {
    let cases: [(&str, &[Step]); 3] = [
        (
            "removed and added again",
            &[&[("one", "one-billing")], &[], &[("one", "one-billing")]],
        ),
        (
            "moved away and back",
            &[&[("one", "a")], &[("one", "b")], &[("one", "a")]],
        ),
        (
            "moved to a symlink of its directory",
            &[&[("one", "a")], &[("one", "link-to-a")]],
        ),
    ];
    for (case, steps) in cases {
        let directory = tempfile::tempdir().unwrap();
        std::fs::create_dir(directory.path().join("a")).unwrap();
        std::os::unix::fs::symlink("a", directory.path().join("link-to-a")).unwrap();
        let path = write_config(directory.path(), &billed(directory.path(), steps[0]));
        let broker = Broker::load(&path).unwrap();
        let mut watcher = broker.watcher(path.clone());
        let held = broker.table().tenants[0].clone();
        for step in &steps[1..] {
            write_config(directory.path(), &billed(directory.path(), step));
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
            json!({"resourceId":"one"}).to_string(),
        )
        .unwrap();
        let delivered = AtomicUsize::new(0);
        let deliver = |_| async {
            delivered.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(20)).await;
            Ok(())
        };
        let until = Instant::now() + ROUND;
        let _ = tokio::join!(
            held_billing.flush(|_| true, &deliver, until),
            now_billing.flush(|_| true, &deliver, until)
        );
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

/// A directory reached through a symlink is the directory it resolves to: it has one
/// owner whatever path names it, and a tenant naming it through another path is left out
/// and counted, for a billing directory and for another tenant's completion directory.
#[tokio::test]
async fn a_directory_reached_through_a_symlink_belongs_to_its_first_owner() {
    for (case, alias, target) in [
        ("billing directory", "link-to-r", "r"),
        (
            "another tenant's completion directory",
            "link-to-completions",
            "r/completions",
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(directory.path().join(target)).unwrap();
        std::os::unix::fs::symlink(directory.path().join(target), directory.path().join(alias))
            .unwrap();
        let path = write_config(
            directory.path(),
            &billed(directory.path(), &[("one", "r"), ("three", alias)]),
        );
        let broker = Broker::load(&path).unwrap();
        assert_eq!(served(&broker), ["one"], "{case}");
        let table = broker.table();
        assert_eq!(table.skipped.len(), 1, "{case}");
        assert_eq!(table.skipped[0].entry, "three", "{case}");
        assert!(
            table.skipped[0].rule.contains("belongs to another tenant"),
            "{case}: {}",
            table.skipped[0].rule
        );
        // Nothing that three could have written is sent by one: three never ran.
        assert_eq!(
            readiness(&broker).await,
            ready(&digest(&path), 1, None),
            "{case}"
        );
    }
}

/// A directory belongs to the first tenant that opens it in this process. Another tenant
/// that names it later, while the first still runs or after it was removed, is left out,
/// so it never sends receipts the first one wrote.
#[tokio::test]
async fn a_directory_owned_by_another_tenant_is_refused_and_counted() {
    let directory = tempfile::tempdir().unwrap();
    let path = write_config(
        directory.path(),
        &billed(directory.path(), &[("one", "shared")]),
    );
    let broker = Broker::load(&path).unwrap();
    let mut watcher = broker.watcher(path.clone());
    let logs = Logs::capture();
    write_config(
        directory.path(),
        &billed(directory.path(), &[("three", "shared")]),
    );
    watcher.tick();
    assert_eq!(broker.table().inputs.sha256, digest(&path));
    assert!(served(&broker).is_empty());
    assert_eq!(readiness(&broker).await, ready(&digest(&path), 1, None));
    let skipped = logs.lines("tenant_skipped");
    assert_eq!(skipped.len(), 1, "{skipped:#?}");
    assert!(
        skipped[0].contains("tenant=three")
            && skipped[0].contains("outbox directory belongs to another tenant"),
        "{skipped:#?}"
    );
}

/// Tenant `id`, whose Studio is at `base`, with `receipts` pending completion receipts in
/// its outbox at `directory/<id>`.
fn pending_tenant(directory: &Path, id: &str, base: String, receipts: usize) -> Arc<Tenant> {
    let mut tenant = Tenant::fixture(id, base);
    let outbox =
        crate::outbox::Outbox::open(directory.join(id), crate::outbox::Settled::Remove).unwrap();
    for n in 0..receipts {
        std::fs::write(
            directory.join(id).join(format!("{n}.json")),
            json!({"receipt":{"tenant_id":id},"errorCode":null}).to_string(),
        )
        .unwrap();
    }
    tenant.completions = Some(Arc::new(outbox));
    Arc::new(tenant)
}

/// One tenant whose authority stalls cannot hold a delivery round: its share stops at its
/// first failed delivery, and another tenant's pending receipt goes out in the same
/// round.
#[tokio::test]
async fn a_stalled_tenant_does_not_hold_another_tenant_s_receipts() {
    let directory = tempfile::tempdir().unwrap();
    // A Studio that accepts connections and never answers.
    let stalled = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = stalled.local_addr().unwrap();
    let accepted = Arc::new(AtomicUsize::new(0));
    let counter = accepted.clone();
    let listener = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = stalled.accept().await {
            counter.fetch_add(1, Ordering::SeqCst);
            held.push(socket);
        }
    });
    let studio = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::path("/internal/models/complete"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(1)
        .mount(&studio)
        .await;
    let table = Table {
        inputs: Inputs::default(),
        tenants: vec![
            pending_tenant(directory.path(), "one", format!("http://{address}"), 3),
            pending_tenant(directory.path(), "two", studio.uri(), 1),
        ],
        skipped: Vec::new(),
    };
    deliver_pending(&table).await;
    assert_eq!(accepted.load(Ordering::SeqCst), 1);
    assert_eq!(
        std::fs::read_dir(directory.path().join("one"))
            .unwrap()
            .count(),
        3
    );
    assert_eq!(
        std::fs::read_dir(directory.path().join("two"))
            .unwrap()
            .count(),
        0
    );
    studio.verify().await;
    listener.abort();
}

/// One tenant whose authority refuses every receipt, each after a second, has a share
/// that lasts the whole round. The shares run at once, so another tenant's pending
/// receipt still goes out in that round.
#[tokio::test]
async fn one_tenant_s_refused_receipts_do_not_take_another_tenant_s_round() {
    let directory = tempfile::tempdir().unwrap();
    let refusing = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::path("/internal/models/complete"))
        .respond_with(wiremock::ResponseTemplate::new(422).set_delay(Duration::from_secs(1)))
        .mount(&refusing)
        .await;
    let studio = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::path("/internal/models/complete"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(1)
        .mount(&studio)
        .await;
    // Fifteen refusals of a second each outlast `ROUND`.
    let table = Table {
        inputs: Inputs::default(),
        tenants: vec![
            pending_tenant(directory.path(), "one", refusing.uri(), 15),
            pending_tenant(directory.path(), "two", studio.uri(), 1),
        ],
        skipped: Vec::new(),
    };
    deliver_pending(&table).await;
    assert_eq!(
        std::fs::read_dir(directory.path().join("two"))
            .unwrap()
            .count(),
        0
    );
    studio.verify().await;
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
            json!({"resourceId":id}).to_string(),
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
    assert_eq!(readiness(&broker).await, ready(&digest(&path), 0, None));
    assert_eq!(
        status(&broker, request_as("one")).await,
        StatusCode::UNAUTHORIZED
    );
}

/// The readiness answer of `broker` once it is `expected`, or the last one after two
/// seconds of waiting for its watcher.
async fn readiness_becomes(
    broker: &Broker,
    expected: (StatusCode, serde_json::Value),
) -> (StatusCode, serde_json::Value) {
    for _ in 0..80 {
        let answer = readiness(broker).await;
        if answer == expected {
            return answer;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    readiness(broker).await
}

#[tokio::test]
async fn readiness_reports_what_the_watcher_loaded_skipped_and_refused() {
    let directory = tempfile::tempdir().unwrap();
    let path = write_config(
        directory.path(),
        &tenants_config(directory.path(), &["one"]),
    );
    let broker = Broker::load(&path).unwrap();
    broker
        .watch_every(path.clone(), Duration::from_millis(20))
        .unwrap();
    assert_eq!(readiness(&broker).await, ready(&digest(&path), 0, None));
    let mut config = tenants_config(directory.path(), &["one", "two"]);
    config["tenants"][1]["connections"][0]["models"] = json!([]);
    write_config(directory.path(), &config);
    let partial = digest(&path);
    let expected = ready(&partial, 1, None);
    assert_eq!(readiness_becomes(&broker, expected.clone()).await, expected);
    // A file with no tenants is valid: it is loaded and the broker stays ready.
    write_config(directory.path(), &tenants_config(directory.path(), &[]));
    let empty = digest(&path);
    let expected = ready(&empty, 0, None);
    assert_eq!(readiness_becomes(&broker, expected.clone()).await, expected);
    write_private(&path, b"[]");
    let expected = ready(&empty, 0, Some(&digest(&path)));
    assert_eq!(readiness_becomes(&broker, expected.clone()).await, expected);
    // Bytes that are not UTF-8 are a malformed file, refused with its digest.
    write_private(&path, b"{\"tenants\": \"\xff\xfe\"}");
    let expected = ready(&empty, 0, Some(&digest(&path)));
    assert_eq!(readiness_becomes(&broker, expected.clone()).await, expected);
    // A file the broker may not read (others can read it) has no digest: the answer
    // stays as it was.
    let open = path.with_extension("open");
    std::fs::write(
        &open,
        tenants_config(directory.path(), &["one"]).to_string(),
    )
    .unwrap();
    std::fs::set_permissions(&open, std::os::unix::fs::PermissionsExt::from_mode(0o644)).unwrap();
    std::fs::rename(&open, &path).unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(readiness(&broker).await, expected);
}

/// A configuration replaced by rename while the broker reads it loads as the old file or
/// the new one, never anything else: a read opens one file or the other. A file rewritten
/// in place is not supported (the contract says so): a read can join two versions.
#[tokio::test]
async fn a_file_replaced_while_it_is_read_loads_whole_or_not_at_all() {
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
        let ids: Vec<_> = table
            .tenants
            .iter()
            .map(|t| t.binding.id.as_str())
            .collect();
        tables
            .iter()
            .position(|(sha256, tenants)| *sha256 == table.inputs.sha256 && *tenants == ids)
            .expect("the loaded table is one whole file")
    };
    // A file cut off halfway is refused.
    write_private(&path, &new[..new.len() / 2]);
    watcher.tick();
    assert_eq!(loaded(&broker), 0);
    // A writer replaces the file by rename, again and again, while the broker reads it.
    let writer = std::thread::spawn({
        let path = path.clone();
        let (old, new) = (old.clone(), new.clone());
        move || {
            for _ in 0..200 {
                for bytes in [&old, &new] {
                    write_private(&path, bytes);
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

/// Gives tenant entry `tenant` a connection with the customer's own Google identity
/// `subject`.
fn customer(tenant: &mut serde_json::Value, subject: &str) {
    let id = tenant["tenant_id"].as_str().unwrap().to_owned();
    tenant["connections"][0]["federation"] = json!({"tenant":id,"owner":{"kind":"tenant","tenant":id},"google_subject":subject,"google_email":format!("{id}@project.iam.gserviceaccount.com"),"provider":{"kind":"openai","identity_provider_id":"idp_test","service_account_id":"sa_test"}});
}

/// The ids of the tenants `broker` serves.
fn served(broker: &Broker) -> Vec<String> {
    broker
        .table()
        .tenants
        .iter()
        .map(|tenant| tenant.binding.id.clone())
        .collect()
}

/// Each rule of an entry on its own leaves out only that entry, at start: the others load
/// and serve.
#[tokio::test]
async fn an_entry_failing_its_own_rules_is_skipped_alone() {
    use std::os::unix::fs::PermissionsExt;
    type Patch = fn(&Path, &mut serde_json::Value);
    let cases: [(&str, Patch); 16] = [
        ("unknown field", |_, two| two["extra"] = json!(1)),
        ("ingress digest form", |_, two| {
            two["ingress_token_sha256"] = json!("not-a-digest")
        }),
        ("connection count", |_, two| {
            two["connections"] = json!(vec![two["connections"][0].clone(); 17])
        }),
        ("connection revision", |_, two| {
            two["connections"][0]["revision"] = json!(0)
        }),
        ("model allowlist", |_, two| {
            two["connections"][0]["models"] = json!([])
        }),
        ("two credential sources", |_, two| {
            two["connections"][0]["google"] = json!({"project_id":"project","location":"global"})
        }),
        ("federation tenant", |_, two| {
            two["connections"][0]["federation"]["tenant"] = json!("other")
        }),
        ("platform identity of a platform connection", |_, two| {
            two["connections"][0]["federation"]["google_subject"] = json!("111111111111111111")
        }),
        (
            "Google project",
            |_, two| two["connections"][0] = json!({"id":uuid::Uuid::new_v4(),"revision":1,"verified":true,"models":["gemini-4-argon"],"google":{"project_id":"other","location":"global"}}),
        ),
        ("missing authority file", |dir, two| {
            two["studio_authority_file"] = json!(dir.join("missing.authority"))
        }),
        ("authority file others can read", |dir, two| {
            let file = dir.join("open.authority");
            std::fs::write(&file, format!("open-studio-authority-{}", "x".repeat(32))).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
            two["studio_authority_file"] = json!(file);
        }),
        ("Studio URL", |_, two| {
            two["studio_url"] = json!("http://127.0.0.1:1/")
        }),
        ("empty trust bundle", |_, two| {
            two["studio_ca_pem"] = json!("")
        }),
        ("relative billing outbox", |dir, two| {
            bill(dir, two, "billing");
            two["billing"]["outbox_dir"] = json!("relative");
        }),
        ("billing outbox not in normal form", |dir, two| {
            bill(dir, two, "x/../billing")
        }),
        ("ingress digest in upper case", |_, two| {
            two["ingress_token_sha256"] =
                json!(two["ingress_token_sha256"].as_str().unwrap().to_uppercase())
        }),
    ];
    for (case, patch) in cases {
        let directory = tempfile::tempdir().unwrap();
        let mut config = tenants_config(directory.path(), &["one", "two"]);
        patch(directory.path(), &mut config["tenants"][1]);
        let path = write_config(directory.path(), &config);
        let broker = Broker::load(&path).unwrap();
        assert_eq!(served(&broker), ["one"], "{case}");
        assert_eq!(
            readiness(&broker).await,
            ready(&digest(&path), 1, None),
            "{case}"
        );
        assert_eq!(
            status(&broker, request_as("two")).await,
            StatusCode::UNAUTHORIZED,
            "{case}"
        );
        assert_eq!(
            status(&broker, request_as("one")).await,
            StatusCode::SERVICE_UNAVAILABLE,
            "{case}"
        );
    }
}

/// A rule between entries leaves out every entry in the conflict, whatever their order,
/// and the others load. The keys are read from every entry, so an entry that is also
/// malformed still takes its partner out.
#[tokio::test]
async fn entries_in_a_conflict_are_all_skipped() {
    type Patch = fn(&Path, &mut serde_json::Value);
    let cases: [(&str, Patch); 12] = [
        ("duplicate tenant id", |_, config| {
            config["tenants"][2]["tenant_id"] = json!("two")
        }),
        ("shared ingress credential", |_, config| {
            config["tenants"][2]["ingress_token_sha256"] =
                config["tenants"][1]["ingress_token_sha256"].clone()
        }),
        ("shared ingress credential in upper case", |_, config| {
            config["tenants"][2]["ingress_token_sha256"] = json!(
                config["tenants"][1]["ingress_token_sha256"]
                    .as_str()
                    .unwrap()
                    .to_uppercase()
            )
        }),
        (
            "shared ingress credential with a trailing space",
            |_, config| {
                config["tenants"][2]["ingress_token_sha256"] = json!(format!(
                    "{} ",
                    config["tenants"][1]["ingress_token_sha256"]
                        .as_str()
                        .unwrap()
                ))
            },
        ),
        (
            "authority equal to another entry's ingress credential",
            |dir, _| write_private(&dir.join("two.authority"), ingress("three").as_bytes()),
        ),
        ("shared authority", |_, config| {
            config["tenants"][2]["studio_authority_file"] =
                config["tenants"][1]["studio_authority_file"].clone()
        }),
        ("customer identity of two tenants", |_, config| {
            customer(&mut config["tenants"][1], "222222222222222222");
            customer(&mut config["tenants"][2], "222222222222222222");
        }),
        ("one billing outbox for two tenants", |dir, config| {
            bill(dir, &mut config["tenants"][1], "receipts");
            bill(dir, &mut config["tenants"][2], "receipts");
        }),
        ("one directory for two kinds of receipt", |dir, config| {
            bill(dir, &mut config["tenants"][1], "receipts");
            bill(dir, &mut config["tenants"][2], "receipts/completions");
        }),
        ("one billing outbox spelled two ways", |dir, config| {
            bill(dir, &mut config["tenants"][1], "receipts");
            bill(dir, &mut config["tenants"][2], "x/../receipts");
        }),
        (
            "one directory for two kinds of receipt, spelled two ways",
            |dir, config| {
                bill(dir, &mut config["tenants"][1], "receipts");
                bill(dir, &mut config["tenants"][2], "receipts/z/../completions");
            },
        ),
        ("shared ingress, the partner also malformed", |_, config| {
            config["tenants"][2]["ingress_token_sha256"] =
                config["tenants"][1]["ingress_token_sha256"].clone();
            config["tenants"][2]["extra"] = json!(1);
        }),
    ];
    for (case, patch) in cases {
        for order in [["one", "two", "three"], ["three", "two", "one"]] {
            let directory = tempfile::tempdir().unwrap();
            let mut config = tenants_config(directory.path(), &["one", "two", "three"]);
            patch(directory.path(), &mut config);
            let tenants = config["tenants"].as_array_mut().unwrap();
            if order[0] == "three" {
                tenants.reverse();
            }
            let path = write_config(directory.path(), &config);
            let broker = Broker::load(&path).unwrap();
            assert_eq!(served(&broker), ["one"], "{case}, {order:?}");
            assert_eq!(broker.table().skipped.len(), 2, "{case}, {order:?}");
            assert_eq!(
                status(&broker, request_as("two")).await,
                StatusCode::UNAUTHORIZED,
                "{case}, {order:?}"
            );
        }
    }
}

/// The table depends only on the files and the rules, so a restart from the same files
/// serves the same tenants and leaves out the same entries.
#[test]
fn a_restart_loads_the_same_table_from_the_same_files() {
    let directory = tempfile::tempdir().unwrap();
    let mut config = tenants_config(directory.path(), &["one", "two", "three"]);
    config["tenants"][1]["connections"][0]["revision"] = json!(0);
    config["tenants"][2]["studio_authority_file"] =
        config["tenants"][0]["studio_authority_file"].clone();
    let path = write_config(directory.path(), &config);
    let table = |broker: Broker| {
        let table = broker.table();
        let skipped: Vec<_> = table
            .skipped
            .iter()
            .map(|skipped| (skipped.entry.clone(), skipped.rule.clone()))
            .collect();
        (served(&broker), skipped)
    };
    let first = table(Broker::load(&path).unwrap());
    assert_eq!(first.1.len(), 3);
    assert_eq!(first, table(Broker::load(&path).unwrap()));
}

/// An entry left out because its authority file was not there yet is loaded once the file
/// appears, with the configuration unchanged. Each load logs the entries it leaves out.
#[tokio::test]
async fn an_entry_skipped_for_a_missing_authority_file_loads_when_the_file_appears() {
    let directory = tempfile::tempdir().unwrap();
    let config = tenants_config(directory.path(), &["one", "two"]);
    let authority = directory.path().join("two.authority");
    let token = std::fs::read(&authority).unwrap();
    std::fs::remove_file(&authority).unwrap();
    let path = write_config(directory.path(), &config);
    let loaded = digest(&path);
    let logs = Logs::capture();
    let broker = Broker::load(&path).unwrap();
    let mut watcher = broker.watcher(path.clone());
    assert_eq!(readiness(&broker).await, ready(&loaded, 1, None));
    assert_eq!(
        status(&broker, request_as("two")).await,
        StatusCode::UNAUTHORIZED
    );
    watcher.tick();
    let skipped = logs.lines("tenant_skipped");
    assert_eq!(skipped.len(), 1, "{skipped:#?}");
    assert!(skipped[0].contains("tenant=two") && skipped[0].contains("authority file"));
    write_private(&authority, &token);
    watcher.tick();
    assert_eq!(digest(&path), loaded);
    assert_eq!(readiness(&broker).await, ready(&loaded, 0, None));
    assert_eq!(
        status(&broker, request_as("two")).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    logs.assert_no_secret();
}

/// An entry as oss-sre's `model-broker-tenant-sync` renders it (`scripts/model_broker_config.py`
/// `tenant_entry` and `google_connection`): a Google connection with no `federation` key at
/// all. It loads, and loads exactly as the same entry with `"federation": null`.
#[tokio::test]
async fn an_entry_without_a_federation_key_loads_as_one_with_federation_null() {
    let directory = tempfile::tempdir().unwrap();
    let mut config = tenants_config(directory.path(), &["one", "two"]);
    config["tenants"][1]["connections"] = json!([{"id":uuid::Uuid::new_v4(),"revision":1,"verified":true,"google":{"project_id":"project","location":"global"},"models":["gemini-4-argon"]}]);
    let path = write_config(directory.path(), &config);
    let omitted = Broker::load(&path).unwrap();
    assert_eq!(served(&omitted), ["one", "two"]);
    config["tenants"][1]["connections"][0]["federation"] = serde_json::Value::Null;
    write_config(directory.path(), &config);
    let null = Broker::load(&path).unwrap();
    assert_eq!(served(&null), ["one", "two"]);
    let two = |broker: &Broker| broker.table().tenants[1].clone();
    assert!(two(&omitted).binding == two(&null).binding);
}

/// What `model-broker-tenant-sync` reads from `/readyz`: a 200, `configuration_sha256` as
/// lower-case hex, `tenants_skipped` as an integer, and `rejected_sha256` as lower-case
/// hex or null.
#[tokio::test]
async fn the_readiness_body_has_the_types_the_tenant_sync_reads() {
    let directory = tempfile::tempdir().unwrap();
    let mut config = tenants_config(directory.path(), &["one", "two"]);
    config["tenants"][1]["connections"][0]["revision"] = json!(0);
    let path = write_config(directory.path(), &config);
    let broker = Broker::load(&path).unwrap();
    let mut watcher = broker.watcher(path.clone());
    write_private(&path, b"[]");
    watcher.tick();
    let (status, body) = readiness(&broker).await;
    assert_eq!(status, StatusCode::OK);
    let hex = |value: &serde_json::Value| {
        value.as_str().is_some_and(|digest| {
            digest.len() == 64
                && digest
                    .bytes()
                    .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        })
    };
    assert!(hex(&body["configuration_sha256"]), "{body}");
    assert!(hex(&body["rejected_sha256"]), "{body}");
    assert_eq!(body["tenants_skipped"].as_u64(), Some(1), "{body}");
    assert_eq!(body.as_object().unwrap().len(), 3, "{body}");
}

/// An authority file replaced by rename, with the configuration unchanged, is read: its
/// tenant gets a new binding and new clients, and the other tenant is kept whole.
#[tokio::test]
async fn an_authority_file_replaced_by_rename_rebinds_only_its_tenant() {
    let directory = tempfile::tempdir().unwrap();
    let path = write_config(
        directory.path(),
        &tenants_config(directory.path(), &["one", "two"]),
    );
    let loaded = digest(&path);
    let broker = Broker::load(&path).unwrap();
    let mut watcher = broker.watcher(path.clone());
    let (one, two) = (
        broker.table().tenants[0].clone(),
        broker.table().tenants[1].clone(),
    );
    let token = format!("two-rotated-authority-{}", "z".repeat(32));
    write_private(&directory.path().join("two.authority"), token.as_bytes());
    watcher.tick();
    assert_eq!(readiness(&broker).await, ready(&loaded, 0, None));
    let table = broker.table();
    assert!(Arc::ptr_eq(&table.tenants[0], &one));
    assert!(!Arc::ptr_eq(&table.tenants[1], &two));
    assert_eq!(table.tenants[1].authority.token.as_str(), token);
    assert!(Arc::ptr_eq(&table.tenants[1].limits, &two.limits));
}

/// A tenant whose binding is valid but which cannot start (here its outbox directory
/// cannot be created) is left out and counted; the others load. It is not tried again
/// while the inputs stay the same, even once the cause is gone, and is loaded when an
/// input changes.
#[tokio::test]
async fn a_tenant_that_cannot_start_is_skipped_until_an_input_changes() {
    let directory = tempfile::tempdir().unwrap();
    let blocker = directory.path().join("blocker");
    std::fs::write(&blocker, b"not a directory").unwrap();
    let config = billed(
        directory.path(),
        &[("one", "one-billing"), ("two", "blocker")],
    );
    let path = write_config(directory.path(), &config);
    let broker = Broker::load(&path).unwrap();
    let mut watcher = broker.watcher(path.clone());
    assert_eq!(served(&broker), ["one"]);
    assert_eq!(broker.table().skipped[0].entry, "two");
    assert_eq!(readiness(&broker).await, ready(&digest(&path), 1, None));
    std::fs::remove_file(&blocker).unwrap();
    watcher.tick();
    assert_eq!(served(&broker), ["one"]);
    // The same entries, one byte more: an input changed.
    let mut bytes = serde_json::to_vec(&config).unwrap();
    bytes.push(b'\n');
    write_private(&path, &bytes);
    watcher.tick();
    assert_eq!(served(&broker), ["one", "two"]);
    assert_eq!(readiness(&broker).await, ready(&digest(&path), 0, None));
}

/// Runs `work` on a thread of its own and returns what it returns, failing the test when
/// it takes more than five seconds, so a read that blocks fails rather than hangs.
fn within_seconds<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    let (done, result) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(work());
    });
    result
        .recv_timeout(Duration::from_secs(5))
        .expect("the load blocked")
}

/// An authority path that would block when opened (a FIFO) is an authority file that
/// cannot be read: its entry is left out at start and at reload, the other entries load,
/// and a later file loads as usual.
#[tokio::test]
async fn an_authority_path_that_blocks_is_unreadable_and_holds_no_load() {
    let directory = tempfile::tempdir().unwrap();
    let fifo = directory.path().join("two.fifo");
    let made = std::process::Command::new("mkfifo")
        .args(["-m", "600"])
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(made.success(), "a FIFO is made");
    let mut blocked = tenants_config(directory.path(), &["one", "two"]);
    blocked["tenants"][1]["studio_authority_file"] = json!(fifo);
    let path = write_config(directory.path(), &blocked);
    let broker = within_seconds({
        let path = path.clone();
        move || Broker::load(&path).unwrap()
    });
    assert_eq!(served(&broker), ["one"]);
    assert_eq!(readiness(&broker).await, ready(&digest(&path), 1, None));

    let watcher = broker.watcher(path.clone());
    blocked["tenants"][0]["connections"][0]["revision"] = json!(2);
    write_config(directory.path(), &blocked);
    let mut watcher = within_seconds(move || {
        let mut watcher = watcher;
        watcher.tick();
        watcher
    });
    assert_eq!(readiness(&broker).await, ready(&digest(&path), 1, None));
    write_config(
        directory.path(),
        &tenants_config(directory.path(), &["one", "two"]),
    );
    within_seconds(move || watcher.tick());
    assert_eq!(served(&broker), ["one", "two"]);
    assert_eq!(readiness(&broker).await, ready(&digest(&path), 0, None));
}

/// A skipped entry's id is shown escaped and bounded, so an id with a line break cannot
/// forge a log line, and a normal id reads as written.
#[tokio::test]
async fn a_skipped_id_is_shown_escaped_on_one_line() {
    let directory = tempfile::tempdir().unwrap();
    let mut config = tenants_config(directory.path(), &["one", "two", "three"]);
    let forged = "two\n2026-11-13T00:00:00Z  WARN configuration_loaded forged";
    config["tenants"][1]["tenant_id"] = json!(forged);
    config["tenants"][2]["tenant_id"] = json!("x".repeat(100));
    let path = write_config(directory.path(), &config);
    let logs = Logs::capture();
    let broker = Broker::load(&path).unwrap();
    let table = broker.table();
    let labels: Vec<_> = table.skipped.iter().map(|s| s.entry.as_str()).collect();
    assert_eq!(
        labels,
        [
            r"two\n2026-11-13T00:00:00Z  WARN configuration_loaded forged".to_owned(),
            format!("{}…", "x".repeat(64)),
        ]
    );
    let skipped = logs.lines("tenant_skipped");
    assert_eq!(skipped.len(), 2, "{skipped:#?}");
    assert_eq!(
        logs.lines("system_model_broker::reload:").len(),
        3,
        "one reload line and one per skipped entry: {:?}",
        logs.lines("")
    );
    assert!(skipped[0].contains(r"tenant=two\n2026"), "{skipped:#?}");
}

/// A good call writes neither refusal line.
#[tokio::test]
async fn a_good_call_writes_no_refusal_line() {
    let f = Fixture::new().await;
    f.claim(f.lease()).await;
    f.completion().await;
    f.upstream(TERMINAL).await;
    let logs = Logs::capture();
    let response = f
        .broker
        .clone()
        .router()
        .oneshot(f.request())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(response.into_body(), 8192).await.unwrap(),
        TERMINAL
    );
    f.receipt().await;
    assert!(logs.lines("lease_connection_not_listed").is_empty());
    assert!(logs.lines("studio_unreachable").is_empty());
}

/// A lease naming a connection the instance's entry does not list is refused 403 as
/// before, and one line names the instance, the lease's connection id and how many
/// connections the entry lists.
#[tokio::test]
async fn a_lease_naming_a_connection_the_entry_does_not_list_is_logged_once() {
    let f = Fixture::new().await;
    let unknown = uuid::Uuid::new_v4();
    let mut lease = f.lease();
    lease["connection_id"] = json!(unknown);
    f.claim(lease).await;
    f.completion().await;
    let logs = Logs::capture();
    assert_eq!(status(&f.broker, f.request()).await, StatusCode::FORBIDDEN);
    f.receipt().await;
    let lines = logs.lines("lease_connection_not_listed");
    assert_eq!(lines.len(), 1, "{lines:#?}");
    assert!(
        lines[0].contains("tenant=one")
            && lines[0].contains(&format!("connection_id={unknown}"))
            && lines[0].contains("connections_listed=1"),
        "{lines:#?}"
    );
    logs.assert_no_secret();
}

/// A claim that cannot reach the instance's server is refused 503 as before, and one line
/// names the instance, the server from its entry and the kind of failure: a refused
/// connection, a 502-504 from the server's proxy, and a real TLS server whose
/// certificate the pinned bundle does not trust (as after a renewal the list has not
/// caught up with).
#[tokio::test]
async fn an_unreachable_studio_is_logged_once_with_its_failure() {
    use std::process::{Command, Stdio};
    let directory = tempfile::tempdir().unwrap();
    let (key, certificate) = (
        directory.path().join("key.pem"),
        directory.path().join("cert.pem"),
    );
    let made = Command::new("openssl")
        .args([
            "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
        ])
        .args(["-subj", "/CN=127.0.0.1", "-keyout"])
        .arg(&key)
        .arg("-out")
        .arg(&certificate)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("openssl runs");
    assert!(made.success(), "a self-signed certificate is made");
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .unwrap()
        .port();
    let mut server = Command::new("openssl")
        .args(["s_server", "-quiet", "-accept", &port.to_string(), "-cert"])
        .arg(&certificate)
        .arg("-key")
        .arg(&key)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("openssl s_server starts");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(
            std::time::Instant::now() < deadline,
            "the TLS server never listened"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let tls = format!("https://127.0.0.1:{port}");
    for (case, failure) in [
        ("refused", "connection refused"),
        ("proxy", "Studio or its proxy answered 502"),
        ("certificate", "certificate not trusted"),
    ] {
        let mut f = Fixture::new().await;
        let server_address = match case {
            "refused" => {
                only_tenant(&mut f.broker).authority.base = format!("http://{REFUSED}");
                format!("http://{REFUSED}")
            }
            "proxy" => {
                wiremock::Mock::given(wiremock::matchers::path("/internal/models/claim"))
                    .respond_with(wiremock::ResponseTemplate::new(502))
                    .expect(1)
                    .mount(&f.studio)
                    .await;
                f.studio.uri()
            }
            _ => {
                let binding =
                    crate::authority::Binding::new(&format!("{tls}/"), TEST_CA, &"x".repeat(32))
                        .unwrap();
                only_tenant(&mut f.broker).authority =
                    crate::authority::Authority::new(&binding).unwrap();
                tls.clone()
            }
        };
        let logs = Logs::capture();
        assert_eq!(
            status(&f.broker, f.request()).await,
            StatusCode::SERVICE_UNAVAILABLE,
            "{case}"
        );
        let lines = logs.lines("studio_unreachable");
        assert_eq!(lines.len(), 1, "{case}: {lines:#?}");
        assert!(
            lines[0].contains("tenant=one")
                && lines[0].contains(&format!("server={server_address}"))
                && lines[0].contains(&format!("failure=\"{failure}\"")),
            "{case}: {lines:#?}"
        );
        assert!(logs.lines("lease_connection_not_listed").is_empty());
        logs.assert_no_secret();
    }
    let _ = server.kill();
    let _ = server.wait();
}

/// The kind of failure comes from the error's causes, never from the server's address: an
/// address that contains "certificate" still reads as a refused connection, or as a
/// timeout for a server that takes the connection and never answers the TLS handshake.
#[tokio::test]
async fn a_server_address_does_not_decide_the_failure_kind() {
    // Takes connections (the kernel's backlog) and never speaks.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let silent = format!("https://{}", listener.local_addr().unwrap());
    for (case, failure) in [("refused", "connection refused"), ("silent", "timed out")] {
        let mut f = Fixture::new().await;
        let base = if case == "refused" {
            format!("http://{REFUSED}/certificate")
        } else {
            let binding =
                crate::authority::Binding::new(&format!("{silent}/"), TEST_CA, &"x".repeat(32))
                    .unwrap();
            only_tenant(&mut f.broker).authority =
                crate::authority::Authority::new(&binding).unwrap();
            format!("{silent}/certificate")
        };
        only_tenant(&mut f.broker).authority.base = base.clone();
        let logs = Logs::capture();
        assert_eq!(
            status(&f.broker, f.request()).await,
            StatusCode::SERVICE_UNAVAILABLE,
            "{case}"
        );
        let lines = logs.lines("studio_unreachable");
        assert_eq!(lines.len(), 1, "{case}: {lines:#?}");
        assert!(
            lines[0].contains(&format!("server={base}"))
                && lines[0].contains(&format!("failure=\"{failure}\""))
                && !lines[0].contains("certificate not trusted"),
            "{case}: {lines:#?}"
        );
    }
}
