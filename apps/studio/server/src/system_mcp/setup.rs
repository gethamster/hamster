//! Setup an agent can do itself: connect GitHub installations, link the member's own
//! GitHub account, start a Claude, Codex or Cursor sign-in and take the pasted code, and
//! create a project. Browser steps that Studio cannot finish post `setup.updated` to this
//! member's agent webhook when one is connected, as does an incident on the member's
//! Signals hand-off that started no work or opened its issue's next thread.
use crate::{
    AppState,
    agent_access::Grant,
    authz::{ProjectInput, create_project_in_tx},
    error::{AppError, AppResult},
    webhooks::{Delivery, Secret, Sender},
};
use serde_json::{Value, json};
use studio_core::PRODUCT_NAME;
use uuid::Uuid;

pub const GITHUB_CONNECT: &str = "github.connect";
/// Any member links their own GitHub account; it never connects an installation.
pub const GITHUB_LINK: &str = "github.link";
pub const SUBSCRIPTION_START: &str = "providers.subscription.start";
pub const SUBSCRIPTION_CODE: &str = "providers.subscription.code";
pub const SUBSCRIPTION_STATUS: &str = "providers.subscription.status";
pub const PROJECT_CREATE: &str = "projects.create";
/// The operations [`execute`] runs: the server's dispatch and the setup eval share this list.
pub const OPERATIONS: [&str; 6] = [
    GITHUB_CONNECT,
    GITHUB_LINK,
    SUBSCRIPTION_START,
    SUBSCRIPTION_CODE,
    SUBSCRIPTION_STATUS,
    PROJECT_CREATE,
];

pub(super) async fn execute(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    args: &Value,
) -> AppResult<Value> {
    match operation {
        GITHUB_CONNECT => {
            require_admin(state, grant).await?;
            let device = !super::mcp_apps::from_card(args);
            crate::github::begin_install(state, grant.actor_id, grant.org_id, device).await
        }
        GITHUB_LINK => crate::github::begin_link(state, grant.actor_id, grant.org_id).await,
        SUBSCRIPTION_START => {
            crate::providers::start_for_member(
                state,
                grant.actor_id,
                args["body"].as_str().unwrap_or_default(),
            )
            .await
        }
        SUBSCRIPTION_STATUS => {
            let attempt = attempt_id(args)?;
            crate::providers::status_for_member(grant.actor_id, attempt).await
        }
        SUBSCRIPTION_CODE => {
            let attempt = if args["attemptId"].is_null() {
                None
            } else {
                Some(attempt_id(args)?)
            };
            let code = args["code"].as_str().unwrap_or_default();
            crate::providers::submit_for_member(grant.actor_id, attempt, code).await
        }
        PROJECT_CREATE => {
            create_project(state, grant, args["body"].as_str().unwrap_or_default()).await
        }
        op if super::models::OPERATIONS.contains(&op) => {
            super::models::execute(state, grant, op, args).await
        }
        op if super::source_export::OPERATIONS.contains(&op) => {
            super::source_export::execute(state, grant, op, args).await
        }
        _ => Err(AppError::Invalid("Unsupported setup operation.".into())),
    }
}

fn attempt_id(args: &Value) -> AppResult<Uuid> {
    args["attemptId"]
        .as_str()
        .and_then(|value| Uuid::parse_str(value).ok())
        .ok_or_else(|| {
            AppError::Invalid("The attempt id must be the attemptId from the sign-in.".into())
        })
}

async fn require_admin(state: &AppState, grant: &Grant) -> AppResult<()> {
    state
        .authz
        .check(grant.actor_id, grant.org_id, grant.org_id, "manage_org")
        .await
}

