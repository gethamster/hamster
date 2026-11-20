//! Setup an agent can do itself: connect GitHub installations, link the member's own
//! GitHub account, start a Claude, Codex or Cursor sign-in and take the pasted code, and
//! create a project. Browser steps that Studio cannot finish post `setup.updated` to this
//! member's agent webhook when one is connected.
use crate::{
    AppState,
    agent_access::Grant,
    authz::{ProjectInput, create_project_in_tx},
    error::{AppError, AppResult},
    webhooks::{Delivery, Secret, Sender},
};
use serde_json::{Value, json};
use uuid::Uuid;

pub const GITHUB_CONNECT: &str = "github.connect";
/// Any member links their own GitHub account; it never connects an installation.
pub const GITHUB_LINK: &str = "github.link";
pub const SUBSCRIPTION_START: &str = "providers.subscription.start";
pub const SUBSCRIPTION_CODE: &str = "providers.subscription.code";
pub const SUBSCRIPTION_STATUS: &str = "providers.subscription.status";
pub const PROJECT_CREATE: &str = "projects.create";
/// A member opens a thread for work done outside Supabuild; no agent starts.
pub const THREAD_CREATE: &str = "threads.create";
/// The operations [`execute`] runs: the server's dispatch and the setup eval share this list.
pub const OPERATIONS: [&str; 7] = [
    GITHUB_CONNECT,
    GITHUB_LINK,
    SUBSCRIPTION_START,
    SUBSCRIPTION_CODE,
    SUBSCRIPTION_STATUS,
    PROJECT_CREATE,
    THREAD_CREATE,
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
            crate::github::begin_install(state, grant.actor_id, grant.org_id, true).await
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
            let attempt = attempt_id(args)?;
            let code = args["code"].as_str().unwrap_or_default();
            crate::providers::submit_for_member(grant.actor_id, attempt, code).await
        }
        PROJECT_CREATE => {
            create_project(state, grant, args["body"].as_str().unwrap_or_default()).await
        }
        THREAD_CREATE => create_thread(state, grant, args).await,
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

/// `create threads`: the same thread the Studio new-thread page opens, under the member's own
/// `create` permission on the grant's project. It starts no agent, so work done elsewhere (a
/// branch built locally) gets a thread to push to and review in. The key makes a retry
/// return the same thread.
async fn create_thread(state: &AppState, grant: &Grant, args: &Value) -> AppResult<Value> {
    let key = args["operationId"].as_str().unwrap_or_default();
    let operation = super::tools::change_operation(THREAD_CREATE, grant, key);
    let thread = crate::workspace::create_thread_as(
        state,
        grant.actor_id,
        crate::workspace::CreateThread {
            org_id: grant.org_id,
            project_id: Some(grant.project_id),
            idea: args["idea"].as_str().unwrap_or_default().to_owned(),
            thread_kind: "work".into(),
            parent_thread_ids: Vec::new(),
            operation_id: operation.to_string(),
            attachment_ids: Vec::new(),
        },
    )
    .await?;
    let id = thread["id"].as_str().unwrap_or_default();
    let branch = format!("threads/{id}");
    Ok(json!({
        "threadId": id,
        "title": thread["title"],
        "branch": branch,
        "studioUrl": super::links::thread(state.config.origin(), id),
        "next": format!("No agent works on this thread. Push the work to the branch {branch} of the project's Our Git repository; it then shows as this thread's Source change, which read changes lists for review. To have an agent do the work instead, create discovery with the request."),
    }))
}

async fn require_admin(state: &AppState, grant: &Grant) -> AppResult<()> {
    state
        .authz
        .check(grant.actor_id, grant.org_id, grant.org_id, "manage_org")
        .await
}

