//! A member joins a thread record from a local session (accepted decision "A local session
//! joins an idea's thread and raises a branch it pushed to Our Git as a change on that
//! thread", rule 5.2).
//!
//! Joining needs only `read` on the thread and adds no authority: it lists the member as a
//! participant with role `member` (a role they already hold keeps), and records what the
//! session works on. `workspace_thread_members` only says how the thread lists people; no
//! grant is written, so a member who cannot read the thread cannot join it, and one who can
//! gains nothing beyond what they held.
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde_json::{Map, Value, json};
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

/// The audit action that records a session joining; the newest per member is shown.
const SESSION_EVENT: &str = "local_session";
const REPOSITORY_MAX: usize = 200;
const BRANCH_MAX: usize = 255;
const NOTE_MAX: usize = 4000;
const NO_RECORD: &str = "This thread has no thread record, so it can't be joined. Ask Chief to start the thread, then join it.";

/// The session's own words, checked: an optional repository, branch and note.
pub(crate) fn session(payload: &Value) -> AppResult<Value> {
    let Some(fields) = payload.as_object() else {
        return Err(AppError::Invalid(
            "Provide the session's repository, branch and note as an object.".into(),
        ));
    };
    let mut session = Map::new();
    for (key, value) in fields {
        let max = match key.as_str() {
            "repository" => REPOSITORY_MAX,
            "branch" => BRANCH_MAX,
            "note" => NOTE_MAX,
            _ => {
                return Err(AppError::Invalid(format!(
                    "Remove {key}. A join takes only repository, branch and note."
                )));
            }
        };
        if value.is_null() {
            continue;
        }
        let text = value
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty() && text.len() <= max)
            .ok_or_else(|| {
                AppError::Invalid(format!("Give {key} as text of up to {max} bytes."))
            })?;
        if key != "note" && text.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(AppError::Invalid(format!(
                "Give {key} as one name with no spaces."
            )));
        }
        session.insert(key.clone(), json!(text));
    }
    Ok(Value::Object(session))
}

/// Lists `actor` on the thread as a `member` and records the session, in the command's
/// transaction. The thread's read check has already passed.
pub(crate) async fn join_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    actor: Uuid,
    thread: Uuid,
    operation: &str,
    payload: &Value,
) -> AppResult<()> {
    // The connection a local session joined from, set by the server (`threads.join`), never by
    // the session's own words: the member's own comments reach it while it is live
    // (`thread_conversation::own_comment_sql`).
    let mut words = payload.clone();
    let connection = words
        .as_object_mut()
        .and_then(|fields| fields.remove("connection"))
        .and_then(|value| value.as_str().and_then(|id| Uuid::parse_str(id).ok()));
    let mut data = session(&words)?;
    data["operationId"] = json!(operation);
    if let Some(connection) = connection {
        data["connection"] = json!(connection);
    }
    // A thread resource with no thread record (only made by hand; Chief writes both) has no
    // member list to join: say so, rather than fail on the member list's foreign key.
    let recorded: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM workspace_threads WHERE id=$1)")
            .bind(thread)
            .fetch_one(&mut **tx)
            .await?;
    if !recorded {
        return Err(AppError::Invalid(NO_RECORD.into()));
    }
    // A Closed thread takes no new work: new work starts a new thread that follows from it
    // (decision 3b0dca1d). Joining a Done thread is allowed and reopens it.
    if let Some(reason) = super::lifecycle::closed_as(tx, thread).await? {
        return Err(AppError::Conflict(format!(
            "This thread is closed ({reason}). Start the new work as a new thread that follows from it: ask Chief to open one and name this thread. Its owner or a project admin can reopen it instead."
        )));
    }
    // An owner or reviewer keeps their role: joining never lowers or raises it.
    sqlx::query("INSERT INTO workspace_thread_members(thread_id,user_id,role) VALUES($1,$2,'member') ON CONFLICT(thread_id,user_id) DO NOTHING")
        .bind(thread)
        .bind(actor)
        .execute(&mut **tx)
        .await?;
    let project: Option<Uuid> = sqlx::query_scalar("SELECT project_id FROM resources WHERE id=$1")
        .bind(thread)
        .fetch_one(&mut **tx)
        .await?;
    // Joining follows the thread again, even after an unsubscribe.
    crate::thread_conversation::subscribe(
        tx,
        org,
        thread,
        &[actor],
        crate::thread_conversation::Reason::Joined,
    )
    .await?;
    crate::thread_conversation::record(
        tx,
        crate::thread_conversation::Entry {
            org,
            project,
            thread: Some(thread),
            actor: Some(actor),
            kind: "joined",
            subject: None,
            addressed: Vec::new(),
            body: None,
            data: json!({"repository": data["repository"], "branch": data["branch"]}),
            operation: format!("joined:{thread}:{actor}:{operation}"),
        },
    )
    .await?;
    super::audit(tx, org, actor, thread, SESSION_EVENT, data).await
}

