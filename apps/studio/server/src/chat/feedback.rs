//! Native Slack `feedback_buttons` (`context_actions`) for Chief replies and ambient notes.
//!
//! Thumbs-up / thumbs-down clicks on Chief answers flow into the existing `mcp_feedback` path
//! (`system_mcp::feedback::record_slack_answer_feedback`) under the clicking member's live
//! project `Grant`. Clicks on ambient channel notes record `helpful` / `not_helpful` labels in
//! `chat_decision_labels` (`ambient::offer::record_calibration_label`). All checks fail closed:
//! unlinked users or members without read access to the answer's project never record feedback
//! and never learn anything about private records.

use super::{
    Install,
    worker::{FlexpaneGrant, flexpane_grant_for_project},
};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

/// Slack `action_id` for `feedback_buttons` on a Chief answer.
pub(crate) const CHIEF_FEEDBACK_ACTION_ID: &str = "chief_feedback";
/// Slack `action_id` for `feedback_buttons` on an ambient channel note.
pub(crate) const AMBIENT_FEEDBACK_ACTION_ID: &str = "ambient_feedback";

/// Positive or negative vote from a Slack `feedback_buttons` click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FeedbackVote {
    Up,
    Down,
}

impl FeedbackVote {
    #[must_use]
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
        }
    }

    #[must_use]
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        match raw {
            "up" => Some(Self::Up),
            "down" => Some(Self::Down),
            _ => None,
        }
    }
}

/// What a `feedback_buttons` block rates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FeedbackTarget {
    /// A completed Chief answer (`agent_conversations.id`).
    ChiefAnswer(Uuid),
    /// A posted ambient channel citation note (`chat_decisions.id`).
    AmbientDecision(Uuid),
}

impl FeedbackTarget {
    #[must_use]
    pub(crate) fn action_id(self) -> &'static str {
        match self {
            Self::ChiefAnswer(_) => CHIEF_FEEDBACK_ACTION_ID,
            Self::AmbientDecision(_) => AMBIENT_FEEDBACK_ACTION_ID,
        }
    }

    #[must_use]
    fn target_id(self) -> Uuid {
        match self {
            Self::ChiefAnswer(id) | Self::AmbientDecision(id) => id,
        }
    }
}

/// Builds a quiet Slack `context_actions` block containing native thumbs-up / thumbs-down
/// `feedback_buttons`.
#[must_use]
pub(crate) fn feedback_buttons_block(target: FeedbackTarget) -> Value {
    let id = target.target_id();
    let (pos_label, neg_label) = match target {
        FeedbackTarget::ChiefAnswer(_) => (
            "Mark this Chief answer as helpful",
            "Mark this Chief answer as not helpful",
        ),
        FeedbackTarget::AmbientDecision(_) => (
            "Mark this note as helpful",
            "Mark this note as not helpful",
        ),
    };
    json!({
        "type": "context_actions",
        "elements": [{
            "type": "feedback_buttons",
            "action_id": target.action_id(),
            "positive_button": {
                "text": {"type": "plain_text", "text": "👍"},
                "value": format!("up:{id}"),
                "accessibility_label": pos_label,
            },
            "negative_button": {
                "text": {"type": "plain_text", "text": "👎"},
                "value": format!("down:{id}"),
                "accessibility_label": neg_label,
            },
        }],
    })
}

/// Parses `(action_id, value)` from a Slack `block_actions` click on `feedback_buttons`.
#[must_use]
pub(crate) fn parse_action(action_id: &str, value: &str) -> Option<(FeedbackTarget, FeedbackVote)> {
    let (vote_raw, id_raw) = value.trim().split_once(':')?;
    let vote = FeedbackVote::parse(vote_raw)?;
    let id = Uuid::parse_str(id_raw).ok()?;
    let target = match action_id {
        CHIEF_FEEDBACK_ACTION_ID => FeedbackTarget::ChiefAnswer(id),
        AMBIENT_FEEDBACK_ACTION_ID => FeedbackTarget::AmbientDecision(id),
        _ => return None,
    };
    Some((target, vote))
}

