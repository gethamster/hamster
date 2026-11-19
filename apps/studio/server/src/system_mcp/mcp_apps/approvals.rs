//! A thread card's one-time approvals. `submit_change` and `approve_change` act with the
//! person's own Git access, and `ask_for_changes` sends a message Studio records as theirs.
//! These card tools stay the card's own: hosts hide them from the model, and a host that
//! leaked one would let the model press the person's button, or speak for the person. So
//! `show_thread` mints an
//! approval for each change action its person may take, bound to them, the project, the
//! change and its head (a finished thread, for asking), and hands it to the card alone, in
//! widget-only `_meta`
//! (`APPROVAL_META`). The action needs it: it expires after `LIFETIME`, and its first
//! operation spends it, so only a replay of that operation passes again.
//!
//! This guards the card tools only. The path routes `update changes/<changeId>/submission`,
//! `/approval` and `/rejection` (`tools/route.rs`) are model-callable on every connection
//! and take no approval: an agent holding a member's grant submits, approves and rejects
//! with that member's own Git permissions.
use super::ChangeAction;
use crate::{
    agent_access::Grant,
    error::{AppError, AppResult},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

/// The widget-only result `_meta` key of a thread card's approvals: the approval for each
/// change action the person may take, keyed by its tool's name.
pub const APPROVAL_META: &str = "supabuild/approval";
/// How long a card's approval lasts. A card left open longer is refused once, re-reads, and
/// offers the action again with a new one.
const LIFETIME_SECS: f64 = 15.0 * 60.0;
/// The refusal of an approval that only ran out of time, which the card words as such.
pub const EXPIRED: &str = "This card's approval expired.";

fn hash(approval: &str) -> Vec<u8> {
    Sha256::digest(approval.as_bytes()).to_vec()
}

/// A new approval for `action` on `change_id` at `head_sha`, for the grant's person in its
/// project. Approvals expired a day ago are pruned as it's made; until then, one still reads
/// as expired rather than unknown.
pub async fn mint(
    pool: &PgPool,
    grant: &Grant,
    action: ChangeAction,
    change_id: &str,
    head_sha: &str,
) -> AppResult<String> {
    let mut value = [0_u8; 32];
    getrandom::fill(&mut value).map_err(|error| anyhow::anyhow!("approval randomness: {error}"))?;
    let approval = URL_SAFE_NO_PAD.encode(value);
    sqlx::query("DELETE FROM mcp_card_approvals WHERE expires_at < now()-interval '1 day'")
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO mcp_card_approvals(approval_hash,actor_id,project_id,action,change_id,head_sha,expires_at) VALUES($1,$2,$3,$4,$5,$6,now()+make_interval(secs=>$7))")
        .bind(hash(&approval))
        .bind(grant.actor_id)
        .bind(grant.project_id)
        .bind(action.name())
        .bind(change_id)
        .bind(head_sha)
        .bind(LIFETIME_SECS)
        .execute(pool)
        .await?;
    Ok(approval)
}

/// Spends `approval` on `operation`: it must be the grant's person's, in its project, for this
/// action, change and head, unexpired, and unspent or spent on this same operation. Otherwise
/// the action is refused as a conflict, and the card re-reads, which mints a new one: as
/// `EXPIRED` when the approval only ran out of time, so the card says so.
pub async fn spend(
    pool: &PgPool,
    grant: &Grant,
    action: ChangeAction,
    change_id: &str,
    head_sha: &str,
    operation: Uuid,
    approval: &str,
) -> AppResult<()> {
    let fits = "approval_hash=$1 AND actor_id=$2 AND project_id=$3 AND action=$4 AND change_id=$5 AND head_sha=$6 AND (operation_id IS NULL OR operation_id=$7)";
    let spent = sqlx::query(&format!(
        "UPDATE mcp_card_approvals SET operation_id=$7 WHERE {fits} AND expires_at>now()"
    ))
    .bind(hash(approval))
    .bind(grant.actor_id)
    .bind(grant.project_id)
    .bind(action.name())
    .bind(change_id)
    .bind(head_sha)
    .bind(operation)
    .execute(pool)
    .await?;
    if spent.rows_affected() == 1 {
        return Ok(());
    }
    let expired: Option<i32> =
        sqlx::query_scalar(&format!("SELECT 1 FROM mcp_card_approvals WHERE {fits}"))
            .bind(hash(approval))
            .bind(grant.actor_id)
            .bind(grant.project_id)
            .bind(action.name())
            .bind(change_id)
            .bind(head_sha)
            .bind(operation)
            .fetch_optional(pool)
            .await?;
    Err(AppError::Conflict(
        if expired.is_some() {
            EXPIRED
        } else {
            "This card's approval is spent or for another change. Review the change again."
        }
        .into(),
    ))
}

/// The approval binding of a finished thread's `ask_for_changes`: the thread itself, at no
/// commit, since asking moves no Git.
pub fn ask_binding(thread: &str) -> String {
    format!("thread:{thread}")
}

/// A thread card's approvals, added to its widget-only `_meta` under each tool's name: for
/// the change's step the card offers its person, as the card picks it (`changeStep`):
/// submitting an available change they may review, or approving a pending one they may
/// approve; and for a finished thread, asking it for changes (`ask_for_changes`). None for any
/// other card, or when one can't be made: the card then offers the change's Studio page
/// instead of the step (`changeAct`), and the next read of the card tries again.
pub async fn for_card(pool: &PgPool, grant: &Grant, result: &mut Value) {
    if !result["_meta"].is_object() {
        return;
    }
    let status = &result["structuredContent"];
    let change = &status["sourceChange"];
    let step = match (
        change["state"].as_str(),
        change["canReview"] == true,
        change["canApprove"] == true,
    ) {
        (Some("available"), true, _) => Some(ChangeAction::Submit),
        (Some("pending"), _, true) => Some(ChangeAction::Approve),
        _ => None,
    };
    let mut wanted: Vec<(ChangeAction, String, String)> = Vec::new();
    if let (Some(action), Some(change_id), Some(head_sha)) =
        (step, change["id"].as_str(), change["headSha"].as_str())
    {
        wanted.push((action, change_id.to_owned(), head_sha.to_owned()));
    }
    if status["state"] == "completed"
        && let Some(thread) = status["threadId"].as_str()
    {
        wanted.push((
            ChangeAction::AskForChanges,
            ask_binding(thread),
            String::new(),
        ));
    }
    let mut approvals = serde_json::Map::new();
    for (action, change_id, head_sha) in wanted {
        match mint(pool, grant, action, &change_id, &head_sha).await {
            Ok(approval) => {
                approvals.insert(action.name().into(), approval.into());
            }
            Err(error) => {
                tracing::warn!(
                    ?error,
                    change_id,
                    "System MCP could not mint a card approval"
                );
            }
        }
    }
    if !approvals.is_empty() {
        result["_meta"][APPROVAL_META] = Value::Object(approvals);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(actor: Uuid, project: Uuid) -> Grant {
        Grant {
            id: Uuid::new_v4(),
            actor_id: actor,
            org_id: Uuid::new_v4(),
            project_id: project,
            client_id: "other".into(),
        }
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_a_card_approval_is_one_operation_by_its_person() -> anyhow::Result<()> {
        studio_db::test_util::isolated("mcp_card_approvals", approvals).await
    }

    async fn approvals(pool: PgPool) -> anyhow::Result<()> {
        let (actor, project) = (Uuid::new_v4(), Uuid::new_v4());
        let person = grant(actor, project);
        let (change, head) = (
            "submission:7c1f8e1e-0b5e-4f4e-9b1a-0e6c2f9d8a11",
            "a".repeat(40),
        );
        let approve = ChangeAction::Approve;
        let refused = |outcome: AppResult<()>| matches!(outcome, Err(crate::error::AppError::Conflict(message)) if message != EXPIRED);
        let expired = |outcome: AppResult<()>| matches!(outcome, Err(crate::error::AppError::Conflict(message)) if message == EXPIRED);
        let approval = mint(&pool, &person, approve, change, &head).await?;
        let operation = Uuid::new_v4();

        // Wrong: made up, another person's, another project's, another action's, change's or
        // head's.
        let spend_as = |grant: &Grant, action, change: &str, head: &str, approval: &str| {
            let (pool, grant) = (pool.clone(), grant.clone());
            let (change, head, approval) =
                (change.to_owned(), head.to_owned(), approval.to_owned());
            async move { spend(&pool, &grant, action, &change, &head, operation, &approval).await }
        };
        assert!(refused(
            spend_as(&person, approve, change, &head, "made-up").await
        ));
        assert!(refused(
            spend_as(
                &grant(Uuid::new_v4(), project),
                approve,
                change,
                &head,
                &approval
            )
            .await
        ));
        assert!(refused(
            spend_as(
                &grant(actor, Uuid::new_v4()),
                approve,
                change,
                &head,
                &approval
            )
            .await
        ));
        assert!(refused(
            spend_as(&person, ChangeAction::Submit, change, &head, &approval).await
        ));
        assert!(refused(
            spend_as(
                &person,
                approve,
                "thread:7c1f8e1e-0b5e-4f4e-9b1a-0e6c2f9d8a11",
                &head,
                &approval
            )
            .await
        ));
        assert!(refused(
            spend_as(&person, approve, change, &"b".repeat(40), &approval).await
        ));

        // Valid: its person spends it on an operation, and may replay that operation.
        spend_as(&person, approve, change, &head, &approval).await?;
        spend_as(&person, approve, change, &head, &approval).await?;
        // Reused: another operation can't spend it.
        assert!(refused(
            spend(
                &pool,
                &person,
                approve,
                change,
                &head,
                Uuid::new_v4(),
                &approval
            )
            .await
        ));

        // Expired: refused as expired, even unspent, but only to its own person and binding.
        let stale = mint(&pool, &person, approve, change, &head).await?;
        let age = |stale: &str, interval: &'static str| {
            let (pool, stale) = (pool.clone(), hash(stale));
            async move {
                sqlx::query(&format!("UPDATE mcp_card_approvals SET expires_at=now()-interval '{interval}' WHERE approval_hash=$1"))
                    .bind(stale)
                    .execute(&pool)
                    .await
            }
        };
        age(&stale, "1 second").await?;
        assert!(expired(
            spend(
                &pool,
                &person,
                approve,
                change,
                &head,
                Uuid::new_v4(),
                &stale
            )
            .await
        ));
        assert!(refused(
            spend(
                &pool,
                &grant(Uuid::new_v4(), project),
                approve,
                change,
                &head,
                Uuid::new_v4(),
                &stale
            )
            .await
        ));

        // Only the hash is kept, and approvals expired a day ago are pruned as new ones are made.
        let kept: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM mcp_card_approvals WHERE approval_hash=$1 OR approval_hash=$2",
        )
        .bind(approval.as_bytes())
        .bind(stale.as_bytes())
        .fetch_one(&pool)
        .await?;
        assert_eq!(kept, 0);
        let count = |stale: &str| {
            let (pool, stale) = (pool.clone(), hash(stale));
            async move {
                sqlx::query_scalar::<_, i64>(
                    "SELECT count(*) FROM mcp_card_approvals WHERE approval_hash=$1",
                )
                .bind(stale)
                .fetch_one(&pool)
                .await
            }
        };
        mint(&pool, &person, approve, change, &head).await?;
        assert_eq!(
            count(&stale).await?,
            1,
            "recently expired: kept to read as expired"
        );
        age(&stale, "2 days").await?;
        mint(&pool, &person, approve, change, &head).await?;
        assert_eq!(count(&stale).await?, 0);
        Ok(())
    }
}