/// "<name> is working on this from a local session on <repository> <branch>", leaving out
/// what the session did not say.
pub(crate) fn record(name: &str, repository: Option<&str>, branch: Option<&str>) -> String {
    let place = [repository, branch]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
    if place.is_empty() {
        format!("{name} is working on this from a local session.")
    } else {
        format!("{name} is working on this from a local session on {place}.")
    }
}

/// The local sessions working on the thread: each member's newest join, newest first.
pub(crate) async fn local_sessions(
    pool: &sqlx::PgPool,
    org: Uuid,
    thread: Uuid,
) -> AppResult<Vec<Value>> {
    let rows = sqlx::query("SELECT * FROM (SELECT DISTINCT ON (e.actor_id) e.actor_id,u.name,e.data,e.created_at FROM audit_events e JOIN users u ON u.id=e.actor_id WHERE e.org_id=$1 AND e.resource_id=$2 AND e.action=$3 ORDER BY e.actor_id,e.id DESC) s ORDER BY s.created_at DESC,s.actor_id")
        .bind(org)
        .bind(thread)
        .bind(SESSION_EVENT)
        .fetch_all(pool)
        .await?;
    Ok(rows
        .iter()
        .map(|row| {
            let name: String = row.get("name");
            let data: Value = row.get("data");
            let repository = data["repository"].as_str();
            let branch = data["branch"].as_str();
            json!({
                "memberId": row.get::<Uuid, _>("actor_id"),
                "name": name,
                "repository": repository,
                "branch": branch,
                "note": data["note"],
                "record": record(&name, repository, branch),
                "at": row.get::<chrono::DateTime<chrono::Utc>, _>("created_at"),
            })
        })
        .collect())
}

/// Who is involved: the thread's members and the local sessions working on it.
pub(crate) async fn involved(state: &AppState, org: Uuid, thread: Uuid) -> AppResult<Value> {
    let members = sqlx::query("SELECT u.id,u.name,m.role FROM workspace_thread_members m JOIN users u ON u.id=m.user_id WHERE m.thread_id=$1 ORDER BY CASE m.role WHEN 'owner' THEN 0 ELSE 1 END,u.name,u.id")
        .bind(thread)
        .fetch_all(&state.pool)
        .await?
        .iter()
        .map(|r| json!({"id":r.get::<Uuid,_>("id"),"name":r.get::<String,_>("name"),"role":r.get::<String,_>("role")}))
        .collect::<Vec<_>>();
    Ok(json!({
        "members": members,
        "localSessions": local_sessions(&state.pool, org, thread).await?,
    }))
}

