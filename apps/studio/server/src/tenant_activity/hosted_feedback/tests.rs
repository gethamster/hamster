use super::*;
use crate::system_mcp::hosted_feedback::ReportKind;
use axum::{
    Json as AxumJson, Router,
    http::HeaderMap,
    response::{IntoResponse, Response as AxumResponse},
    routing::post,
};
use serde_json::json;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use tokio::sync::mpsc;

const DASHBOARD_PATH: &str = "/api/tenant-tool-feedback/tenant-one";
const KEY: &str = "synthetic-hosted-feedback-credential";

struct Dashboard {
    settings: Settings,
    endpoint: Url,
    requests: mpsc::UnboundedReceiver<(HeaderMap, Value)>,
    server: JoinHandle<()>,
    _key_file: tempfile::NamedTempFile,
}

impl Dashboard {
    async fn start(replies: Vec<AxumResponse>) -> anyhow::Result<Self> {
        let replies = Arc::new(Mutex::new(VecDeque::from(replies)));
        let (sender, requests) = mpsc::unbounded_channel();
        let dashboard = Router::new().route(
            DASHBOARD_PATH,
            post(
                move |headers: HeaderMap, AxumJson(payload): AxumJson<Value>| async move {
                    sender.send((headers, payload)).expect("request observer");
                    replies
                        .lock()
                        .expect("Dashboard replies")
                        .pop_front()
                        .unwrap_or_else(|| StatusCode::INTERNAL_SERVER_ERROR.into_response())
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin: Url = format!("http://{}/", listener.local_addr()?).parse()?;
        let endpoint = origin.join(DASHBOARD_PATH)?;
        let key_file = tempfile::NamedTempFile::new()?;
        std::fs::write(key_file.path(), format!("  {KEY}\n"))?;
        let server = tokio::spawn(async move {
            axum::serve(listener, dashboard)
                .await
                .expect("test Dashboard");
        });
        let settings = Settings {
            tenant: "tenant-one".into(),
            origin,
            key_file: key_file.path().into(),
        };
        Ok(Self {
            settings,
            endpoint,
            requests,
            server,
            _key_file: key_file,
        })
    }
}

impl Drop for Dashboard {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn report() -> WireReport {
    WireReport {
        version: 1,
        report_id: Uuid::new_v4(),
        recorded_at: Utc::now(),
        source_revision: Some("a1b2c3".into()),
        operation: Some("read threads/{threadId}".into()),
        kind: ReportKind::Broken,
        reported_text: "The tool returned an empty list instead of the saved threads.".into(),
        about: None,
    }
}

fn receipt(report_id: Uuid) -> Value {
    json!({"reportId": report_id, "receivedAt": Utc::now()})
}

fn refusal(status: StatusCode, code: &str, retryable: bool) -> AxumResponse {
    let body = json!({"success": false, "data": null, "error": {
        "code": code, "retryable": retryable,
    }});
    (status, AxumJson(body)).into_response()
}

#[tokio::test]
async fn hosted_feedback_sender_dashboard_wire() -> anyhow::Result<()> {
    let report = report();
    let terminal_saved = [
        (StatusCode::BAD_REQUEST, "invalid_request"),
        (StatusCode::UNAUTHORIZED, "unauthorized"),
        (StatusCode::UNAUTHORIZED, "tenant_unauthorized"),
        (StatusCode::FORBIDDEN, "tenant_forbidden"),
        (StatusCode::NOT_FOUND, "not_found"),
        (StatusCode::NOT_FOUND, "tenant_not_found"),
        (StatusCode::CONFLICT, "relay_closed"),
        (StatusCode::PAYLOAD_TOO_LARGE, "payload_too_large"),
    ];
    let mut replies = terminal_saved
        .iter()
        .map(|&(status, code)| refusal(status, code, false))
        .collect::<Vec<_>>();
    replies.push(refusal(StatusCode::CONFLICT, "conflict", false));
    let mut limited = refusal(StatusCode::TOO_MANY_REQUESTS, "rate_limited", true);
    limited
        .headers_mut()
        .insert(header::RETRY_AFTER, "120".parse()?);
    replies.push(limited);
    replies.push(refusal(
        StatusCode::SERVICE_UNAVAILABLE,
        "unavailable",
        true,
    ));
    replies.push(StatusCode::UNAUTHORIZED.into_response());
    replies.push(refusal(
        StatusCode::NOT_FOUND,
        "unknown_host_verdict",
        false,
    ));
    replies.push(refusal(StatusCode::NOT_FOUND, "relay_closed", false));
    replies.push(AxumJson(receipt(Uuid::new_v4())).into_response());
    replies
        .push(format!("{}{}", receipt(report.report_id), " ".repeat(REPLY_LIMIT)).into_response());
    replies.push(
        (
            StatusCode::TEMPORARY_REDIRECT,
            [(header::LOCATION, DASHBOARD_PATH)],
        )
            .into_response(),
    );
    replies.push(AxumJson(receipt(report.report_id)).into_response());
    let expected_requests = replies.len();
    let mut dashboard = Dashboard::start(replies).await?;
    let client = client()?;
    let send_report = || {
        send(
            &dashboard.settings,
            &dashboard.endpoint,
            &client,
            &report,
            REQUEST_TIMEOUT,
        )
    };
    for (_, code) in terminal_saved {
        assert!(matches!(send_report().await, Outcome::Refused), "{code}");
    }
    assert!(matches!(
        send_report().await,
        Outcome::NotConfirmed(Failure::RelayConflict)
    ));
    assert!(matches!(
        send_report().await,
        Outcome::Retry { hint, failure: Failure::RateLimited } if hint == Duration::from_secs(120)
    ));
    for (label, expected) in [
        ("unavailable", Failure::RelayUnavailable),
        ("bare refusal", Failure::UnexpectedReply),
        ("unknown code", Failure::UnexpectedReply),
        ("mismatched code", Failure::UnexpectedReply),
        ("wrong ID", Failure::InvalidReceipt),
        ("oversize", Failure::InvalidReceipt),
        ("redirect", Failure::UnexpectedReply),
    ] {
        assert!(
            matches!(send_report().await, Outcome::Retry { failure, .. } if failure == expected),
            "{label}"
        );
    }
    assert!(matches!(
        send_report().await,
        Outcome::Delivered(ack) if ack.report_id == report.report_id
    ));

    let expected_body = json!({
        "version": 1,
        "reportId": report.report_id,
        "recordedAt": report.recorded_at,
        "sourceRevision": "a1b2c3",
        "operation": "read threads/{threadId}",
        "kind": "broken",
        "reportedText": report.reported_text,
    });
    for _ in 0..expected_requests {
        let (headers, payload) = dashboard.requests.try_recv()?;
        assert_eq!(headers[header::AUTHORIZATION], format!("Bearer {KEY}"));
        assert_eq!(payload, expected_body);
    }
    assert!(dashboard.requests.try_recv().is_err());
    Ok(())
}

#[test]
fn hosted_feedback_sender_retry_after_formats() {
    let date = "Sun, 06 Nov 1994 08:49:37 GMT";
    let time = httpdate::parse_http_date(date).expect("fixed test date");
    let delay = Duration::from_secs(37);
    assert_eq!(retry_after("37", time), delay);
    assert_eq!(retry_after(date, time - delay), delay);
    assert_eq!(
        retry_after("Sunday, 06-Nov-94 08:49:37 GMT", time - delay),
        delay
    );
    assert_eq!(retry_after(date, time + delay), Duration::ZERO);
    assert_eq!(retry_after("+37", time), Duration::ZERO);
    assert_eq!(
        retry_after("999999999999999999999", time),
        Duration::from_secs(u64::MAX)
    );
}

async fn project(pool: &PgPool) -> anyhow::Result<(Uuid, Uuid)> {
    let mut tx = pool.begin().await?;
    let actor = Uuid::new_v4();
    let org = Uuid::new_v4();
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Feedback Sender')")
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Feedback Source',$2)")
        .bind(org)
        .bind(org.to_string())
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Source','source')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$1,'organization',$2)")
        .bind(org)
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id)
         VALUES($1,$2,$2,$1,'project',$3)",
    )
    .bind(project)
    .bind(org)
    .bind(actor)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((org, project))
}

async fn persist(
    pool: &PgPool,
    settings: Option<&Settings>,
    source: (Uuid, Uuid),
    report: &WireReport,
) -> anyhow::Result<bool> {
    let mut tx = pool.begin().await?;
    let admitted = enqueue_bound(&mut tx, settings, source.0, source.1, report).await?;
    tx.commit().await?;
    Ok(admitted)
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_hosted_feedback_sender_restart_retries_the_frozen_report() -> anyhow::Result<()> {
    studio_db::test_util::isolated("hosted_feedback_retry", |pool| async move {
        let source = project(&pool).await?;
        let report = report();
        let mut unavailable = refusal(StatusCode::SERVICE_UNAVAILABLE, "unavailable", true);
        let retry_at = SystemTime::now() + Duration::from_secs(120);
        unavailable.headers_mut().insert(
            header::RETRY_AFTER,
            httpdate::fmt_http_date(retry_at).parse()?,
        );
        let ack = receipt(report.report_id);
        let replies = vec![unavailable, AxumJson(ack.clone()).into_response()];
        let mut dashboard = Dashboard::start(replies).await?;
        let settings = &dashboard.settings;
        let endpoint = &dashboard.endpoint;
        assert!(persist(&pool, Some(settings), source, &report).await?);
        assert!(tick(&pool, settings, endpoint, &client()?).await?);
        let (_, first) = dashboard.requests.try_recv()?;

        let (state, retained, respects_hint, context): (String, Value, bool, Value) =
            sqlx::query_as(
                "SELECT state,payload,lease_until>now()+interval '100 seconds',context
             FROM intelligence_events WHERE operation_id=$1",
            )
            .bind(report.report_id.to_string())
            .fetch_one(&pool)
            .await?;
        assert_eq!(state, "queued");
        assert_eq!(retained, first);
        assert!(respects_hint);
        assert_eq!(context["possibly_delivered"], true);
        assert_eq!(context["last_failure"], "relay_unavailable");
        let restarted_client = client()?;
        assert!(!tick(&pool, settings, endpoint, &restarted_client).await?);
        assert!(dashboard.requests.try_recv().is_err());

        sqlx::query(
            "UPDATE intelligence_events SET lease_until=now(),attempts=5 WHERE operation_id=$1",
        )
        .bind(report.report_id.to_string())
        .execute(&pool)
        .await?;
        assert!(tick(&pool, settings, endpoint, &restarted_client).await?);
        let (_, resent) = dashboard.requests.try_recv()?;
        assert_eq!(resent, first);
        let (state, payload, received, lease_cleared): (String, Value, Value, bool) =
            sqlx::query_as(
                "SELECT state,payload,receipt,lease_until IS NULL AND lease_id IS NULL
             FROM intelligence_events WHERE operation_id=$1",
            )
            .bind(report.report_id.to_string())
            .fetch_one(&pool)
            .await?;
        assert_eq!(state, "complete");
        assert_eq!(payload, json!({}));
        assert_eq!(received, ack);
        assert!(lease_cleared);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_hosted_feedback_sender_refusal_after_lost_ack_is_unknown() -> anyhow::Result<()> {
    studio_db::test_util::isolated("hosted_feedback_lost_ack", |pool| async move {
        let source = project(&pool).await?;
        let report = report();
        let mut dashboard = Dashboard::start(vec![
            StatusCode::OK.into_response(),
            refusal(StatusCode::CONFLICT, "relay_closed", false),
        ])
        .await?;
        let settings = &dashboard.settings;
        let endpoint = &dashboard.endpoint;
        assert!(persist(&pool, Some(settings), source, &report).await?);
        assert!(tick(&pool, settings, endpoint, &client()?).await?);
        let (_, first) = dashboard.requests.try_recv()?;
        let (state, context): (String, Value) =
            sqlx::query_as("SELECT state,context FROM intelligence_events")
                .fetch_one(&pool)
                .await?;
        assert_eq!(state, "queued");
        assert_eq!(context["possibly_delivered"], true);
        assert_eq!(context["last_failure"], "invalid_receipt");

        sqlx::query("UPDATE intelligence_events SET lease_until=now()")
            .execute(&pool)
            .await?;
        assert!(tick(&pool, settings, endpoint, &client()?).await?);
        let (_, second) = dashboard.requests.try_recv()?;
        assert_eq!(second, first);
        let (state, payload, has_receipt, context): (String, Value, bool, Value) = sqlx::query_as(
            "SELECT state,payload,receipt IS NOT NULL,context FROM intelligence_events",
        )
        .fetch_one(&pool)
        .await?;
        assert_eq!(state, "unknown");
        assert_eq!(payload, json!({}));
        assert!(!has_receipt);
        assert_eq!(context["possibly_delivered"], true);
        assert_eq!(context["last_failure"], "relay_refused");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_hosted_feedback_sender_retries_live_unknown_route_response() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("hosted_feedback_unknown_route", |pool| async move {
        let source = project(&pool).await?;
        let report = report();
        let unknown_route = || {
            (
                StatusCode::NOT_FOUND,
                [(header::CONTENT_TYPE, "application/json")],
                r#"{"error":"Not found."}"#,
            )
                .into_response()
        };
        let mut dashboard = Dashboard::start(vec![unknown_route(), unknown_route()]).await?;
        let settings = &dashboard.settings;
        let endpoint = &dashboard.endpoint;
        let http = client()?;
        assert!(persist(&pool, Some(settings), source, &report).await?);
        for attempts in [1, 2] {
            assert!(tick(&pool, settings, endpoint, &http).await?);
            let _request = dashboard.requests.try_recv()?;
            let state: (String, i32, bool, Value) = sqlx::query_as(
                "SELECT state,attempts,lease_until>now(),context FROM intelligence_events",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(
                (state.0.as_str(), state.1, state.2),
                ("queued", attempts, true)
            );
            assert_eq!(state.3["last_failure"], "unexpected_reply");
            assert_eq!(state.3["possibly_delivered"], true);
            sqlx::query("UPDATE intelligence_events SET lease_until=now()")
                .execute(&pool)
                .await?;
        }
        sqlx::query("UPDATE intelligence_events SET created_at=now()-interval '7 days'")
            .execute(&pool)
            .await?;
        assert!(!tick(&pool, settings, endpoint, &http).await?);
        let expired: String = sqlx::query_scalar("SELECT state FROM intelligence_events")
            .fetch_one(&pool)
            .await?;
        assert_eq!(expired, "unknown");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_hosted_feedback_sender_refusal_after_pre_delivery_failures_stays_local()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("hosted_feedback_stays_local", |pool| async move {
        let source = project(&pool).await?;
        let report = report();
        let mut dashboard = Dashboard::start(vec![
            refusal(StatusCode::TOO_MANY_REQUESTS, "rate_limited", true),
            refusal(StatusCode::CONFLICT, "relay_closed", false),
        ])
        .await?;
        let settings = &dashboard.settings;
        let endpoint = &dashboard.endpoint;
        let client = client()?;
        let invalid_key = tempfile::tempdir()?;
        let mut missing_credentials = settings.clone();
        missing_credentials.key_file = invalid_key.path().join("missing");
        assert!(persist(&pool, Some(settings), source, &report).await?);
        let report_state = "SELECT state,context FROM intelligence_events";

        assert!(tick(&pool, &missing_credentials, endpoint, &client).await?);
        assert!(dashboard.requests.try_recv().is_err());
        for failure in ["credential", "rate_limited"] {
            let (state, context): (String, Value) =
                sqlx::query_as(report_state).fetch_one(&pool).await?;
            assert_eq!(state, "queued");
            assert_eq!(context["possibly_delivered"], false);
            assert_eq!(context["last_failure"], failure);
            sqlx::query("UPDATE intelligence_events SET lease_until=now()")
                .execute(&pool)
                .await?;
            assert!(tick(&pool, settings, endpoint, &client).await?);
            assert!(dashboard.requests.try_recv().is_ok());
        }
        let (state, context): (String, Value) =
            sqlx::query_as(report_state).fetch_one(&pool).await?;
        assert_eq!(state, "suppressed");
        assert_eq!(context["possibly_delivered"], false);
        assert_eq!(context["last_failure"], "relay_refused");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_hosted_feedback_sender_cap_across_source_orgs() -> anyhow::Result<()> {
    studio_db::test_util::isolated("hosted_feedback_cap", |pool| async move {
        let first_org = project(&pool).await?;
        let second_org = project(&pool).await?;
        let mut dashboard = Dashboard::start(vec![]).await?;
        let settings = &dashboard.settings;
        let no_settings = Settings::from_values(None, None, None)?;
        assert!(!persist(&pool, no_settings.as_ref(), first_org, &report()).await?);
        assert!(!tick(&pool, settings, &dashboard.endpoint, &client()?).await?);
        assert!(dashboard.requests.try_recv().is_err());

        let mut tx = pool.begin().await?;
        for _ in 0..MAX_PENDING - 1 {
            assert!(
                enqueue_bound(&mut tx, Some(settings), first_org.0, first_org.1, &report()).await?
            );
        }
        tx.commit().await?;
        let leased = claim(&pool, &settings.tenant)
            .await?
            .expect("pending report");
        let left = report();
        let right = report();
        let (left_admitted, right_admitted) = tokio::try_join!(
            persist(&pool, Some(settings), first_org, &left),
            persist(&pool, Some(settings), second_org, &right),
        )?;
        assert_ne!(left_admitted, right_admitted);
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM intelligence_events")
            .fetch_one(&pool)
            .await?;
        assert_eq!(count, MAX_PENDING);
        finish(&pool, &leased, Outcome::Refused).await?;
        assert!(persist(&pool, Some(settings), second_org, &report()).await?);
        let (pending, saved): (i64, i64) = sqlx::query_as(
            "SELECT count(*) FILTER (WHERE state IN ('queued','leased')),
                    count(*) FILTER (WHERE state='suppressed') FROM intelligence_events",
        )
        .fetch_one(&pool)
        .await?;
        assert_eq!((pending, saved), (MAX_PENDING, 1));
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_hosted_feedback_sender_expiry_lease_fencing_and_tenant_binding()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("hosted_feedback_leases", |pool| async move {
        let source = project(&pool).await?;
        let closed = refusal(StatusCode::CONFLICT, "relay_closed", false);
        let mut dashboard = Dashboard::start(vec![closed]).await?;
        let settings = &dashboard.settings;
        let original = report();
        assert!(persist(&pool, Some(settings), source, &original).await?);
        let old_lease = claim(&pool, &settings.tenant).await?.expect("initial claim");
        assert!(!old_lease.possibly_delivered);
        assert!(claim(&pool, &settings.tenant).await?.is_none());
        sqlx::query("UPDATE intelligence_events SET lease_until=now() WHERE id=$1")
            .bind(old_lease.id)
            .execute(&pool)
            .await?;
        let fresh_lease = claim(&pool, &settings.tenant).await?.expect("renewed claim");
        assert_eq!(fresh_lease.id, old_lease.id);
        assert_ne!(fresh_lease.lease_id, old_lease.lease_id);
        assert!(fresh_lease.possibly_delivered);
        finish(&pool, &old_lease, Outcome::Refused).await?;
        let state: String = sqlx::query_scalar("SELECT state FROM intelligence_events WHERE id=$1")
            .bind(fresh_lease.id)
            .fetch_one(&pool)
            .await?;
        assert_eq!(state, "leased");
        let outcome = attempt(settings, &dashboard.endpoint, &client()?, &fresh_lease).await;
        finish(&pool, &fresh_lease, outcome).await?;
        assert!(dashboard.requests.try_recv().is_ok());

        let expired = report();
        let wrong_tenant = report();
        assert!(persist(&pool, Some(settings), source, &expired).await?);
        assert!(persist(&pool, Some(settings), source, &wrong_tenant).await?);
        sqlx::query("UPDATE intelligence_events SET created_at=now()-interval '8 days' WHERE operation_id=$1")
            .bind(expired.report_id.to_string())
            .execute(&pool)
            .await?;
        sqlx::query("UPDATE intelligence_events SET thread_key='another-tenant' WHERE operation_id=$1")
            .bind(wrong_tenant.report_id.to_string())
            .execute(&pool)
            .await?;
        assert!(!tick(&pool, settings, &dashboard.endpoint, &client()?).await?);
        assert!(dashboard.requests.try_recv().is_err());
        let states: Vec<(String, Value)> = sqlx::query_as("SELECT state,payload FROM intelligence_events")
            .fetch_all(&pool)
            .await?;
        assert_eq!(states, vec![("unknown".into(), json!({})); 3]);
        Ok(())
    })
    .await
}