/// Queued `chat_events` envelope for a Slack `feedback_buttons` click.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FeedbackClick {
    pub(crate) user: String,
    pub(crate) conversation: String,
    pub(crate) message_ts: String,
    pub(crate) thread_ts: Option<String>,
    pub(crate) target: FeedbackTarget,
    pub(crate) vote: FeedbackVote,
    /// Original message blocks for in-place confirmation in 1:1 DMs / agent split pane.
    pub(crate) message_blocks: Vec<Value>,
}

impl FeedbackClick {
    pub(crate) const KIND: &'static str = "slack_feedback";

    #[must_use]
    pub(crate) fn of(envelope: &Value) -> Option<Self> {
        if envelope["kind"].as_str() != Some(Self::KIND) {
            return None;
        }
        let user = envelope["user"].as_str()?.trim();
        let conversation = envelope["conversation"].as_str()?.trim();
        let message_ts = envelope["messageTs"].as_str()?.trim();
        if user.is_empty() || conversation.is_empty() || message_ts.is_empty() {
            return None;
        }
        let thread_ts = envelope["threadTs"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let vote = FeedbackVote::parse(envelope["vote"].as_str()?)?;
        let target_id = Uuid::parse_str(envelope["targetId"].as_str()?).ok()?;
        let target = match envelope["targetKind"].as_str()? {
            "chief_answer" => FeedbackTarget::ChiefAnswer(target_id),
            "ambient_decision" => FeedbackTarget::AmbientDecision(target_id),
            _ => return None,
        };
        let message_blocks = envelope["messageBlocks"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        Some(Self {
            user: user.to_owned(),
            conversation: conversation.to_owned(),
            message_ts: message_ts.to_owned(),
            thread_ts,
            target,
            vote,
            message_blocks,
        })
    }

    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn to_envelope(
        user: &str,
        conversation: &str,
        message_ts: &str,
        thread_ts: Option<&str>,
        target: FeedbackTarget,
        vote: FeedbackVote,
        team: Option<&str>,
        message_blocks: Vec<Value>,
    ) -> Value {
        let (target_kind, target_id) = match target {
            FeedbackTarget::ChiefAnswer(id) => ("chief_answer", id),
            FeedbackTarget::AmbientDecision(id) => ("ambient_decision", id),
        };
        let mut env = json!({
            "kind": Self::KIND,
            "user": user,
            "conversation": conversation,
            "messageTs": message_ts,
            "threadTs": thread_ts,
            "targetKind": target_kind,
            "targetId": target_id,
            "vote": vote.as_str(),
            "team": team,
        });
        if !message_blocks.is_empty() {
            env["messageBlocks"] = Value::Array(message_blocks);
        }
        env
    }
}

/// Replaces the `context_actions` `feedback_buttons` block in `blocks` with a quiet muted
/// confirmation context line so 1:1 DM and split-pane answers update cleanly in place.
#[must_use]
pub(crate) fn settled_feedback_blocks(
    blocks: &[Value],
    action_id: &str,
    vote: FeedbackVote,
) -> Option<Vec<Value>> {
    let label = match vote {
        FeedbackVote::Up => "👍 Marked helpful",
        FeedbackVote::Down => "👎 Marked not helpful",
    };
    let mut replaced = false;
    let updated: Vec<Value> = blocks
        .iter()
        .map(|block| {
            let is_target = block["type"].as_str() == Some("context_actions")
                && block["elements"].as_array().is_some_and(|elements| {
                    elements.iter().any(|el| {
                        el["type"].as_str() == Some("feedback_buttons")
                            && el["action_id"].as_str() == Some(action_id)
                    })
                });
            if is_target {
                replaced = true;
                json!({
                    "type": "context",
                    "elements": [{"type": "mrkdwn", "text": label}],
                })
            } else {
                block.clone()
            }
        })
        .collect();
    replaced.then_some(updated)
}

/// Processes a Slack `feedback_buttons` click on the fast action lane.
pub(crate) async fn handle_click(
    state: &AppState,
    install: &Install,
    click: FeedbackClick,
) -> AppResult<bool> {
    match click.target {
        FeedbackTarget::ChiefAnswer(invocation_id) => {
            handle_chief_feedback(state, install, &click, invocation_id).await
        }
        FeedbackTarget::AmbientDecision(decision_id) => {
            handle_ambient_feedback(state, install, &click, decision_id).await
        }
    }
}

async fn handle_chief_feedback(
    state: &AppState,
    install: &Install,
    click: &FeedbackClick,
    invocation_id: Uuid,
) -> AppResult<bool> {
    // Verify the conversation belongs to this active install's organization before checking rights.
    let project_id: Option<Uuid> = sqlx::query_scalar(
        "SELECT c.project_id \
         FROM agent_conversations c \
         JOIN chat_installs i ON i.id = $2 AND i.org_id = c.org_id AND i.revoked_at IS NULL \
         WHERE c.id = $1",
    )
    .bind(invocation_id)
    .bind(install.id)
    .fetch_optional(&state.pool)
    .await?
    .flatten();
    let Some(project_id) = project_id else {
        return Ok(false);
    };

    let grant = match flexpane_grant_for_project(state, install.id, &click.user, project_id).await?
    {
        FlexpaneGrant::Granted(grant) => grant,
        FlexpaneGrant::Unlinked => {
            offer_link_button(state, install, click).await;
            return Ok(true);
        }
        FlexpaneGrant::NoAccess => {
            return Ok(false);
        }
    };

    let helpful = click.vote == FeedbackVote::Up;
    match crate::system_mcp::feedback::record_slack_answer_feedback(
        state,
        &grant,
        invocation_id,
        helpful,
        &click.conversation,
        &click.message_ts,
    )
    .await
    {
        Ok(_) => {
            // In a 1:1 DM or agent split pane, settle the feedback row in place on the card;
            // in shared channels keep the buttons for teammates and confirm privately.
            if super::slack::private_conversation(&click.conversation)
                && let Some(updated) = settled_feedback_blocks(
                    &click.message_blocks,
                    click.target.action_id(),
                    click.vote,
                )
            {
                let fallback = if helpful {
                    "Marked helpful."
                } else {
                    "Marked not helpful."
                };
                if matches!(
                    super::slack::api::update_blocks(
                        &install.token,
                        &click.conversation,
                        &click.message_ts,
                        fallback,
                        updated,
                    )
                    .await,
                    Ok(true)
                ) {
                    return Ok(true);
                }
            }
            let note = if helpful {
                "Thanks for the feedback — marked helpful."
            } else {
                "Thanks for the feedback — marked not helpful."
            };
            acknowledge_private(install, click, note).await;
            Ok(true)
        }
        Err(AppError::TooMany(_)) => {
            acknowledge_private(
                install,
                click,
                "You have reached the hourly feedback limit. Try again later.",
            )
            .await;
            Ok(true)
        }
        Err(error) => Err(error),
    }
}

async fn handle_ambient_feedback(
    state: &AppState,
    install: &Install,
    click: &FeedbackClick,
    decision_id: Uuid,
) -> AppResult<bool> {
    // Confirm the decision belongs to this install and channel.
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM chat_decisions WHERE id=$1 AND install_id=$2 AND conversation_id=$3)",
    )
    .bind(decision_id)
    .bind(install.id)
    .bind(&click.conversation)
    .fetch_one(&state.pool)
    .await?;
    if !exists {
        return Ok(false);
    }

