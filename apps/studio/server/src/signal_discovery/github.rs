//! One committed discovery job per delivery. A retry after an uncertain
//! Signals response uses the original Thread, summary and idempotency key.
pub(crate) mod rules;
pub(super) use rules::{read, save};

use crate::{
    AppState,
    error::{AppError, AppResult},
    integrations::clients::{Clients, signals_scope::GithubWriter},
    thread_conversation::{self, Entry},
    workspace,
};
use rules::Route;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

const CI_LIMIT: i64 = 10;
const DELIVERY_LIMIT: i64 = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Event {
    #[serde(rename = "issues")]
    Issue,
    #[serde(rename = "issue_comment")]
    Comment,
    #[serde(rename = "pull_request")]
    Pull,
    #[serde(rename = "pull_request_review")]
    Review,
    #[serde(rename = "check_run")]
    Check,
    #[serde(rename = "workflow_run")]
    Workflow,
}

impl Event {
    pub(crate) fn parse(kind: &str, action: &str) -> Option<Self> {
        match (kind, action) {
            ("issues", "opened") => Some(Self::Issue),
            ("issue_comment", "created") => Some(Self::Comment),
            (
                "pull_request",
                "opened" | "edited" | "synchronize" | "reopened" | "ready_for_review",
            ) => Some(Self::Pull),
            ("pull_request_review", "submitted") => Some(Self::Review),
            ("check_run", "completed") => Some(Self::Check),
            ("workflow_run", "completed") => Some(Self::Workflow),
            _ => None,
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Issue => "Issue",
            Self::Comment => "Comment",
            Self::Pull => "Pull request",
            Self::Review => "Review",
            Self::Check => "Failed check",
            Self::Workflow => "Failed workflow",
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Failure {
    pub check: String,
    pub conclusion: String,
    pub head_sha: String,
    pub run_url: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Details {
    pub title: String,
    pub author: String,
    pub state: String,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ci: Option<Failure>,
    #[serde(default, skip_serializing)]
    pub bug: bool,
}

pub(crate) struct Delivery {
    pub event: Event,
    pub installation: i64,
    pub repository: i64,
    pub number: Option<u64>,
    pub id: String,
    pub details: Details,
}

impl Delivery {
    fn subject(&self) -> String {
        match (self.number, &self.details.ci) {
            (Some(n), _) => n.to_string(),
            (None, Some(ci)) => format!("commit-{}", ci.head_sha),
            _ => unreachable!("only a CI failure can have no number"),
        }
    }

    fn key(&self, project: Uuid) -> String {
        use sha2::{Digest, Sha256};
        let identity = format!(
            "{}:{}:{:?}:{}",
            self.repository,
            self.subject(),
            self.event,
            self.id
        );
        format!("github:{project}:{}", hex::encode(Sha256::digest(identity)))
    }

    fn summary(&self, name: &str) -> (String, String) {
        let item = self
            .number
            .map_or_else(|| name.to_owned(), |n| format!("{name}#{n}"));
        let details = &self.details;
        let title = format!("{} · {item} · {}", self.event.description(), details.title);
        let mut summary = format!(
            "{title}\n{} · {}\n{}",
            details.author, details.state, details.url
        );
        if let Some(ci) = &details.ci {
            summary.push_str(&format!("\nCommit {}", ci.head_sha));
        }
        (title, summary)
    }
}

async fn writer(state: &AppState, org: Uuid, project: Uuid) -> AppResult<GithubWriter> {
    let (tenant, backend) = super::worker::project_binding(state, org, project).await?;
    Clients::configured(org)?
        .within_signals_project(project)
        .github_writer(&backend, &tenant)
}

pub(crate) async fn receive(state: &AppState, delivery: &Delivery) -> AppResult<()> {
    let mut result = Ok(());
    for (org, project) in
        rules::targets(&state.pool, delivery.repository, delivery.installation).await?
    {
        match route(state, org, project, delivery).await {
            Ok(()) | Err(AppError::NotFound | AppError::Forbidden) => {}
            Err(error) => result = Err(error),
        }
    }
    result
}

async fn existing(
    conn: &mut PgConnection,
    project: Uuid,
    delivery: &Delivery,
) -> AppResult<Option<Uuid>> {
    if let Some(number) = delivery.number {
        let change = sqlx::query_scalar("SELECT thread_id FROM thread_external_changes
            WHERE project_id=$1 AND provider='github' AND external_repository_id=$2 AND external_change_id=$3")
            .bind(project).bind(delivery.repository.to_string()).bind(number.to_string())
            .fetch_optional(&mut *conn).await?;
        if change.is_some() {
            return Ok(change);
        }
    }
    Ok(sqlx::query_scalar(
        "SELECT github_thread_id FROM signals_discovery_jobs
        WHERE project_id=$1 AND kind='github' AND github_repository_id=$2
        AND github_subject=$3 AND github_thread_id IS NOT NULL ORDER BY created_at DESC LIMIT 1",
    )
    .bind(project)
    .bind(delivery.repository)
    .bind(delivery.subject())
    .fetch_optional(conn)
    .await?)
}

async fn route(state: &AppState, org: Uuid, project: Uuid, delivery: &Delivery) -> AppResult<()> {
    let writer = writer(state, org, project).await?;
    let key = delivery.key(project);
    let mut tx = state.pool.begin().await?;
    // Serialize the first delivery, follow-ups, burst count and manager edits
    // across Studio replicas. No network request holds this project lock.
    let rules = rules::locked(&mut tx, org, project).await?;
    let Some(rule) = rules.get(&delivery.repository.to_string()) else {
        return Ok(());
    };
    let route = rule.route(delivery.event, delivery.details.bug);
    if route == Route::Off || rule.installation != delivery.installation {
        return Ok(());
    }
    let Some((name, installation)) =
        rules::selected(&mut tx, org, project, delivery.repository).await?
    else {
        return Ok(());
    };
    if installation != delivery.installation {
        return Ok(());
    }
    let actor = rule.actor;
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM users u JOIN memberships m ON m.user_id=u.id
        WHERE u.id=$1 AND m.org_id=$2 AND m.active AND u.active)",
    )
    .bind(actor)
    .bind(org)
    .fetch_one(&mut *tx)
    .await?;
    if !active {
        return Ok(());
    }
    state
        .authz
        .check_in_tx(&mut tx, actor, org, project, "manage_access")
        .await?;
    let saved: Option<(Uuid, bool)> = sqlx::query_as(
        "SELECT id,dispatched_at IS NOT NULL FROM signals_discovery_jobs
        WHERE project_id=$1 AND source_key=$2 AND kind='github'",
    )
    .bind(project)
    .bind(&key)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((id, sent)) = saved {
        tx.commit().await?;
        return if sent {
            Ok(())
        } else {
            send(state, &writer, id).await
        };
    }
    let (count, failures): (i64, i64) = sqlx::query_as("SELECT count(*),count(*) FILTER (WHERE reference ? 'ci')
        FROM signals_discovery_jobs WHERE project_id=$1 AND kind='github' AND github_repository_id=$2
        AND created_at>statement_timestamp()-interval '1 minute'")
        .bind(project).bind(delivery.repository).fetch_one(&mut *tx).await?;
    if count >= DELIVERY_LIMIT || (delivery.details.ci.is_some() && failures >= CI_LIMIT) {
        return Ok(());
    }
    let (title, summary) = delivery.summary(&name);
    let id = Uuid::new_v4();
    let thread = match existing(&mut tx, project, delivery).await? {
        Some(thread) => {
            state
                .authz
                .check_in_tx(&mut tx, actor, org, thread, "comment")
                .await?;
            thread_conversation::record(
                &mut tx,
                Entry {
                    org,
                    project: Some(project),
                    thread: Some(thread),
                    actor: Some(actor),
                    kind: "comment",
                    subject: None,
                    addressed: vec![],
                    body: Some(&summary),
                    data: json!({"via":"github"}),
                    operation: key.clone(),
                },
            )
            .await?;
            thread
        }
        None if route == Route::Push => return Ok(()),
        None => {
            workspace::create_thread_in_tx(
                state,
                &mut tx,
                actor,
                workspace::CreateThread {
                    org_id: org,
                    project_id: Some(project),
                    idea: summary.clone(),
                    operation_id: format!("signals-thread:{id}"),
                    attachment_ids: vec![],
                },
                Some(project),
                None,
            )
            .await?
        }
    };
    let mut reference = json!(delivery.details);
    reference["repo"] = json!(name);
    reference["number"] = json!(delivery.number);
    reference["event"] = json!(delivery.event);
    sqlx::query(
        "INSERT INTO signals_discovery_jobs
        (id,org_id,project_id,source_key,kind,title,summary,reference,state,start_actor_id,
         github_thread_id,github_repository_id,github_subject)
        VALUES($1,$2,$3,$4,'github',$5,$6,$7,'started',$8,$9,$10,$11)",
    )
    .bind(id)
    .bind(org)
    .bind(project)
    .bind(key)
    .bind(title)
    .bind(summary)
    .bind(reference)
    .bind(actor)
    .bind(thread)
    .bind(delivery.repository)
    .bind(delivery.subject())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    send(state, &writer, id).await
}

async fn send(state: &AppState, writer: &GithubWriter, id: Uuid) -> AppResult<()> {
    // Concurrent redeliveries wait only on their own row. A lost response
    // leaves it unsent, so a redelivery repeats the exact same request.
    let mut tx = state.pool.begin().await?;
    let row: Option<(String, Uuid, String)> = sqlx::query_as(
        "SELECT source_key,github_thread_id,summary FROM signals_discovery_jobs
         WHERE id=$1 AND kind='github' AND dispatched_at IS NULL AND github_thread_id IS NOT NULL FOR UPDATE")
        .bind(id).fetch_optional(&mut *tx).await?;
    if let Some((key, thread, summary)) = row {
        writer
            .create(&key, thread, &summary)
            .await
            .map_err(|error| match error {
                // An upstream refusal is a delivery failure. Only a local scope
                // or membership refusal should turn the webhook into a no-op.
                AppError::Forbidden | AppError::NotFound => AppError::Unavailable(
                    "Signals refused the GitHub finding. Check the project's service grant.".into(),
                ),
                other => other,
            })?;
        sqlx::query("UPDATE signals_discovery_jobs SET dispatched_at=now() WHERE id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}