/// `create source/project`: an organization admin creates a project, and this connection
/// covers it at once (`agent_access::cover_created`). An active project that already has the name is
/// returned as it is: this connection covers it only if the person adds it in Studio, because
/// an agent never widens its own connection to a project that already holds work.
async fn create_project(state: &AppState, grant: &Grant, name: &str) -> AppResult<Value> {
    let name = name.trim();
    if name.is_empty() || name.len() > 200 {
        return Err(AppError::Invalid(
            "Enter a project name of at most 200 characters.".into(),
        ));
    }
    require_admin(state, grant).await?;
    let existing: Option<(Uuid, String, String)> = sqlx::query_as(
        "SELECT id,slug,name FROM projects WHERE org_id=$1 AND lower(btrim(name))=lower($2) AND archived_at IS NULL ORDER BY id LIMIT 1",
    )
    .bind(grant.org_id)
    .bind(name)
    .fetch_optional(&state.pool)
    .await?;
    if let Some((id, slug, name)) = existing {
        let covered = crate::agent_access::covers(&state.pool, grant.id, id).await?;
        return Ok(project_receipt(state, id, &slug, &name, false, covered));
    }
    let mut tx = state.pool.begin().await?;
    let created = create_project_in_tx(
        state,
        &mut tx,
        grant.actor_id,
        grant.org_id,
        ProjectInput {
            name: name.to_owned(),
            unit_id: None,
            repository_id: None,
            slug: None,
            backend_tenant_id: None,
            backend_project_id: None,
        },
    )
    .await?;
    let id: Uuid = serde_json::from_value(created["id"].clone())
        .map_err(|_| AppError::Internal(anyhow::anyhow!("created project has no id")))?;
    let covered = crate::agent_access::cover_created(state, &mut tx, grant.id, id).await?;
    let slug: String = sqlx::query_scalar("SELECT slug FROM projects WHERE id=$1")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(project_receipt(state, id, &slug, name, true, covered))
}

/// What `create source/project` returns: the project, whether this connection covers it, the
/// prefix that reaches it, and otherwise the one Studio page where the person adds it.
fn project_receipt(
    state: &AppState,
    id: Uuid,
    slug: &str,
    name: &str,
    created: bool,
    covered: bool,
) -> Value {
    let mut receipt = json!({
        "id": id,
        "slug": slug,
        "name": name,
        "created": created,
        "covered": covered,
    });
    if covered {
        receipt["path"] = json!(format!("projects/{slug}/"));
        receipt["note"] = json!(format!(
            "This connection covers the project. Put projects/{slug}/ before a path to act in it."
        ));
    } else {
        let url = super::links::SettingsPage::PersonalAgents.url(state.config.origin());
        receipt["addProjectUrl"] = json!(url);
        receipt["note"] = json!(format!(
            "This connection does not cover this project. Only the person can add it to this connection, in {PRODUCT_NAME} with their own sign-in. Send them {url}, then read projects."
        ));
    }
    receipt
}

/// One receiver URL: its subscription IDs, whether it is a Studio webhook, its secret and
/// its Authorization value.
type Receiver = (String, Vec<String>, bool, String, Option<String>);

/// Posts `setup.updated` to every webhook this member's agent connections hold, with the
/// same retries as other events, and records each outcome as that webhook's latest delivery
/// (`read webhook`), so the agent can tell the person without being told it is done.
pub async fn notify(state: &AppState, member: Uuid, step: &str, ok: bool, detail: &str) {
    let summary = summary(step, ok, detail);
    notify_in_organization(state, member, None, step, ok, detail, &summary, None).await;
}

/// The step that tells the member an incident hand-off runs as when an
/// incident's work did not start, or when its fix's hold ran out. Its detail is the notice.
pub(crate) const SIGNALS_HANDOFF: &str = "signalsHandoff";

/// Posts a hand-off notice only to the member's agent connections in the hand-off's own
/// organization: the incident is that organization's, so no other one hears of it.
pub(crate) async fn notify_signals_handoff(
    state: &AppState,
    member: Uuid,
    org: Uuid,
    notice: &str,
) {
    let summary = summary(SIGNALS_HANDOFF, false, notice);
    notify_in_organization(
        state,
        member,
        Some(org),
        SIGNALS_HANDOFF,
        false,
        notice,
        &summary,
        None,
    )
    .await;
}

pub(crate) async fn notify_github(
    state: &AppState,
    member: Uuid,
    org: Option<Uuid>,
    ok: bool,
    detail: &str,
) {
    notify_github_current(state, member, org, ok, detail, None).await;
}

pub(crate) async fn notify_github_current(
    state: &AppState,
    member: Uuid,
    org: Option<Uuid>,
    ok: bool,
    detail: &str,
    current: Option<&crate::github::device::Notification>,
) {
    let summary = summary("github", ok, detail);
    notify_in_organization(state, member, org, "github", ok, detail, &summary, current).await;
}

/// A member's own GitHub account is linked: names the account, in every organization the
/// member's agents act in, so the person can tell whether the approval was theirs.
pub(crate) async fn notify_github_link(
    state: &AppState,
    member: Uuid,
    linked: &crate::github::LinkedAccount,
) {
    let detail = linked.sentence();
    notify_in_organization(state, member, None, "github", true, &detail, &detail, None).await;
}