    // Require an active linked member so external/unlinked users cannot skew calibration.
    let link = sqlx::query(
        "SELECT l.actor_id, (c.revoked_at IS NULL AND c.expires_at > now()) AS live \
         FROM chat_links l \
         LEFT JOIN agent_connections c ON c.id = l.connection_id \
         WHERE l.install_id=$1 AND l.external_user_id=$2 AND l.revoked_at IS NULL",
    )
    .bind(install.id)
    .bind(&click.user)
    .fetch_optional(&state.pool)
    .await?;
    let Some(actor_id) = link
        .filter(|row| row.get::<Option<bool>, _>("live") == Some(true))
        .map(|row| row.get::<Uuid, _>("actor_id"))
    else {
        offer_link_button(state, install, click).await;
        return Ok(true);
    };

    let (label, reply) = match click.vote {
        FeedbackVote::Up => ("helpful", "Thanks — marked helpful."),
        FeedbackVote::Down => (
            "not_helpful",
            "Thanks — marked not helpful. We will use this to tune channel notes.",
        ),
    };
    let note = format!("slack_feedback_button:{}", click.vote.as_str());
    super::ambient::offer::record_calibration_label(
        &state.pool,
        decision_id,
        label,
        &note,
        Some(actor_id),
    )
    .await?;
    acknowledge_private(install, click, reply).await;
    Ok(true)
}

