//! The public working reply, posted when Slack refuses the assistant status, reaches the thread
//! before the answer. Real worker steps, Studio authorization, conversation operations and
//! PostgreSQL, with local Slack/Adam fixtures; Slack records each post in the order it commits.
use super::slack_fixture::{Member, on_large_stack, with_linked_member};
use super::*;
use axum::{Json, Router, response::IntoResponse};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

const WORKING: &str = "I will answer in this thread";

#[derive(Clone, Default)]
struct Slack {
    /// `working`, `answer` or `other` for each chat.postMessage Slack kept, in commit order.
    committed: Arc<Mutex<Vec<String>>>,
    accept_status: Arc<Mutex<bool>>,
    /// While set, the answer lane takes its turn while the working reply is still in flight.
    answer_during_working: Arc<Mutex<bool>>,
    /// Slack keeps the next working reply but answers `ok:false`, so Studio sees a failure.
    keep_working_but_fail_once: Arc<Mutex<bool>>,
    state: Arc<Mutex<Option<AppState>>>,
}

fn kind(fields: &HashMap<String, String>) -> &'static str {
    let words: String = ["text", "markdown_text", "blocks"]
        .iter()
        .filter_map(|key| fields.get(*key).map(String::as_str))
        .collect();
    if words.contains(WORKING) {
        "working"
    } else if words.contains("Echo:") {
        "answer"
    } else {
        "other"
    }
}

fn slack_api(slack: Slack) -> Router {
    Router::new().fallback(move |uri: axum::http::Uri, body: String| {
        let slack = slack.clone();
        async move {
            let fields: HashMap<String, String> =
                url::form_urlencoded::parse(body.as_bytes()).into_owned().collect();
            match uri.path() {
                "/assistant.threads.setStatus" => {
                    if *slack.accept_status.lock().unwrap() {
                        Json(json!({"ok":true}))
                    } else {
                        Json(json!({"ok":false,"error":"invalid_thread_ts"}))
                    }
                }
                "/chat.postMessage" => {
                    let kind = kind(&fields);
                    if kind == "working" && *slack.answer_during_working.lock().unwrap() {
                        let state = slack.state.lock().unwrap().clone().expect("state");
                        answer(&state).await.expect("answer lane");
                    }
                    slack.committed.lock().unwrap().push(kind.to_owned());
                    if kind == "working"
                        && std::mem::take(&mut *slack.keep_working_but_fail_once.lock().unwrap())
                    {
                        return Json(json!({"ok":false,"error":"internal_error"})).into_response();
                    }
                    let thread = fields.get("thread_ts").cloned().unwrap_or_default();
                    Json(json!({"ok":true,"channel":"C_TEST","ts":"1800.1","message":{"ts":"1800.1","thread_ts":thread}}))
                }
                "/conversations.info" => Json(json!({"ok":true,"channel":{"id":"C_TEST","is_private":true,"is_ext_shared":false,"is_member":true,"name":"team"}})),
                "/conversations.members" => Json(json!({"ok":true,"members":["U_MEMBER","U_OTHER"],"response_metadata":{"next_cursor":""}})),
                "/conversations.open" => Json(json!({"ok":true,"channel":{"id":"D_MEMBER"}})),
                "/users.info" => Json(json!({"ok":true,"user":{"id":fields.get("user"),"profile":{"display_name":"Member"}}})),
                _ => Json(json!({"ok":true,"messages":[],"has_more":false})),
            }
            .into_response()
        }
    })
}

fn mention(event: &str, user: &str, ts: &str, thread: Option<&str>) -> Value {
    let mut message = json!({"type":"app_mention","channel":"C_TEST","user":user,"text":"<@U_BOT> What changed today?","ts":ts});
    if let Some(thread) = thread {
        message["thread_ts"] = json!(thread);
    }
    json!({"type":"event_callback","team_id":"T_TEST","api_app_id":"A_TEST","event_id":event,"event_time":1_800_000_000,"event":message})
}

/// Runs the message lane on one queued Slack event, then the answer lane until it is answered.
async fn ask(state: &AppState, install: Uuid, envelope: Value) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO chat_events(install_id,event_id,envelope) VALUES($1,$2,$3)")
        .bind(install)
        .bind(envelope["event_id"].as_str())
        .bind(&envelope)
        .execute(&state.pool)
        .await?;
    assert!(super::next_event(state).await?);
    answer(state).await
}

/// Runs the answer lane until no ask is working.
async fn answer(state: &AppState) -> anyhow::Result<()> {
    for _ in 0..200 {
        let open: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM chat_asks WHERE state='working')")
                .fetch_one(&state.pool)
                .await?;
        if !open {
            return Ok(());
        }
        sqlx::query("UPDATE chat_asks SET next_check_at=now() WHERE state='working'")
            .execute(&state.pool)
            .await?;
        super::next_answer(state).await?;
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    anyhow::bail!("the ask was not answered")
}

