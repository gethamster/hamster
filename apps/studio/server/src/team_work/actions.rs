//! The Threads list's two writes: Nudge, and a member's own status.
//!
//! Nudge: a member's short prompt to the person a thread waits on, from the Threads list.
//!
//! One per sender, recipient and thread in 24 hours; a second answers `alreadySent`. The nudge is
//! stored with the thread (`thread_nudges`) and is a `nudge` entry on its conversation addressed
//! to the recipient, so it reaches them as every other entry does (`thread.activity`, or Slack when
//! they chose it).
use super::*;
use crate::auth::CurrentUser;
use axum::{
    Json, Router,
    extract::{Path, State},
    routing::{post, put},
};

const NOTE_MAX: usize = 500;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/threads/{id}/nudge", post(nudge))
        .route("/api/v1/threads/{id}/status", put(set_status))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Input {
    recipient_id: Uuid,
    note: Option<String>,
}

async fn nudge(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(thread): Path<Uuid>,
    Json(input): Json<Input>,
) -> AppResult<Json<Value>> {
    let sent = send(&state, user.user_id, thread, input.recipient_id, input.note).await?;
    Ok(Json(
        json!({"alreadySent": !sent, "recipientId": input.recipient_id}),
    ))
}

/// Records `sender`'s nudge of `recipient` about `thread`: true when sent, false when the sender
/// already nudged that person about it in the last 24 hours.
pub(crate) async fn send(
    state: &AppState,
    sender: Uuid,
    thread: Uuid,
    recipient: Uuid,
    note: Option<String>,
) -> AppResult<bool> {
    let org: Uuid =
        sqlx::query_scalar("SELECT org_id FROM resources WHERE id=$1 AND kind='thread'")
            .bind(thread)
            .fetch_optional(&state.pool)
            .await?
            .ok_or(AppError::NotFound)?;
    state.authz.check(sender, org, thread, "read").await?;
    if recipient == sender {
        return Err(AppError::Invalid("You cannot nudge yourself.".into()));
    }
    // The person nudged must be able to read the thread, or the nudge would disclose it.
    state
        .authz
        .check(recipient, org, thread, "read")
        .await
        .map_err(|_| {
            AppError::Invalid(
                "That person cannot read this thread, so they cannot be nudged.".into(),
            )
        })?;
    let note = note.map(|n| n.trim().to_owned()).filter(|n| !n.is_empty());
    if note.as_ref().is_some_and(|n| n.chars().count() > NOTE_MAX) {
        return Err(AppError::Invalid(format!(
            "Write the note in {NOTE_MAX} characters or fewer."
        )));
    }
    let mut tx = state.pool.begin().await?;
    let sent: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO thread_nudges(thread_id,sender_id,recipient_id,note) SELECT $1,$2,$3,$4 \
         WHERE NOT EXISTS(SELECT 1 FROM thread_nudges WHERE thread_id=$1 AND sender_id=$2 AND recipient_id=$3 AND created_at>now()-interval '24 hours') RETURNING id",
    )
    .bind(thread)
    .bind(sender)
    .bind(recipient)
    .bind(&note)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(nudge) = sent else {
        return Ok(false);
    };
    let project: Option<Uuid> = sqlx::query_scalar("SELECT project_id FROM resources WHERE id=$1")
        .bind(thread)
        .fetch_one(&mut *tx)
        .await?;
    crate::thread_conversation::record(
        &mut tx,
        crate::thread_conversation::Entry {
            org,
            project,
            thread: Some(thread),
            actor: Some(sender),
            kind: "nudge",
            subject: None,
            addressed: vec![recipient],
            body: note.as_deref(),
            data: json!({}),
            operation: format!("nudge:{nudge}"),
        },
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusInput {
    /// `done`, `in_progress`, `idle` or `stopped`; none clears the member's word.
    status: Option<String>,
}

/// A member's own status for a thread. It holds until the thread sees new activity (the status
/// then reads from the thread again) or a member clears it. Needs `comment` on the thread, as
/// marking a record thread finished does.
async fn set_status(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(thread): Path<Uuid>,
    Json(input): Json<StatusInput>,
) -> AppResult<Json<Value>> {
    set(&state, user.user_id, thread, input.status.as_deref()).await?;
    Ok(Json(json!({"threadId": thread, "status": input.status})))
}

pub(crate) async fn set(
    state: &AppState,
    member: Uuid,
    thread: Uuid,
    status: Option<&str>,
) -> AppResult<()> {
    if status.is_some_and(|s| !["done", "in_progress", "idle", "stopped"].contains(&s)) {
        return Err(AppError::Invalid(
            "Choose done, in_progress, idle or stopped, or clear the status.".into(),
        ));
    }
    let org: Uuid =
        sqlx::query_scalar("SELECT org_id FROM resources WHERE id=$1 AND kind='thread'")
            .bind(thread)
            .fetch_optional(&state.pool)
            .await?
            .ok_or(AppError::NotFound)?;
    state.authz.check(member, org, thread, "comment").await?;
    match status {
        Some(status) => {
            sqlx::query("INSERT INTO thread_status_overrides(thread_id,status,set_by) VALUES($1,$2,$3) ON CONFLICT (thread_id) DO UPDATE SET status=EXCLUDED.status,set_by=EXCLUDED.set_by,set_at=now()")
                .bind(thread).bind(status).bind(member).execute(&state.pool).await?;
        }
        None => {
            sqlx::query("DELETE FROM thread_status_overrides WHERE thread_id=$1")
                .bind(thread)
                .execute(&state.pool)
                .await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod smoke {
    use super::*;
    use std::sync::Arc;

    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real policy"]
    async fn postgres_a_nudge_goes_once_a_day_to_a_member_who_can_read_the_thread()
    -> anyhow::Result<()> {
        let scratch = studio_db::test_util::TestSchema::create("thread_nudge", 8).await?;
        let pool = scratch.pool();
        let result = exercise(pool.clone()).await;
        scratch.drop().await?;
        result
    }

    async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        studio_db::migrate(&pool).await?;
        let state = AppState {
            pool: pool.clone(),
            authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
            config: Arc::new(crate::config::Config {
                local_auth: Default::default(),
                federation: Default::default(),
                bind: "127.0.0.1:0".parse()?,
                database_url: String::new(),
                public_origin: "http://localhost".into(),
                web_dir: "web/dist".into(),
                google_client_id: None,
                google_client_secret: None,
                bootstrap_subject: None,
                installation: "thread-nudge-smoke".into(),
                smoke_token: Some("synthetic-isolated-token".into()),
                local_container: false,
                agent_oauth_clients: vec![],
                harness_service_secret: None,
            }),
        };
        let (sender, other, outsider, project, thread) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Sender'),($2,'Other'),($3,'Outsider')")
            .bind(sender)
            .bind(other)
            .bind(outsider)
            .execute(&mut *tx)
            .await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, sender).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(org)
            .bind(other)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'P','p')")
            .bind(project)
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)").bind(project).bind(org).bind(sender).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,private,creator_id) VALUES($1,$2,$3,$3,'thread',false,$4)").bind(thread).bind(org).bind(project).bind(sender).execute(&mut *tx).await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, thread, sender)
            .await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, thread, other)
            .await?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'T','B')")
            .bind(thread)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        let note = || Some("  Any update?  ".to_owned());
        assert!(send(&state, sender, thread, other, note()).await?);
        // A second nudge of the same person on the same day sends nothing.
        assert!(!send(&state, sender, thread, other, None).await?);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM thread_nudges")
                .fetch_one(&pool)
                .await?,
            1
        );
        assert_eq!(
            sqlx::query_scalar::<_, Option<String>>("SELECT note FROM thread_nudges")
                .fetch_one(&pool)
                .await?
                .as_deref(),
            Some("Any update?")
        );
        // After a day it may go again.
        sqlx::query("UPDATE thread_nudges SET created_at=now()-interval '25 hours'")
            .execute(&pool)
            .await?;
        assert!(send(&state, sender, thread, other, None).await?);
        // Each nudge sent is one entry on the thread's conversation, addressed to the person
        // nudged, with the note as its body; the nudge refused by the day's limit made none.
        let entries: Vec<(Option<Uuid>, Vec<Uuid>, Option<String>)> = sqlx::query_as(
            "SELECT actor_id,addressed,body FROM thread_activity WHERE thread_id=$1 AND kind='nudge' ORDER BY created_at,id",
        )
        .bind(thread)
        .fetch_all(&pool)
        .await?;
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries[0],
            (Some(sender), vec![other], Some("Any update?".to_owned()))
        );
        // An idle notice is one entry addressed to the creator, and a retry makes no second.
        let idle = super::super::idle::Candidate {
            id: thread,
            creator: sender,
            org_id: org,
            project_id: Some(project),
            last: chrono::Utc::now(),
        };
        super::super::idle::tell(&state, &idle).await?;
        super::super::idle::tell(&state, &idle).await?;
        let told: Vec<Vec<Uuid>> = sqlx::query_scalar(
            "SELECT addressed FROM thread_activity WHERE thread_id=$1 AND kind='idle'",
        )
        .bind(thread)
        .fetch_all(&pool)
        .await?;
        assert_eq!(told, vec![vec![sender]]);
        // A proposal that names nobody waits on the thread's owner and participants.
        let mut conn = pool.acquire().await?;
        let waiting =
            crate::knowledge_files::waiting_on(&mut conn, Some(thread), &[], &json!([])).await?;
        let mut members: Vec<Uuid> = waiting["members"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["memberId"].as_str().unwrap().parse().unwrap())
            .collect();
        members.sort_unstable();
        let mut expected = vec![sender, other];
        expected.sort_unstable();
        assert_eq!(members, expected);
        // Not yourself, and not a person who cannot read the thread.
        assert!(send(&state, sender, thread, sender, None).await.is_err());
        assert!(send(&state, sender, thread, outsider, None).await.is_err());
        assert!(
            send(&state, sender, thread, other, Some("x".repeat(501)))
                .await
                .is_err()
        );
        Ok(())
    }
}