/// Sends a private Slack-native Block Kit link button so an unlinked user can connect their
/// Hamster account in one click rather than following a text instruction.
async fn offer_link_button(state: &AppState, install: &Install, click: &FeedbackClick) {
    let text = format!(
        "Link your Slack account once to record feedback in {}.",
        studio_core::PRODUCT_NAME
    );
    let thread = click.thread_ts.as_deref();
    if let Ok(Some(url)) = super::link::offer(state, install.id, &click.user, None).await {
        let blocks = super::slack::button_blocks(
            &text,
            &super::Button::Link {
                label: concat!("Link ", studio_core::product_name!(), " account"),
                url: &url,
            },
        );
        if super::slack::api::post_private_blocks(
            &install.token,
            &click.conversation,
            &click.user,
            thread,
            &text,
            blocks,
        )
        .await
        .is_ok()
        {
            return;
        }
    }
    acknowledge_private(install, click, &text).await;
}

async fn acknowledge_private(install: &Install, click: &FeedbackClick, text: &str) {
    let thread = click.thread_ts.as_deref();
    if let Err(error) = super::slack::api::post_private(
        &install.token,
        &click.conversation,
        &click.user,
        thread,
        text,
    )
    .await
    {
        tracing::info!(
            install = %install.id,
            channel = %click.conversation,
            %error,
            "slack feedback ephemeral confirmation not posted"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::slack::api::SLACK_API_URL_LOCK;
    use axum::{Json, Router};
    use std::sync::{Arc, Mutex};

    #[test]
    fn feedback_buttons_block_builds_valid_context_actions_and_roundtrips() {
        let invocation = Uuid::new_v4();
        let block = feedback_buttons_block(FeedbackTarget::ChiefAnswer(invocation));
        assert_eq!(block["type"], "context_actions");
        let elem = &block["elements"][0];
        assert_eq!(elem["type"], "feedback_buttons");
        assert_eq!(elem["action_id"], CHIEF_FEEDBACK_ACTION_ID);
        assert_eq!(elem["positive_button"]["text"]["type"], "plain_text");
        assert_eq!(elem["positive_button"]["text"]["text"], "👍");
        assert_eq!(elem["negative_button"]["text"]["text"], "👎");

        let pos_val = elem["positive_button"]["value"].as_str().unwrap();
        let neg_val = elem["negative_button"]["value"].as_str().unwrap();
        assert_eq!(
            parse_action(CHIEF_FEEDBACK_ACTION_ID, pos_val),
            Some((FeedbackTarget::ChiefAnswer(invocation), FeedbackVote::Up))
        );
        assert_eq!(
            parse_action(CHIEF_FEEDBACK_ACTION_ID, neg_val),
            Some((FeedbackTarget::ChiefAnswer(invocation), FeedbackVote::Down))
        );

        let decision = Uuid::new_v4();
        let amb_block = feedback_buttons_block(FeedbackTarget::AmbientDecision(decision));
        assert_eq!(
            amb_block["elements"][0]["action_id"],
            AMBIENT_FEEDBACK_ACTION_ID
        );
        let amb_neg = amb_block["elements"][0]["negative_button"]["value"]
            .as_str()
            .unwrap();
        assert_eq!(
            parse_action(AMBIENT_FEEDBACK_ACTION_ID, amb_neg),
            Some((
                FeedbackTarget::AmbientDecision(decision),
                FeedbackVote::Down
            ))
        );

        // Reject malformed values and unknown action_ids.
        assert!(parse_action("other_action", pos_val).is_none());
        assert!(parse_action(CHIEF_FEEDBACK_ACTION_ID, "maybe:123").is_none());
        assert!(parse_action(CHIEF_FEEDBACK_ACTION_ID, "up:not-a-uuid").is_none());
    }

    #[test]
    fn feedback_click_envelope_roundtrips_and_settles_dm_blocks_in_place() {
        let id = Uuid::new_v4();
        let blocks = vec![
            json!({"type": "markdown", "text": "Answer body"}),
            feedback_buttons_block(FeedbackTarget::ChiefAnswer(id)),
        ];
        let env = FeedbackClick::to_envelope(
            "U1",
            "D1",
            "1700.2",
            Some("1700.1"),
            FeedbackTarget::ChiefAnswer(id),
            FeedbackVote::Down,
            Some("T1"),
            blocks.clone(),
        );
        let parsed = FeedbackClick::of(&env).expect("envelope parses");
        assert_eq!(parsed.user, "U1");
        assert_eq!(parsed.conversation, "D1");
        assert_eq!(parsed.message_ts, "1700.2");
        assert_eq!(parsed.thread_ts.as_deref(), Some("1700.1"));
        assert_eq!(parsed.target, FeedbackTarget::ChiefAnswer(id));
        assert_eq!(parsed.vote, FeedbackVote::Down);
        assert_eq!(parsed.message_blocks.len(), 2);

        let settled = settled_feedback_blocks(
            &parsed.message_blocks,
            CHIEF_FEEDBACK_ACTION_ID,
            FeedbackVote::Down,
        )
        .expect("replaces feedback block in place");
        assert_eq!(settled.len(), 2);
        assert_eq!(settled[0]["type"], "markdown");
        assert_eq!(settled[1]["type"], "context");
        assert_eq!(settled[1]["elements"][0]["text"], "👎 Marked not helpful");
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_feedback_buttons_record_chief_and_ambient_feedback_with_authz()
    -> anyhow::Result<()> {
        let _api_lock = SLACK_API_URL_LOCK.lock().await;
        let slack_calls: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let slack_calls_srv = slack_calls.clone();
        let app = Router::new().fallback(move |uri: axum::http::Uri, body: String| {
            let calls = slack_calls_srv.clone();
            async move {
                calls.lock().unwrap().push((uri.path().to_owned(), body));
                Json(json!({"ok": true}))
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let prev_slack = std::env::var("STUDIO_SLACK_API_URL").ok();
        // SAFETY: serialized by SLACK_API_URL_LOCK.
        unsafe { std::env::set_var("STUDIO_SLACK_API_URL", format!("http://{addr}")) };

        let calls_check = slack_calls.clone();
        let result = studio_db::test_util::isolated("chat_feedback_buttons", move |pool| async move {
            let state = crate::chat::thread_list::tests::test_state(pool.clone()).await;
            let member = Uuid::new_v4();
            let outsider = Uuid::new_v4();
            for (uid, name) in [(member, "Member"), (outsider, "Outsider")] {
                sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
                    .bind(uid)
                    .bind(name)
                    .execute(&pool)
                    .await?;
            }
            let org = state.authz.bootstrap_org(member).await?;
            let project = Uuid::new_v4();
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Proj','proj')")
                .bind(project)
                .bind(org)
                .execute(&pool)
                .await?;
            sqlx::query(
                "INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)",
            )
            .bind(project)
            .bind(org)
            .bind(member)
            .execute(&pool)
            .await?;
            let mut tx = pool.begin().await?;
            state.authz.grant_owner_in_tx(&mut tx, org, project, member).await?;
            tx.commit().await?;

            // Create a second isolated org + project for the outsider so they have a live
            // connection, but NO read access on `project` (bootstrap_org shares `workspace`).
            let mut tx = pool.begin().await?;
            let other_org = state.authz.personal_org_in_tx(&mut tx, outsider).await?;
            tx.commit().await?;
            assert_ne!(other_org, org);
            let other_project = Uuid::new_v4();
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Other','other')")
                .bind(other_project)
                .bind(other_org)
                .execute(&pool)
                .await?;
            sqlx::query(
                "INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)",
            )
            .bind(other_project)
            .bind(other_org)
            .bind(outsider)
            .execute(&pool)
            .await?;
            let mut tx = pool.begin().await?;
            state
                .authz
                .grant_owner_in_tx(&mut tx, other_org, other_project, outsider)
                .await?;
            tx.commit().await?;

            let member_grant =
                crate::agent_access::create_internal(&state, member, project, "slack", "Slack")
                    .await?;
            let outsider_grant = crate::agent_access::create_internal(
                &state,
                outsider,
                other_project,
                "slack",
                "Slack",
            )
            .await?;

            let install_id = Uuid::new_v4();
            let invocation = Uuid::new_v4();
            let decision_id = Uuid::new_v4();

            sqlx::query(
                "INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id) \
                 VALUES($1,$2,'slack','T1','UBOT','tok',14,$3)",
            )
            .bind(install_id)
            .bind(org)
            .bind(project)
            .execute(&pool)
            .await?;

            for (cid, uid, slack_uid) in [
                (member_grant.id, member, "U_MEMBER"),
                (outsider_grant.id, outsider, "U_OUTSIDER"),
            ] {
                sqlx::query(
                    "INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) \
                     VALUES($1,$2,$3,$4,$5)",
                )
                .bind(Uuid::new_v4())
                .bind(install_id)
                .bind(slack_uid)
                .bind(uid)
                .bind(cid)
                .execute(&pool)
                .await?;
            }

            sqlx::query(
                "INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) \
                 VALUES($1,$2,$3,$3,'conversation',$4)",
            )
            .bind(invocation)
            .bind(org)
            .bind(project)
            .bind(member)
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,application_id) \
                 VALUES($1,$2,$3,$4,'chief','system-agent')",
            )
            .bind(invocation)
            .bind(org)
            .bind(project)
            .bind(member)
            .execute(&pool)
            .await?;

            sqlx::query(
                "INSERT INTO chat_decisions(id,install_id,conversation_id,thread_id,last_event_id,kind,outcome,should_engage,suggested_mode,posted,detail) \
                 VALUES($1,$2,'C_TEAM','100.1','Ev1','ambient_engagement','decided',true,'reply',true,'{}'::jsonb)",
            )
            .bind(decision_id)
            .bind(install_id)
            .execute(&pool)
            .await?;

            let install = Install {
                id: install_id,
                project_id: Some(project),
                provider: super::super::Provider::Slack,
                app_user_id: "UBOT".into(),
                app_version: super::super::slack::MANIFEST_VERSION,
                managed: true,
                token: "xoxb-test".into(),
            };

            // 1. Authorized member clicks thumbs-down on Chief answer in DM -> stored in
            // mcp_feedback AND settles the card in place via chat.update.
            let down = FeedbackClick {
                user: "U_MEMBER".into(),
                conversation: "D1".into(),
                message_ts: "1700.2".into(),
                thread_ts: Some("1700.1".into()),
                target: FeedbackTarget::ChiefAnswer(invocation),
                vote: FeedbackVote::Down,
                message_blocks: vec![
                    json!({"type": "markdown", "text": "Summary"}),
                    feedback_buttons_block(FeedbackTarget::ChiefAnswer(invocation)),
                ],
            };
            assert!(handle_click(&state, &install, down.clone()).await?);
            let rows: Vec<(String, String, String)> = sqlx::query_as(
                "SELECT kind, about, body FROM mcp_feedback WHERE actor_id=$1 AND project_id=$2",
            )
            .bind(member)
            .bind(project)
            .fetch_all(&pool)
            .await?;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].0, "confusing");
            assert_eq!(rows[0].1, "product");
            assert!(rows[0].2.contains(&invocation.to_string()));
            assert!(rows[0].2.contains("not helpful (thumbs down)"));
            assert!(
                calls_check.lock().unwrap().iter().any(|(path, body)| {
                    path == "/chat.update"
                        && (body.contains("Marked+not+helpful")
                            || body.contains("Marked%20not%20helpful")
                            || body.contains("Marked not helpful"))
                }),
                "DM feedback click settles card in place via chat.update"
            );

            // 2. Duplicate click deduplicates in mcp_feedback (still 1 row).
            assert!(handle_click(&state, &install, down).await?);
            let count: i64 = sqlx::query_scalar("SELECT count(*) FROM mcp_feedback")
                .fetch_one(&pool)
                .await?;
            assert_eq!(count, 1);

            // 3. Member without project read access is rejected fail-closed (no row added).
            let unauthorized = FeedbackClick {
                user: "U_OUTSIDER".into(),
                conversation: "C_TEAM".into(),
                message_ts: "1700.2".into(),
                thread_ts: Some("1700.1".into()),
                target: FeedbackTarget::ChiefAnswer(invocation),
                vote: FeedbackVote::Up,
                message_blocks: Vec::new(),
            };
            assert!(!handle_click(&state, &install, unauthorized).await?);
            let count: i64 = sqlx::query_scalar("SELECT count(*) FROM mcp_feedback")
                .fetch_one(&pool)
                .await?;
            assert_eq!(count, 1);

            // 4. Unlinked user gets private link button prompt and no row added.
            let unlinked = FeedbackClick {
                user: "U_UNLINKED".into(),
                conversation: "C_TEAM".into(),
                message_ts: "1700.2".into(),
                thread_ts: Some("1700.1".into()),
                target: FeedbackTarget::ChiefAnswer(invocation),
                vote: FeedbackVote::Up,
                message_blocks: Vec::new(),
            };
            assert!(handle_click(&state, &install, unlinked).await?);
            let count: i64 = sqlx::query_scalar("SELECT count(*) FROM mcp_feedback")
                .fetch_one(&pool)
                .await?;
            assert_eq!(count, 1);
            assert!(
                calls_check
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|(path, body)| path == "/chat.postEphemeral" && body.contains("Link")),
                "unlinked user gets native Block Kit link button"
            );

            // 5. Authorized member clicks thumbs-up on ambient note -> chat_decision_labels.
            let amb_up = FeedbackClick {
                user: "U_MEMBER".into(),
                conversation: "C_TEAM".into(),
                message_ts: "100.2".into(),
                thread_ts: Some("100.1".into()),
                target: FeedbackTarget::AmbientDecision(decision_id),
                vote: FeedbackVote::Up,
                message_blocks: Vec::new(),
            };
            assert!(handle_click(&state, &install, amb_up).await?);
            let (label, note, by): (String, Option<String>, Option<Uuid>) = sqlx::query_as(
                "SELECT label, note, labelled_by FROM chat_decision_labels WHERE decision_id=$1",
            )
            .bind(decision_id)
            .fetch_one(&pool)
            .await?;
            assert_eq!(label, "helpful");
            assert_eq!(note.as_deref(), Some("slack_feedback_button:up"));
            assert_eq!(by, Some(member));

            Ok(())
        })
        .await;

        // SAFETY: serialized by SLACK_API_URL_LOCK.
        unsafe {
            match prev_slack {
                Some(v) => std::env::set_var("STUDIO_SLACK_API_URL", v),
                None => std::env::remove_var("STUDIO_SLACK_API_URL"),
            }
        }
        server.abort();
        result
    }
}