fn take(slack: &Slack) -> Vec<String> {
    std::mem::take(&mut *slack.committed.lock().unwrap())
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_slack_working_reply_reaches_the_thread_before_the_answer() -> anyhow::Result<()> {
    run_fixture(Case::AnswerLaneRacesTheWorkingReply)
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_slack_failed_working_reply_and_shown_status_post_once() -> anyhow::Result<()> {
    run_fixture(Case::FailedWorkingReplyAndShownStatus)
}

#[derive(Clone, Copy)]
enum Case {
    AnswerLaneRacesTheWorkingReply,
    FailedWorkingReplyAndShownStatus,
}

fn run_fixture(case: Case) -> anyhow::Result<()> {
    on_large_stack(move || exercise(case))
}

async fn exercise(case: Case) -> anyhow::Result<()> {
    let slack = Slack::default();
    let api = slack_api(slack.clone());
    with_linked_member("slack_working_reply", api, move |member| async move {
        let Member { state, pool, harness, org, project, install, .. } = member;
        *slack.state.lock().unwrap() = Some(state.clone());
        sqlx::query("UPDATE chat_installs SET project_id=$2 WHERE id=$1").bind(install).bind(project).execute(&pool).await?;
        // The agent ends each turn right after its reply.
        let agent = harness.clone();
        let finisher = tokio::spawn(async move {
            loop {
                for events in agent.sessions.lock().unwrap().values_mut() {
                    if events.last().is_some_and(|e| e["type"] == "message.completed") {
                        events.push(json!({"type":"session.waiting","data":{"wait":"next-user-message"}}));
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        });
        let other = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Other member')").bind(other).execute(&pool).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)").bind(org).bind(other).execute(&pool).await?;
        let mut tx = pool.begin().await?;
        state.authz.grant_invited_member_in_tx(&mut tx, org, other).await?;
        tx.commit().await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) SELECT $1,$2,$3,'user',$4,id,'allow','explicit' FROM authz_roles WHERE org_id=$2 AND name='Contributor'")
            .bind(Uuid::new_v4()).bind(org).bind(project).bind(other).execute(&pool).await?;
        let grant = agent_access::create_internal(&state, other, project, "slack", "Other Slack").await?;
        sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,'U_OTHER',$3,$4)").bind(Uuid::new_v4()).bind(install).bind(other).bind(grant.id).execute(&pool).await?;

        match case {
            Case::AnswerLaneRacesTheWorkingReply => {
                // Slack refuses the assistant status, and the answer lane runs while the working
                // reply is in flight: a new ask, the same member's follow-up, then another
                // member's turn.
                *slack.answer_during_working.lock().unwrap() = true;
                ask(&state, install, mention("EvNew", "U_MEMBER", "1700.1", None)).await?;
                assert_eq!(take(&slack), ["working", "answer"], "a new ask");
                ask(&state, install, mention("EvFollowUp", "U_MEMBER", "1700.2", Some("1700.1"))).await?;
                assert_eq!(take(&slack), ["working", "answer"], "the same member's follow-up");
                ask(&state, install, mention("EvOther", "U_OTHER", "1700.3", Some("1700.1"))).await?;
                assert_eq!(take(&slack), ["working", "answer"], "another member's turn");
            }
            Case::FailedWorkingReplyAndShownStatus => {
                // Slack keeps the working reply but reports a failure: the retried event posts
                // nothing again and starts no second turn, and the answer still arrives once.
                *slack.keep_working_but_fail_once.lock().unwrap() = true;
                let failing = mention("EvFailing", "U_MEMBER", "1710.1", None);
                sqlx::query("INSERT INTO chat_events(install_id,event_id,envelope) VALUES($1,'EvFailing',$2)").bind(install).bind(&failing).execute(&pool).await?;
                assert!(super::next_event(&state).await?);
                let (event, attempts): (String, i64) = sqlx::query_as("SELECT state,attempts FROM chat_events WHERE install_id=$1 AND event_id='EvFailing'").bind(install).fetch_one(&pool).await?;
                assert_eq!((event.as_str(), attempts), ("queued", 1), "a failed working reply retries the event");
                answer(&state).await?;
                let turns = harness.messages.lock().unwrap().len();
                sqlx::query("UPDATE chat_events SET next_attempt_at=now() WHERE install_id=$1 AND event_id='EvFailing'").bind(install).execute(&pool).await?;
                assert!(super::next_event(&state).await?);
                let event: String = sqlx::query_scalar("SELECT state FROM chat_events WHERE install_id=$1 AND event_id='EvFailing'").bind(install).fetch_one(&pool).await?;
                assert_eq!(event, "done");
                assert_eq!(harness.messages.lock().unwrap().len(), turns, "the retry starts no second turn");
                assert_eq!(take(&slack), ["working", "answer"], "one working reply and one answer");

                // Slack shows the assistant status: no working reply, one answer.
                *slack.accept_status.lock().unwrap() = true;
                ask(&state, install, mention("EvStatus", "U_MEMBER", "1720.1", None)).await?;
                assert_eq!(take(&slack), ["answer"], "the status replaces the working reply");
            }
        }
        finisher.abort();
        Ok(())
    })
    .await
}