/// Whoever approves a code becomes its member's account. Each other active member who
/// linked `linked`'s account is told who linked it too, in every organization they share
/// with `member`, whenever a link (personal or install) makes it this member's account.
/// Only through their assistant's events: a member with no connected assistant is not told.
pub(crate) async fn notify_github_owners(
    state: &AppState,
    member: Uuid,
    linked: &crate::github::LinkedAccount,
) {
    let (name, others) = match crate::github::also_linked_by(&state.pool, member, linked).await {
        Ok(found) => found,
        Err(error) => {
            // The link stands; its credential is already stored.
            tracing::warn!(%error, %member, "a linked GitHub account's other holders were not told");
            return;
        }
    };
    let detail = linked.also_linked(&name);
    let summary = owner_linked_summary(&linked.login, &name);
    for (owner, shared) in others {
        notify_in_organization(
            state,
            owner,
            Some(shared),
            "github",
            true,
            &detail,
            &summary,
            None,
        )
        .await;
    }
}

/// Plain-English notice for a member whose GitHub account another member also linked.
fn owner_linked_summary(login: &str, by: &str) -> String {
    format!(
        "Your GitHub account {login} is now also linked by {by}. If you did not approve this, contact an admin of this instance."
    )
}

/// A GitHub step did not finish. A member's own link says so as a link: it connects nothing.
/// `detail` carries the full recovery context; `cause` is the plain-English reason shown to
/// the person in `summary` without agent tool instructions.
pub(crate) async fn notify_github_failed(
    state: &AppState,
    member: Uuid,
    org: Option<Uuid>,
    personal: bool,
    detail: &str,
    cause: &str,
    current: Option<&crate::github::device::Notification>,
) {
    let summary = github_failed_summary(personal, cause);
    notify_in_organization(
        state, member, org, "github", false, detail, &summary, current,
    )
    .await;
}

fn github_failed_summary(personal: bool, cause: &str) -> String {
    if personal {
        format!("The GitHub account was not linked: {cause}")
    } else {
        summary("github", false, cause)
    }
}

async fn notify_in_organization(
    state: &AppState,
    member: Uuid,
    org: Option<Uuid>,
    step: &str,
    ok: bool,
    detail: &str,
    summary: &str,
    current: Option<&crate::github::device::Notification>,
) {
    // A Studio webhook hears every setup step; a client's MCP Events subscription only
    // when it subscribed to setup.updated, and then carries its subscription ID.
    type SubscriptionRow = (
        String,
        Uuid,
        bool,
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let rows: Vec<SubscriptionRow> = match sqlx::query_as(
        "SELECT s.id, s.grant_id, s.origin='studio', s.url, s.secret, s.secret_sealed, s.auth_header, s.auth_header_sealed \
         FROM mcp_event_subscriptions s JOIN agent_connections c ON c.id=s.grant_id \
         WHERE c.actor_id=$1 AND c.revoked_at IS NULL \
         AND ($2::uuid IS NULL OR c.org_id=$2) \
         AND (s.origin='studio' OR s.event='setup.updated') AND s.origin<>'chat' \
         AND (s.expires_at IS NULL OR s.expires_at>now()) ORDER BY s.url, s.origin='studio' DESC, s.id",
    )
    .bind(member)
    .bind(org)
    .fetch_all(&state.pool)
    .await
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "setup webhook lookup failed");
            return;
        }
    };
    let configured_secret = state.config.harness_service_secret.as_deref();
    // One POST per receiver URL; a Studio webhook's rows (one per event) share it.
    let mut receivers: Vec<Receiver> = Vec::new();
    for (id, grant_id, studio, url, secret_legacy, secret_sealed, auth_legacy, auth_sealed) in rows
    {
        match receivers.last_mut() {
            Some(last) if last.0 == url => last.1.push(id),
            _ => {
                let owner = grant_id.to_string();
                let secret = match studio_core::column_seal::open_required_sealed(
                    configured_secret,
                    studio_core::column_seal::MCP_EVENT_SUBSCRIPTION_SECRET,
                    &id,
                    &owner,
                    secret_legacy,
                    secret_sealed,
                ) {
                    Ok(value) => value,
                    Err(error) => {
                        tracing::warn!(%error, "setup webhook secret could not be opened");
                        continue;
                    }
                };
                let authorization = match studio_core::column_seal::open_optional_sealed(
                    configured_secret,
                    studio_core::column_seal::MCP_EVENT_SUBSCRIPTION_AUTH_HEADER,
                    &id,
                    &owner,
                    auth_legacy,
                    auth_sealed,
                ) {
                    Ok(value) => value,
                    Err(error) => {
                        tracing::warn!(%error, "setup webhook authorization could not be opened");
                        continue;
                    }
                };
                receivers.push((url, vec![id], studio, secret, authorization));
            }
        }
    }
    #[cfg(not(test))]
    let sender = Sender::default();
    #[cfg(test)]
    let sender = Sender::for_config(&state.config);
    // Concurrently: a dead receiver's retries must not hold back a live one.
    futures::future::join_all(
        receivers
            .into_iter()
            .map(|receiver| deliver(state, &sender, receiver, step, ok, detail, summary, current)),
    )
    .await;
}