/// What a join returns: the joining member's role and record, and who is involved.
pub(crate) async fn joined(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    thread: Uuid,
) -> AppResult<Value> {
    let involved = involved(state, org, thread).await?;
    let role = involved["members"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|member| member["id"] == json!(actor))
        .map(|member| member["role"].clone())
        .unwrap_or(Value::Null);
    let record = involved["localSessions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|session| session["memberId"] == json!(actor))
        .map(|session| session["record"].clone())
        .unwrap_or(Value::Null);
    Ok(json!({"threadId":thread,"joined":true,"role":role,"record":record,"involved":involved}))
}

/// Marks a record thread finished: the session says its work is done. The thread reads Done once no
/// change on it is open (`team_work::outside_attention`); a later `joined` entry reopens it.
pub(crate) async fn finish_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    actor: Uuid,
    thread: Uuid,
    operation: &str,
    more_coming: Option<&str>,
) -> AppResult<()> {
    let reason = more_coming.map(str::trim).filter(|r| !r.is_empty());
    if more_coming.is_some() && reason.is_none() {
        return Err(AppError::Invalid(
            "Say what is still coming in reason, or leave it out when the work is done.".into(),
        ));
    }
    if reason.is_some_and(|r| r.chars().count() > 500) {
        return Err(AppError::Invalid(
            "Write the reason in 500 characters or fewer.".into(),
        ));
    }
    // The newest close-out is the one that counts (`team_work/status.rs`).
    sqlx::query("INSERT INTO thread_closeouts(thread_id,kind,reason) VALUES($1,$2,$3) ON CONFLICT (thread_id) DO UPDATE SET kind=EXCLUDED.kind,reason=EXCLUDED.reason,set_at=now()")
        .bind(thread)
        .bind(if reason.is_some() { "more_coming" } else { "done" })
        .bind(reason)
        .execute(&mut **tx)
        .await?;
    let project: Option<Uuid> = sqlx::query_scalar("SELECT project_id FROM resources WHERE id=$1")
        .bind(thread)
        .fetch_one(&mut **tx)
        .await?;
    crate::thread_conversation::record(
        tx,
        crate::thread_conversation::Entry {
            org,
            project,
            thread: Some(thread),
            actor: Some(actor),
            kind: "outcome",
            subject: None,
            addressed: Vec::new(),
            body: None,
            data: match reason {
                Some(reason) => json!({"state": "more_coming", "reason": reason}),
                None => json!({"state": "finished"}),
            },
            operation: format!("finished:{thread}:{actor}:{operation}"),
        },
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_record_names_what_the_session_said() {
        assert_eq!(
            record("Ada", Some("oss-system"), Some("ada/checkout")),
            "Ada is working on this from a local session on oss-system ada/checkout."
        );
        assert_eq!(
            record("Ada", None, Some("ada/checkout")),
            "Ada is working on this from a local session on ada/checkout."
        );
        assert_eq!(
            record("Ada", None, None),
            "Ada is working on this from a local session."
        );
    }

    #[test]
    fn a_session_takes_only_its_three_fields() {
        let got = session(
            &json!({"repository":" oss-system ","branch":"ada/x","note":"Fix the cart.","extra":null}),
        );
        assert!(got.is_err(), "an unknown field is refused even when null");
        let got =
            session(&json!({"repository":" oss-system ","branch":"ada/x","note":"Fix the cart."}))
                .unwrap();
        assert_eq!(
            got,
            json!({"repository":"oss-system","branch":"ada/x","note":"Fix the cart."})
        );
        assert_eq!(session(&json!({})).unwrap(), json!({}));
        assert_eq!(session(&json!({"note":null})).unwrap(), json!({}));
        assert!(session(&json!({"branch":"two words"})).is_err());
        assert!(session(&json!({"branch":""})).is_err());
        assert!(session(&json!({"branch":"x".repeat(256)})).is_err());
        assert!(session(&json!({"note":"y".repeat(4001)})).is_err());
        assert!(session(&json!("text")).is_err());
    }

    #[test]
    fn a_length_limit_counts_bytes_and_says_so() {
        assert!(session(&json!({"repository":"é".repeat(100)})).is_ok());
        match session(&json!({"repository":"é".repeat(101)})) {
            Err(AppError::Invalid(message)) => {
                assert_eq!(message, "Give repository as text of up to 200 bytes.")
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
    }
}