/// `create source/project`: an organization admin creates a project, and this connection
/// covers it at once (`agent_access::cover_created`). A project that already has the name is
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
    let existing: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT id,slug FROM projects WHERE org_id=$1 AND name=$2 ORDER BY id LIMIT 1",
    )
    .bind(grant.org_id)
    .bind(name)
    .fetch_optional(&state.pool)
    .await?;
    if let Some((id, slug)) = existing {
        let covered = crate::agent_access::covers(&state.pool, grant.id, id).await?;
        return Ok(project_receipt(state, id, &slug, name, false, covered));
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
        let url = format!("{}/#settings/agents", state.config.origin());
        receipt["addProjectUrl"] = json!(url);
        receipt["note"] = json!(format!(
            "This connection does not cover this project. Only the person can add it to this connection, in Supabuild with their own sign-in. Send them {url}, then read projects."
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
    let summary = format!("{detail} {READ_SOURCE}");
    notify_in_organization(state, member, None, "github", true, &detail, &summary, None).await;
}

/// Whoever approves a code becomes its member's account. Each other active member who
/// linked `linked`'s account is told who linked it too, in every organization they share
/// with `member`, whichever link (personal or install) recorded it. Only through their
/// assistant's events: a member with no connected assistant is not told.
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
    let summary = format!("{detail} {TELL_THE_OWNER}");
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

/// What the agent of a member whose GitHub account another member linked does.
const TELL_THE_OWNER: &str =
    "Tell the person. If they did not approve it, they tell an admin of this instance.";

/// A GitHub step did not finish. A member's own link says so as a link: it connects nothing.
pub(crate) async fn notify_github_failed(
    state: &AppState,
    member: Uuid,
    org: Option<Uuid>,
    personal: bool,
    detail: &str,
    current: Option<&crate::github::device::Notification>,
) {
    let summary = if personal {
        format!("The GitHub account was not linked: {detail}")
    } else {
        summary("github", false, detail)
    };
    notify_in_organization(
        state, member, org, "github", false, detail, &summary, current,
    )
    .await;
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
    let rows: Vec<(String, bool, String, String, Option<String>)> = match sqlx::query_as(
        "SELECT s.id, s.origin='studio', s.url, s.secret, s.auth_header \
         FROM mcp_event_subscriptions s JOIN agent_connections c ON c.id=s.grant_id \
         WHERE c.actor_id=$1 AND c.revoked_at IS NULL \
         AND ($2::uuid IS NULL OR c.org_id=$2) \
         AND (s.origin='studio' OR s.event='setup.updated') \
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
    // One POST per receiver URL; a Studio webhook's rows (one per event) share it.
    let mut receivers: Vec<Receiver> = Vec::new();
    for (id, studio, url, secret, authorization) in rows {
        match receivers.last_mut() {
            Some(last) if last.0 == url => last.1.push(id),
            _ => receivers.push((url, vec![id], studio, secret, authorization)),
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
    let body = json!({
        "eventId": event,
        "name": super::events::SETUP_UPDATED,
        "timestamp": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "data": {
            "step": step,
            "ok": ok,
            "detail": detail,
            "summary": summary,
            "readWith": {"tool": "read", "arguments": {"path": "source"}},
        }
    })
    .to_string();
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
        Delivery::Failed(failure) => Some(format!(
            "Not delivered after retries. {}",
            failure.describe()
        )),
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

const READ_SOURCE: &str = "Read source for anything still missing.";

/// What the agent tells the person: the outcome in their words, not the step's code name.
fn summary(step: &str, ok: bool, detail: &str) -> String {
    let what = match step {
        "github" => "GitHub",
        "codingSubscription" => "Your coding subscription",
        "repositories" => "The project's repositories",
        other => other,
    };
    match (ok, step) {
        (true, "repositories") => format!("{what} are chosen: {detail}. {READ_SOURCE}"),
        (true, _) => format!("{what} is connected. {READ_SOURCE}"),
        (false, _) => format!("{what} did not connect: {detail}"),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn summary_tells_the_person_the_outcome() {
        assert_eq!(
            super::summary("codingSubscription", true, "connected"),
            "Your coding subscription is connected. Read source for anything still missing."
        );
        assert!(
            super::summary("github", false, "Install the App first.")
                .starts_with("GitHub did not connect: Install")
        );
        assert!(super::summary("repositories", true, "acme/web").contains("acme/web"));
    }
}