async fn deliver(
    state: &AppState,
    sender: &Sender,
    (url, ids, studio, secret, authorization): Receiver,
    step: &str,
    ok: bool,
    detail: &str,
    summary: &str,
    current: Option<&crate::github::device::Notification>,
) {
    let Ok(secret) = Secret::parse(&secret) else {
        return;
    };
    let event = format!("evt_setup_{}", Uuid::new_v4().simple());
    let body = payload(&event, step, ok, detail, summary).to_string();
    let mut headers = Vec::new();
    if !studio {
        headers.push((super::events::SUBSCRIPTION_HEADER, ids[0].as_str()));
    }
    if let Some(value) = authorization.as_deref() {
        headers.push(("authorization", value));
    }
    let is_current = || async {
        match current {
            None => Ok(true),
            Some(notification) => notification.is_current(&state.pool).await,
        }
    };
    let Some(delivery) = sender
        .deliver_if(
            &url,
            &event,
            &secret,
            &headers,
            body.as_bytes(),
            &is_current,
        )
        .await
    else {
        return;
    };
    let error = match delivery {
        Delivery::Delivered => None,
        Delivery::Gone => Some("The receiver answered 410 Gone.".to_owned()),
        Delivery::TooLarge => Some("The receiver refused an event's size (413).".to_owned()),
        Delivery::Failed(failure) => Some(if failure.is_retryable() {
            format!("Not delivered after retries. {}", failure.describe())
        } else {
            format!("Not delivered. {}", failure.describe())
        }),
    };
    if let Some(error) = &error {
        tracing::warn!(%error, "setup webhook was not delivered");
    }
    for id in &ids {
        if let Err(failure) =
            super::events::store::delivered(&state.pool, id, error.as_deref()).await
        {
            tracing::warn!(error = %failure, "setup webhook outcome not recorded");
        }
    }
}

/// Builds the signed `setup.updated` webhook JSON envelope. `data.summary` is plain-English
/// copy for the person; `data.readWith` holds the machine-readable MCP call for the agent.
fn payload(event: &str, step: &str, ok: bool, detail: &str, summary: &str) -> Value {
    json!({
        "eventId": event,
        "name": super::events::SETUP_UPDATED,
        "timestamp": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "data": {
            "step": step,
            "ok": ok,
            "detail": detail,
            "summary": summary,
            "readWith": {"tool": "read", "arguments": {"path": if step == SIGNALS_HANDOFF { "incidents" } else { "source" }}},
        }
    })
}

/// What the agent tells the person: the outcome in their words, not the step's code name.
/// Plain human-readable English only — agent calls live in `readWith`, never in `summary`.
fn summary(step: &str, ok: bool, detail: &str) -> String {
    let what = match step {
        "github" => "GitHub",
        "codingSubscription" => "Your coding subscription",
        "repositories" => "The project's repositories",
        SIGNALS_HANDOFF => return detail.to_owned(),
        other => other,
    };
    match (ok, step) {
        (true, "repositories") if detail.trim().is_empty() => {
            format!("{what} were updated.")
        }
        (true, "repositories") => format!("{what} are chosen: {detail}."),
        (true, _) => format!("{what} is connected."),
        (false, _) => format!("{what} did not connect: {detail}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, body::Bytes, http::StatusCode, routing::post};
    use tokio::sync::oneshot;

    const FORBIDDEN_JARGON: &[&str] = &[
        "Read source",
        "read source",
        "Call update",
        "call update",
        "Tell the person",
        "readWith",
        "githubNextStep",
        "Studio",
        "Supabuild",
    ];

    fn assert_plain_english(text: &str) {
        for forbidden in FORBIDDEN_JARGON {
            assert!(
                !text.contains(forbidden),
                "user-facing setup.updated summary must not contain {forbidden:?}: {text}"
            );
        }
    }

    #[test]
    fn summary_tells_the_person_the_outcome_in_plain_english() {
        let github = super::summary("github", true, "connected");
        assert_eq!(github, "GitHub is connected.");

        let subscription = super::summary("codingSubscription", true, "connected");
        assert_eq!(subscription, "Your coding subscription is connected.");

        let repos = super::summary("repositories", true, "acme/web");
        assert_eq!(repos, "The project's repositories are chosen: acme/web.");

        let empty_repos = super::summary("repositories", true, "");
        assert_eq!(empty_repos, "The project's repositories were updated.");

        let handoff = super::summary(SIGNALS_HANDOFF, false, "No work started.");
        assert_eq!(handoff, "No work started.");

        let failed = super::summary("github", false, "Install the App first.");
        assert_eq!(failed, "GitHub did not connect: Install the App first.");

        let personal_failed =
            super::github_failed_summary(true, "GitHub did not finish linking the account.");
        assert_eq!(
            personal_failed,
            "The GitHub account was not linked: GitHub did not finish linking the account."
        );

        let owner_notice = super::owner_linked_summary("writer", "Jay");
        assert_eq!(
            owner_notice,
            "Your GitHub account writer is now also linked by Jay. If you did not approve this, contact an admin of this instance."
        );

        for text in [
            github,
            subscription,
            repos,
            empty_repos,
            handoff,
            failed,
            personal_failed,
            owner_notice,
        ] {
            assert_plain_english(&text);
        }
    }

    #[test]
    fn payload_keeps_summary_plain_and_agent_hint_in_read_with() {
        let github = super::summary("github", true, "connected");
        let envelope = super::payload("evt_setup_test", "github", true, "connected", &github);
        assert_eq!(envelope["name"], "setup.updated");
        assert_eq!(envelope["data"]["step"], "github");
        assert_eq!(envelope["data"]["ok"], true);
        assert_eq!(envelope["data"]["summary"], "GitHub is connected.");
        assert_eq!(
            envelope["data"]["readWith"],
            json!({"tool": "read", "arguments": {"path": "source"}})
        );
        assert_plain_english(envelope["data"]["summary"].as_str().unwrap());

        let handoff = super::payload(
            "evt_setup_handoff",
            SIGNALS_HANDOFF,
            false,
            "No work started.",
            "No work started.",
        );
        assert_eq!(
            handoff["data"]["readWith"],
            json!({"tool": "read", "arguments": {"path": "incidents"}})
        );
    }

    #[tokio::test]
    async fn live_http_webhook_delivery_emits_plain_english_setup_updated_payload() {
        let (tx, rx) = oneshot::channel::<Value>();
        let tx = std::sync::Arc::new(tokio::sync::Mutex::new(Some(tx)));
        let app = Router::new().route(
            "/webhook",
            post(move |body: Bytes| {
                let tx = tx.clone();
                async move {
                    if let Ok(parsed) = serde_json::from_slice::<Value>(&body)
                        && let Some(sender) = tx.lock().await.take()
                    {
                        let _ = sender.send(parsed);
                    }
                    StatusCode::OK
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let secret = Secret::parse("whsec_MDEyMzQ1Njc4OTAxMjM0NTY3ODkwMTIz").unwrap();
        let url = format!("http://{addr}/webhook");
        let event = "evt_setup_livecheck";
        let summary_text = super::summary("github", true, "connected");
        let body = super::payload(event, "github", true, "connected", &summary_text).to_string();

        let delivery = Sender::loopback()
            .deliver_if(&url, event, &secret, &[], body.as_bytes(), &|| async {
                Ok(true)
            })
            .await;
        assert!(matches!(delivery, Some(Delivery::Delivered)));

        let received = rx.await.expect("webhook receiver got setup.updated");
        assert_eq!(received["name"], "setup.updated");
        assert_eq!(received["data"]["step"], "github");
        assert_eq!(received["data"]["ok"], true);
        assert_eq!(received["data"]["summary"], "GitHub is connected.");
        assert_eq!(
            received["data"]["readWith"],
            json!({"tool": "read", "arguments": {"path": "source"}})
        );
        assert_plain_english(received["data"]["summary"].as_str().unwrap());
        server.abort();
    }
}
