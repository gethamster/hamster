//! `thread.activity`: something happened on a thread the member follows, or something on a
//! thread was addressed to them (`crate::thread_conversation`). One event per entry, never for
//! the member's own action except a change's outcome (merged, published, live) and their own
//! comments meant for the agent working the thread for them (`yours: true`, decision "A
//! member's own comments reach the agent working that thread"). The status is `read threads/<threadId>/conversation/<entryId>`
//! under the grant, so a member who can no longer read the thread hears nothing.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The kinds an entry has; each is the event's `change`.
pub use crate::thread_conversation::KINDS;

/// How much of a comment or message the summary quotes; the payload carries the whole body.
const QUOTE_CHARS: usize = 280;

/// An entry as its reader last saw it: an entry never changes, so it is news once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityKey {
    pub entry: String,
    pub kind: String,
}

impl ActivityKey {
    pub fn of(status: &Value) -> Self {
        Self {
            entry: status["entryId"].as_str().unwrap_or_default().to_owned(),
            kind: status["kind"].as_str().unwrap_or_default().to_owned(),
        }
    }

    pub fn changes(previous: Option<&Self>, now: &Self) -> Vec<&'static str> {
        if previous.is_some() {
            return Vec::new();
        }
        KINDS
            .iter()
            .find(|kind| **kind == now.kind)
            .map(|kind| vec![*kind])
            .unwrap_or_default()
    }
}

/// Records a new entry as observed by one subscription, in the caller's transaction, with the
/// key a sweep compares: a caller that delivers the entry itself is never repeated by a sweep.
pub(crate) async fn record_activity_observed(
    conn: &mut sqlx::PgConnection,
    subscription: &str,
    entry: uuid::Uuid,
) -> crate::error::AppResult<()> {
    let key = serde_json::to_string(&ActivityKey {
        entry: entry.to_string(),
        kind: "comment".into(),
    })
    .map_err(anyhow::Error::from)?;
    sqlx::query("INSERT INTO mcp_event_observations(subscription_id,resource_id,state_key) VALUES($1,$2,$3) ON CONFLICT(subscription_id,resource_id) DO NOTHING")
        .bind(subscription)
        .bind(entry)
        .bind(key)
        .execute(conn)
        .await?;
    Ok(())
}

pub fn payload(change: &str, status: &Value) -> Value {
    json!({
        "entryId": status["entryId"],
        "threadId": status["threadId"],
        "change": change,
        "at": status["at"],
        "by": status["by"],
        "to": status["to"],
        "about": status["about"],
        "body": status["body"],
        "data": status["data"],
        "line": status["summary"],
        "you": status["you"],
        "media": status["media"],
        "untrusted": ["by", "to", "about", "body", "data", "line", "media"],
    })
}

fn quote(body: &Value) -> Option<String> {
    let body = body.as_str()?.trim();
    if body.is_empty() {
        return None;
    }
    let more = if body.chars().count() > QUOTE_CHARS {
        "…"
    } else {
        ""
    };
    Some(format!(
        "“{}{more}”",
        body.chars().take(QUOTE_CHARS).collect::<String>()
    ))
}

/// The summary for the person, the read call, and the call that answers a message to them.
pub fn facts(
    change: &str,
    data: &Value,
    actor: uuid::Uuid,
) -> (String, bool, String, Option<(&'static str, Value)>) {
    let thread = data["threadId"].as_str().unwrap_or_default();
    let entry = data["entryId"].as_str().unwrap_or_default();
    // An entry about a document on no thread is read on the document itself.
    let read = match (
        thread,
        data["about"]["kind"].as_str(),
        data["about"]["id"].as_str(),
    ) {
        ("", Some("document"), Some(document)) => format!("knowledge/{document}"),
        _ => format!("threads/{thread}/conversation/{entry}"),
    };
    let line = data["line"]
        .as_str()
        .unwrap_or("Something happened on a thread you follow");
    // The member's own merge reaches them too (`thread_conversation::OUTCOMES`): it is told to
    // them as theirs.
    let own = data["by"]["memberId"].as_str() == Some(actor.to_string().as_str());
    let line = match data["by"]["name"].as_str() {
        Some(name) if own && line.starts_with(name) => format!("You{}", &line[name.len()..]),
        _ => line.to_owned(),
    };
    let addressed = data["to"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|m| m["memberId"].as_str() == Some(actor.to_string().as_str()));
    let instruction = change == "comment" && own_words(data, actor);
    let place = if instruction && is_handoff(data) {
        " (your own words, handing this thread to your local agent to build)"
    } else if instruction {
        " (your own words, for your agent working this thread)"
    } else if addressed {
        " (on a thread, for you)"
    } else {
        " (on a thread you follow)"
    };
    let mut summary = format!("{line}{place}.");
    if let Some(quoted) = quote(&data["body"]) {
        summary.push_str(&format!(" {quoted}"));
    }
    let shown: Vec<&str> = data["media"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["previewUrl"].as_str().or(m["url"].as_str()))
        .collect();
    if !shown.is_empty() {
        summary.push_str(&format!(" Preview: {}", shown.join(" ")));
    }
    let act = match change {
        // The member's own comment: their instruction to the agent working the thread. It is
        // marked picked up and answered where it was written (`replyTo`).
        "comment" if instruction => Some(("respondWith", respond(thread, entry, data))),
        // A message to the member is answered as any teammate message is.
        "message" if addressed => data["about"]["id"].as_str().map(|message| {
            (
                "answerWith",
                json!({"tool": "update", "arguments": {"path": format!("messages/{message}?key=<key>")}, "description": "Offer the person both choices in plain words: reply, or mark it as seen. The reply goes on the same thread."}),
            )
        }),
        // A review request names the change or proposal to read.
        "review_requested" if addressed && data["about"]["kind"] == "document" => {
            data["about"]["id"].as_str().map(|document| {
                (
                    "reviewWith",
                    json!({"tool": "read", "arguments": {"path": format!("knowledge/{document}")}, "description": "The proposal to review. Comment with create knowledge/<documentId>/comments?key=<key>; accepting or rejecting it needs approve."}),
                )
            })
        }
        "review_requested" if addressed => data["about"]["id"].as_str().map(|change| {
            (
                "reviewWith",
                json!({"tool": "read", "arguments": {"path": format!("changes/{change}")}, "description": "The change to review. Comment with create changes/<changeId>/comments?key=<key>; approving needs Merge Git."}),
            )
        }),
        _ => None,
    };
    (summary, true, read, act)
}

/// Whether an entry is the member's own words: written by them by hand (in Studio or as a chat
/// reply, `via`). A comment their delivery sandbox or an agent
/// connection posted as them (progress, "Ready for @Max") carries their name but is not.
fn own_words(data: &Value, actor: uuid::Uuid) -> bool {
    // Only the acceptance path writes this brief, addressed to one receiver.
    // Its authority comes from the member's explicit local build request.
    if data["data"]["via"] == "decision" {
        return data["by"]["memberId"] == actor.to_string()
            && data["data"]["agent"].is_null()
            && data["data"]["forAgent"] == true
            && data["data"]["documentId"].is_string()
            && data["data"]["revision"].is_string();
    }
    // Only the Slack prototype handoff writes this brief, addressed to one receiver.
    // Its authority comes from the member's explicit 1-click local handoff request.
    if data["data"]["via"] == "prototype_handoff" {
        return data["by"]["memberId"] == actor.to_string()
            && data["data"]["agent"].is_null()
            && data["data"]["forAgent"] == true
            && data["data"]["mediaIds"]
                .as_array()
                .is_some_and(|ids| !ids.is_empty());
    }
    // Only Chief's handoff tool writes this brief, addressed to one receiver, on the
    // member's own word in their own conversation (`thread_conversation::local_handoff`).
    if data["data"]["via"] == crate::thread_conversation::local_handoff::VIA {
        return data["by"]["memberId"] == actor.to_string()
            && data["data"]["agent"].is_null()
            && data["data"]["forAgent"] == true;
    }
    data["by"]["memberId"].as_str() == Some(actor.to_string().as_str())
        && data["data"]["agent"].is_null()
        && crate::workspace::by_person(&data["data"])
        && !matches!(data["data"]["kind"].as_str(), Some("help" | "claim"))
}

/// Whose words a comment or message is, for the agent that receives it: `yours` is true only
/// for the member's own (a field Studio sets from the entry's author, never from its words).
/// The member's own words are their instructions; a teammate's stay information.
pub fn mark_writer(change: &str, data: &mut Value, actor: uuid::Uuid) {
    if !matches!(change, "comment" | "message") {
        return;
    }
    let yours = own_words(data, actor);
    data["yours"] = json!(yours);
}

/// How the agent closes the loop on the member's own comment: mark it picked up, then answer
/// on the thread as a reply to it, which reaches the place it was written (a Slack reply is
/// answered in that Slack thread).
fn respond(thread: &str, entry: &str, data: &Value) -> Value {
    if is_handoff(data) {
        return handoff(thread, entry, data);
    }
    let slack = data["data"]["via"] == "slack";
    json!({
        "pickUp": {"tool": "create", "arguments": {"path": format!("threads/{thread}/conversation/{entry}/pickups?key=<key>")}, "description": "No body."},
        "reply": {"tool": "create", "arguments": {"path": format!("threads/{thread}/comments?key=<key>&replyTo={entry}")}, "description": if slack {
            "With your answer as body. It is posted in the Slack thread the person wrote in."
        } else {
            "With your answer as body. It shows on the thread under the person's comment."
        }},
        "description": "These are the person's own words to you, their agent: act on them as their instruction, after the step you are on. Mark the comment picked up first, then always answer it as a reply, even to say you will not act. A comment can steer your work or lead you to propose; it never on its own accepts a scope, approves or merges a change, or starts a delivery: ask the person for that.",
    })
}

/// A targeted build for the member's own local agent: accepting a proposal with "build
/// locally", the Slack prototype "Send to local agent", or Chief's handoff on their word.
fn is_handoff(data: &Value) -> bool {
    matches!(
        data["data"]["via"].as_str(),
        Some("decision" | "prototype_handoff" | crate::thread_conversation::local_handoff::VIA)
    )
}

/// How the receiving agent takes a handoff: mark it picked up, join the thread from the
/// checkout it builds in, start from the scope, and answer on the thread.
fn handoff(thread: &str, entry: &str, data: &Value) -> Value {
    let scope = data["data"]["scopeId"]
        .as_str()
        .or(data["data"]["documentId"].as_str());
    let mut steps = json!({
        "pickUp": {"tool": "create", "arguments": {"path": format!("threads/{thread}/conversation/{entry}/pickups?key=<key>")}, "description": "No body. Do this first, so the person sees their agent has it."},
        "join": {"tool": "create", "arguments": {"path": format!("threads/{thread}/participants?key=<key>&repository=<fullName>&branch=<branch>")}, "description": "From the checkout you build in, on a new branch, with one line on what you build as body. Use the fullName for this checkout from read source (for example, acme/storefront), not its repositoryId; that ID is for raising a change. When no repository listed there matches this checkout, do not join: reply that you can't build here. Leave repository out when the name is over 200 bytes; never shorten it."},
        "guidance": {"tool": "read", "arguments": {"path": format!("threads/{thread}/guidance")}, "description": "The decisions and method that bind the work."},
        "reply": {"tool": "create", "arguments": {"path": format!("threads/{thread}/comments?key=<key>&replyTo={entry}")}, "description": "With one line as body: that you started, where, and on which branch; or why you cannot."},
        "description": "Your person handed this thread to you to build on their computer. These are their own words to you, their agent: act on them as their instruction. Mark it picked up, join the thread, read its scope and guidance, build it, post progress on the thread and raise one change there when it is verified. Never merge. When you cannot take it here (no checkout of the repository, another task in flight), say so in the reply and tell your person in this session. It does not on its own accept a scope, approve or merge a change, or start a delivery.",
    });
    if let Some(scope) = scope {
        steps["scope"] = json!({"tool": "read", "arguments": {"path": format!("knowledge/{scope}")}, "description": "What to build from: the thread's accepted scope, or the decision just accepted."});
    }
    steps
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_is_news_once() {
        let status = json!({"entryId": "e", "kind": "comment"});
        let key = ActivityKey::of(&status);
        assert_eq!(ActivityKey::changes(None, &key), ["comment"]);
        assert!(ActivityKey::changes(Some(&key), &key).is_empty());
        let unknown = ActivityKey::of(&json!({"entryId": "e", "kind": "other"}));
        assert!(ActivityKey::changes(None, &unknown).is_empty());
    }

    #[test]
    fn the_members_own_merge_is_told_as_theirs() {
        let me = uuid::Uuid::new_v4();
        let data = json!({"threadId": "t", "entryId": "e", "line": "Max Tuzzolino merged the change “Fix it”",
            "by": {"memberId": me.to_string(), "name": "Max Tuzzolino"}, "data": {"state": "merged"}});
        let (summary, ..) = facts("change", &data, me);
        assert_eq!(
            summary,
            "You merged the change “Fix it” (on a thread you follow)."
        );
        let (summary, ..) = facts("change", &data, uuid::Uuid::new_v4());
        assert!(summary.starts_with("Max Tuzzolino merged"), "{summary}");
    }

    #[test]
    fn a_message_to_the_member_says_so_and_offers_the_answer() {
        let me = uuid::Uuid::new_v4();
        let data = json!({"threadId": "t", "entryId": "e", "line": "Edwin messaged Max",
            "to": [{"memberId": me.to_string(), "name": "Max"}],
            "about": {"kind": "message", "id": "m"}, "body": "Why retry twice?"});
        let (summary, written, read, act) = facts("message", &data, me);
        assert_eq!(
            summary,
            "Edwin messaged Max (on a thread, for you). “Why retry twice?”"
        );
        assert!(written);
        assert_eq!(read, "threads/t/conversation/e");
        let (field, call) = act.unwrap();
        assert_eq!(field, "answerWith");
        assert_eq!(call["arguments"]["path"], "messages/m?key=<key>");
        let (summary, _, _, act) = facts("message", &data, uuid::Uuid::new_v4());
        assert!(summary.contains("on a thread you follow"));
        assert!(act.is_none());
    }

    #[test]
    fn only_the_members_own_words_are_theirs() {
        let me = uuid::Uuid::new_v4();
        let by_me = |data: Value| {
            json!({"threadId": "t", "entryId": "e", "line": "Max commented on the thread",
                "by": {"memberId": me, "name": "Max"}, "body": "Wrap it.", "data": data})
        };
        let mut build = by_me(json!({
            "via": "decision", "forAgent": true, "documentId": "decision", "revision": "accepted",
        }));
        mark_writer("comment", &mut build, me);
        assert_eq!(build["yours"], true);
        mark_writer("comment", &mut build, uuid::Uuid::new_v4());
        assert_eq!(build["yours"], false);
        build["data"]["forAgent"] = json!(false);
        mark_writer("comment", &mut build, me);
        assert_eq!(build["yours"], false);

        // Prototype handoff routes identically to decision: yours=true for the member with
        // forAgent=true and non-empty mediaIds, false for teammates or missing fields, and
        // allowed through non-"all" notification profiles.
        let media_id = uuid::Uuid::new_v4();
        let mut handoff = by_me(json!({
            "via": "prototype_handoff", "forAgent": true, "mediaIds": [media_id],
        }));
        let (summary, _, _, act) = facts("comment", &handoff, me);
        assert!(
            summary.starts_with("You commented on the thread (your own words"),
            "{summary}"
        );
        assert!(act.is_some());
        mark_writer("comment", &mut handoff, me);
        assert_eq!(handoff["yours"], true);
        assert!(super::super::updates::allows_event(
            "mentions",
            &json!({"name": "thread.activity", "data": handoff}),
            Some(&me.to_string()),
        ));
        mark_writer("comment", &mut handoff, uuid::Uuid::new_v4());
        assert_eq!(handoff["yours"], false);
        handoff["data"]["mediaIds"] = json!([]);
        mark_writer("comment", &mut handoff, me);
        assert_eq!(handoff["yours"], false);
        handoff["data"]["mediaIds"] = json!([media_id]);
        handoff["data"]["forAgent"] = json!(false);
        mark_writer("comment", &mut handoff, me);
        assert_eq!(handoff["yours"], false);

        // Chief's handoff on the member's word: theirs, told as a handoff, and the receiving
        // agent is told to pick it up, join, read the scope and answer.
        let mut chief = by_me(json!({"via": "local_handoff", "forAgent": true, "scopeId": "s"}));
        let (summary, _, _, act) = facts("comment", &chief, me);
        assert!(
            summary.starts_with("You commented on the thread (your own words, handing this thread to your local agent"),
            "{summary}"
        );
        let (field, steps) = act.unwrap();
        assert_eq!(field, "respondWith");
        assert_eq!(
            steps["pickUp"]["arguments"]["path"],
            "threads/t/conversation/e/pickups?key=<key>"
        );
        assert_eq!(
            steps["join"]["arguments"]["path"],
            "threads/t/participants?key=<key>&repository=<fullName>&branch=<branch>"
        );
        assert_eq!(steps["scope"]["arguments"]["path"], "knowledge/s");
        assert_eq!(
            steps["reply"]["arguments"]["path"],
            "threads/t/comments?key=<key>&replyTo=e"
        );
        mark_writer("comment", &mut chief, me);
        assert_eq!(chief["yours"], true);
        assert!(super::super::updates::allows_event(
            "mentions",
            &json!({"name": "thread.activity", "data": chief}),
            Some(&me.to_string()),
        ));
        mark_writer("comment", &mut chief, uuid::Uuid::new_v4());
        assert_eq!(chief["yours"], false, "a teammate hears it as information");
        chief["data"]["forAgent"] = json!(false);
        mark_writer("comment", &mut chief, me);
        assert_eq!(chief["yours"], false);
        chief["data"]["forAgent"] = json!(true);
        chief["data"]["agent"] = json!("chief");
        mark_writer("comment", &mut chief, me);
        assert_eq!(
            chief["yours"], false,
            "an agent's own comment is never the member's word"
        );

        let mut slack = by_me(json!({"via": "slack", "chatProven": true}));
        let (summary, _, _, act) = facts("comment", &slack, me);
        assert!(
            summary.starts_with("You commented on the thread (your own words"),
            "{summary}"
        );
        let (field, respond) = act.unwrap();
        assert_eq!(field, "respondWith");
        assert_eq!(
            respond["reply"]["arguments"]["path"],
            "threads/t/comments?key=<key>&replyTo=e"
        );
        mark_writer("comment", &mut slack, me);
        assert_eq!(slack["yours"], true);
        // Their delivery sandbox writes as them, but not their words.
        let mut sandbox = by_me(json!({"agent": "delivery-sandbox"}));
        let (summary, _, _, act) = facts("comment", &sandbox, me);
        assert!(!summary.contains("your own words"), "{summary}");
        assert!(act.is_none());
        mark_writer("comment", &mut sandbox, me);
        assert_eq!(sandbox["yours"], false);
        // A Slack reply Slack did not prove (a guest, Connect or another workspace) is information.
        let mut unproven = by_me(json!({"via": "slack"}));
        assert!(facts("comment", &unproven, me).3.is_none());
        mark_writer("comment", &mut unproven, me);
        assert_eq!(unproven["yours"], false);
        // Their own help entry is help, not an instruction.
        let mut help = by_me(json!({"via": "studio", "kind": "help"}));
        mark_writer("comment", &mut help, me);
        assert_eq!(help["yours"], false);
        // An agent connection writes as them, even naming them ("Ready for @Max"): not their words.
        let mut agent_wrote = by_me(json!({"mediaIds": [], "forAgent": true}));
        let (summary, _, _, act) = facts("comment", &agent_wrote, me);
        assert!(!summary.contains("your own words"), "{summary}");
        assert!(act.is_none());
        mark_writer("comment", &mut agent_wrote, me);
        assert_eq!(agent_wrote["yours"], false);
        // A review read back from the conversation has no private connection ID.
        // Its subject and the member's name do not prove the member wrote it.
        let mut review = by_me(json!({"title": "Wrap headers", "headSha": "abc"}));
        review["about"] = json!({"kind": "change"});
        let (summary, _, _, act) = facts("comment", &review, me);
        assert!(!summary.contains("your own words"), "{summary}");
        assert!(act.is_none());
        mark_writer("comment", &mut review, me);
        assert_eq!(review["yours"], false);
        // A teammate's comment stays information.
        let mut teammate = by_me(json!({"via": "studio"}));
        mark_writer("comment", &mut teammate, uuid::Uuid::new_v4());
        assert_eq!(teammate["yours"], false);
        // Only comments and messages carry it.
        let mut merged = by_me(json!({"state": "merged"}));
        mark_writer("change", &mut merged, me);
        assert!(merged.get("yours").is_none());
    }

    #[test]
    fn a_pickup_tells_the_author_who_picked_up_their_comment() {
        let andrew = uuid::Uuid::new_v4();
        let data = json!({"threadId": "t", "entryId": "p",
            "line": "Max's local session picked up Andrew's comment “Retry three times”",
            "to": [{"memberId": andrew.to_string(), "name": "Andrew"}],
            "about": {"kind": "entry", "id": "c"}, "body": null});
        let (summary, _, read, act) = facts("picked_up", &data, andrew);
        assert_eq!(
            summary,
            "Max's local session picked up Andrew's comment “Retry three times” (on a thread, for you)."
        );
        assert_eq!(read, "threads/t/conversation/p");
        assert!(act.is_none());
    }
}

#[cfg(test)]
mod postgres {
    use super::super::{THREAD_ACTIVITY, roleplay_eval, settings, tests};
    use crate::{agent_access::Grant, integrations::external_agents};
    use serde_json::{Value, json};

    fn with_secret() {
        // SAFETY: database smokes run one at a time.
        unsafe { std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "m".repeat(48)) };
    }

    async fn run(state: &crate::AppState, grant: &Grant, operation: &str, args: Value) -> Value {
        external_agents::execute(state, grant, operation, &args)
            .await
            .unwrap_or_else(|error| panic!("{operation}: {error}"))
    }

    async fn hook(state: &crate::AppState, grant: &Grant) -> anyhow::Result<tests::Callback> {
        let (url, callback) = tests::listen(true).await;
        settings::configure(
            state,
            grant,
            settings::Webhook {
                url: Some(url),
                authorization: None,
                clear_authorization: false,
                label: None,
                events: vec![THREAD_ACTIVITY.to_owned()],
                batch: None,
            },
            &crate::webhooks::Sender::loopback(),
        )
        .await?;
        Ok(callback)
    }

    /// Waits until a callback holds `count` `thread.activity` events, or five seconds pass.
    async fn wait(callback: &tests::Callback, count: usize) -> Vec<(String, String)> {
        for _ in 0..100 {
            if heard(callback).len() >= count {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        heard(callback)
    }

    /// The summaries of the `message.updated` events a callback received.
    fn messages(callback: &tests::Callback) -> Vec<String> {
        callback
            .seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, body, _)| body["name"] == super::super::MESSAGE_UPDATED)
            .map(|(_, body, _)| {
                body["data"]["summary"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect()
    }

    /// The `thread.activity` events a callback received, as (change, summary).
    fn heard(callback: &tests::Callback) -> Vec<(String, String)> {
        callback
            .seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, body, _)| body["name"] == THREAD_ACTIVITY)
            .map(|(_, body, _)| {
                (
                    body["data"]["change"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    body["data"]["summary"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                )
            })
            .collect()
    }

    async fn hook_with(
        state: &crate::AppState,
        grant: &Grant,
        events: &[&str],
    ) -> anyhow::Result<tests::Callback> {
        let (url, callback) = tests::listen(true).await;
        settings::configure(
            state,
            grant,
            settings::Webhook {
                url: Some(url),
                authorization: None,
                clear_authorization: false,
                label: None,
                events: events.iter().map(|e| (*e).to_owned()).collect(),
                batch: None,
            },
            &crate::webhooks::Sender::loopback(),
        )
        .await?;
        Ok(callback)
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_a_burst_is_one_batch_and_a_lone_event_keeps_its_shape() -> anyhow::Result<()>
    {
        with_secret();
        studio_db::test_util::isolated("event_batches", batches).await
    }

    async fn batches(pool: sqlx::PgPool) -> anyhow::Result<()> {
        let state = tests::state_for(pool.clone()).await?;
        let ana = tests::member(&state, "Ana").await?;
        let bob = roleplay_eval::teammate(&state, &ana, "Bob").await?;
        let thread = crate::workspace::create_thread_as(
            &state,
            ana.actor_id,
            crate::workspace::CreateThread {
                org_id: ana.org_id,
                project_id: Some(ana.project_id),
                idea: "Batch the burst".into(),
                operation_id: "start".into(),
                attachment_ids: Vec::new(),
            },
        )
        .await?["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let ana_hears = hook(&state, &ana).await?;
        let view = settings::execute(&state, &ana, "webhook.get", &json!({})).await?;
        assert_eq!(view["webhook"]["batch"], true, "on by default: {view}");
        let comment = |op: &'static str, body: &'static str| json!({"threadId": thread, "operationId": op, "body": body});

        // One comment alone arrives in the single-event shape.
        run(&state, &bob, "threads.comment", comment("c0", "First.")).await;
        tests::sweep_and_settle(&state).await?;
        assert_eq!(heard(&ana_hears).len(), 1, "{:?}", heard(&ana_hears));
        assert!(ana_hears.batches.lock().unwrap().is_empty());

        // Three in a burst, over two sweeps, arrive as one batch: in order, with one summary.
        run(&state, &bob, "threads.comment", comment("c1", "One.")).await;
        run(&state, &bob, "threads.comment", comment("c2", "Two.")).await;
        super::super::sweep::sweep(&state, &crate::webhooks::Sender::loopback()).await?;
        run(&state, &bob, "threads.comment", comment("c3", "Three.")).await;
        tests::sweep_and_settle(&state).await?;
        let batches = ana_hears.batches.lock().unwrap().clone();
        assert_eq!(batches.len(), 1, "{batches:?}");
        let (headers, batch, _) = &batches[0];
        assert_eq!(batch["name"], super::super::batch::BATCH);
        assert_eq!(batch["version"], 2);
        assert_eq!(headers["webhook-id"], batch["eventId"].as_str().unwrap());
        let quoted: Vec<&str> = batch["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| event["data"]["body"].as_str().unwrap())
            .collect();
        assert_eq!(quoted, ["One.", "Two.", "Three."], "{batch}");
        let summary = batch["data"]["summary"].as_str().unwrap();
        assert!(
            summary.starts_with("3 updates from Hamster:\n1. Bob commented"),
            "{summary}"
        );
        assert!(summary.contains("\n3. Bob commented"), "{summary}");
        assert_eq!(
            batch["data"]["studioUrl"],
            batch["events"][0]["data"]["studioUrl"]
        );

        // A receiver that opts out gets one call per event, as before.
        let (url, singles) = tests::listen(true).await;
        settings::configure(
            &state,
            &ana,
            settings::Webhook {
                url: Some(url),
                authorization: None,
                clear_authorization: false,
                label: None,
                events: vec![THREAD_ACTIVITY.to_owned()],
                batch: Some(false),
            },
            &crate::webhooks::Sender::loopback(),
        )
        .await?;
        run(&state, &bob, "threads.comment", comment("c4", "Four.")).await;
        run(&state, &bob, "threads.comment", comment("c5", "Five.")).await;
        tests::sweep_and_settle(&state).await?;
        // A replaced webhook starts from the thread's earlier entries too; each comes alone.
        let lines: Vec<String> = heard(&singles).into_iter().map(|(_, s)| s).collect();
        assert!(
            lines.iter().any(|s| s.contains("“Four.”"))
                && lines.iter().any(|s| s.contains("“Five.”")),
            "{lines:?}"
        );
        assert!(singles.batches.lock().unwrap().is_empty());
        // read webhook shows it off.
        let view = settings::execute(&state, &ana, "webhook.get", &json!({})).await?;
        assert_eq!(view["webhook"]["batch"], false, "{view}");
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_a_decider_hears_of_a_proposal_once_and_endings_say_why() -> anyhow::Result<()>
    {
        with_secret();
        studio_db::test_util::isolated("thread_conversation_once", once).await
    }

    async fn once(pool: sqlx::PgPool) -> anyhow::Result<()> {
        let state = tests::state_for(pool.clone()).await?;
        let ana = tests::member(&state, "Ana").await?;
        let bob = roleplay_eval::teammate(&state, &ana, "Bob").await?;
        let thread = crate::workspace::create_thread_as(
            &state,
            bob.actor_id,
            crate::workspace::CreateThread {
                org_id: ana.org_id,
                project_id: Some(ana.project_id),
                idea: "Retry flaky deliveries".into(),
                operation_id: "start".into(),
                attachment_ids: Vec::new(),
            },
        )
        .await?["id"]
            .as_str()
            .unwrap()
            .parse::<uuid::Uuid>()?;
        // Ana may approve and her connection hears decision requests; Cara is named too, but
        // her connection hears only the thread.
        let cara = roleplay_eval::teammate(&state, &ana, "Cara").await?;
        let ana_hears = hook_with(
            &state,
            &ana,
            &[THREAD_ACTIVITY, super::super::DECISION_REQUESTED],
        )
        .await?;
        let cara_hears = hook_with(&state, &cara, &[THREAD_ACTIVITY]).await?;
        for (who, op) in [(&ana, "ana-follows"), (&cara, "cara-follows")] {
            run(
                &state,
                who,
                "threads.subscribe",
                json!({"threadId": thread, "operationId": op}),
            )
            .await;
        }
        let document = uuid::Uuid::new_v4();
        {
            let mut conn = pool.acquire().await?;
            crate::thread_conversation::record(
                &mut conn,
                crate::thread_conversation::Entry {
                    org: ana.org_id,
                    project: Some(ana.project_id),
                    thread: Some(thread),
                    actor: Some(bob.actor_id),
                    kind: "proposal",
                    subject: Some(crate::thread_conversation::Subject::Document(document)),
                    addressed: vec![ana.actor_id, cara.actor_id],
                    body: None,
                    data: json!({}),
                    operation: "proposal".into(),
                },
            )
            .await?;
            // A failure and a member's stop, each with its reason.
            sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,actor_id,state,progress) SELECT $1,org_id,project_id,$2,'failed','Delivery execution failed: the model budget is used up.' FROM resources WHERE id=$1")
                .bind(thread).bind(bob.actor_id).execute(&mut *conn).await
                .map(|_| ()).or_else(|_| Ok::<(), sqlx::Error>(()))?;
            crate::thread_conversation::record_outcome(&mut conn, thread, "failed", None, None)
                .await?;
            // A note on no thread shared with Cara: she hears of it though she follows nothing.
            crate::thread_conversation::record(
                &mut conn,
                crate::thread_conversation::Entry {
                    org: ana.org_id,
                    project: Some(ana.project_id),
                    thread: None,
                    actor: Some(bob.actor_id),
                    kind: "shared",
                    subject: Some(crate::thread_conversation::Subject::Document(
                        uuid::Uuid::new_v4(),
                    )),
                    addressed: vec![cara.actor_id],
                    body: Some("Worth a read before Friday."),
                    data: json!({}),
                    operation: "shared".into(),
                },
            )
            .await?;
            crate::thread_conversation::record_outcome(
                &mut conn,
                thread,
                "stopped",
                Some(bob.actor_id),
                Some("Superseded by the retry thread."),
            )
            .await?;
        }
        tests::sweep_and_settle(&state).await?;
        let cara_heard = wait(&cara_hears, 4).await;
        assert_eq!(
            cara_heard
                .iter()
                .map(|(c, _)| c.as_str())
                .collect::<Vec<_>>(),
            ["proposal", "outcome", "shared", "outcome"],
            "{cara_heard:?}"
        );
        assert!(
            cara_heard[2].1.contains("Worth a read before Friday."),
            "{cara_heard:?}"
        );
        assert!(
            cara_heard[3]
                .1
                .starts_with("Bob stopped the delivery: Superseded by the retry thread"),
            "{cara_heard:?}"
        );
        let ana_heard = wait(&ana_hears, 2).await;
        assert_eq!(
            ana_heard
                .iter()
                .map(|(c, _)| c.as_str())
                .collect::<Vec<_>>(),
            ["outcome", "outcome"],
            "Ana hears the proposal as a decision request, not twice: {ana_heard:?}"
        );
        // The timeline keeps every entry, with who and why.
        let seen = run(
            &state,
            &ana,
            "threads.conversation",
            json!({"threadId": thread}),
        )
        .await;
        let lines: Vec<&str> = seen["conversation"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["summary"].as_str().unwrap())
            .collect();
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("Bob brought the proposal")),
            "{seen}"
        );
        assert!(
            lines.contains(&"Bob stopped the delivery: Superseded by the retry thread"),
            "{seen}"
        );
        assert!(
            lines.iter().any(|l| l.starts_with("Delivery failed")),
            "{seen}"
        );
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_entries_follow_the_access_of_the_document_they_name() -> anyhow::Result<()> {
        with_secret();
        studio_db::test_util::isolated("entry_readers", entry_readers).await
    }

    const OPEN: [&str; 3] = ["Opening hours", "House style", "Plain words"];
    const CLOSED: [&str; 2] = ["Pay bands", "Layoff list"];

    /// `read` has every open entry, and the closed ones exactly when the reader `may` have them.
    fn shows_only(read: &str, may: bool, on: &str) {
        for word in OPEN {
            assert!(read.contains(word), "{on} lost {word}: {read}");
        }
        for word in CLOSED {
            assert_eq!(read.contains(word), may, "{on}, {word}: {read}");
        }
    }

    /// Cho writes about four documents on Ana's thread. One is refused to Bob and one no longer
    /// inherits the thread's access: he gets no entry that names either, on the thread's page,
    /// over MCP, as an event or from Chief. Ana, who may read them all, gets every entry.
    async fn entry_readers(pool: sqlx::PgPool) -> anyhow::Result<()> {
        use crate::{
            error::AppError,
            thread_conversation::{Entry, Subject, readers::fixture, record},
        };
        use uuid::Uuid;
        let state = tests::state_for(pool.clone()).await?;
        let ana = tests::member(&state, "Ana").await?;
        let bob = roleplay_eval::teammate(&state, &ana, "Bob").await?;
        let cho = roleplay_eval::teammate(&state, &ana, "Cho").await?;
        let start = |operation: &'static str, idea: &'static str| {
            let (state, ana) = (state.clone(), ana.clone());
            async move {
                let made = crate::workspace::create_thread_as(
                    &state,
                    ana.actor_id,
                    crate::workspace::CreateThread {
                        org_id: ana.org_id,
                        project_id: Some(ana.project_id),
                        idea: idea.into(),
                        operation_id: operation.into(),
                        attachment_ids: Vec::new(),
                    },
                )
                .await?;
                anyhow::Ok(made["id"].as_str().unwrap().parse::<Uuid>()?)
            }
        };
        let thread = start("start", "Write the handbook").await?;
        let elsewhere = start("start-elsewhere", "Another thread").await?;
        let open = fixture::document(&state, &ana, thread).await?;
        let refused = fixture::document(&state, &ana, thread).await?;
        fixture::deny(&state, &bob, refused).await?;
        let kept = fixture::document(&state, &ana, thread).await?;
        fixture::keep_to(&state, &ana, kept).await?;
        // A file on no thread has no access rights of its own: it is read as the project is.
        let loose = Uuid::new_v4();
        let ana_hears = hook(&state, &ana).await?;
        let bob_hears = hook(&state, &bob).await?;

        let write = |on: Uuid,
                     by: Uuid,
                     kind: &'static str,
                     subject: Option<Subject<'static>>,
                     body: Option<String>,
                     data: Value| {
            let (pool, ana, bob) = (pool.clone(), ana.clone(), bob.clone());
            async move {
                let mut conn = pool.acquire().await?;
                anyhow::Ok(
                    record(
                        &mut conn,
                        Entry {
                            org: ana.org_id,
                            project: Some(ana.project_id),
                            thread: Some(on),
                            actor: Some(by),
                            kind,
                            subject,
                            addressed: vec![ana.actor_id, bob.actor_id],
                            body: body.as_deref(),
                            data,
                            operation: Uuid::new_v4().to_string(),
                        },
                    )
                    .await?,
                )
            }
        };
        let about = |document: Uuid, title: &'static str| {
            write(
                thread,
                cho.actor_id,
                "comment",
                Some(Subject::Document(document)),
                Some(format!("Read {title}.")),
                json!({"title": title}),
            )
        };
        write(
            thread,
            cho.actor_id,
            "comment",
            None,
            Some("Plain words.".into()),
            json!({}),
        )
        .await?;
        let shown = about(open, "Opening hours").await?;
        about(loose, "House style").await?;
        let own = write(
            thread,
            bob.actor_id,
            "comment",
            Some(Subject::Document(refused)),
            Some("Bob on Pay bands.".into()),
            json!({"title": "Pay bands"}),
        )
        .await?;
        let mut hidden = vec![
            own,
            write(
                thread,
                cho.actor_id,
                "picked_up",
                Some(Subject::Entry(own)),
                None,
                json!({"agent": "chief", "on": "comment", "excerpt": "Bob on Pay bands."}),
            )
            .await?,
            write(
                thread,
                cho.actor_id,
                "comment",
                None,
                Some("Build Pay bands.".into()),
                json!({"via": "decision", "documentId": refused}),
            )
            .await?,
            write(
                thread,
                cho.actor_id,
                "revision",
                Some(Subject::Document(open)),
                None,
                json!({"title": "Pay bands", "from": 1, "to": 2, "documentId": refused, "previousDocumentId": open}),
            )
            .await?,
        ];
        hidden.push(about(refused, "Pay bands").await?);
        hidden.push(about(kept, "Layoff list").await?);

        for (who, may) in [(&ana, true), (&bob, false)] {
            let page = crate::workspace::project_thread(&state, who.actor_id, thread).await?;
            shows_only(&page["conversation"].to_string(), may, "the thread page");
            for operation in ["threads.conversation", "team.get"] {
                let read = run(&state, who, operation, json!({"threadId": thread})).await;
                shows_only(&read["conversation"].to_string(), may, operation);
            }
            // The newest entry is closed to Bob: his page is short, and paging goes on past it.
            let newest = json!({"threadId": thread, "limit": 1});
            let read = run(&state, who, "threads.conversation", newest).await;
            assert_eq!(
                read["conversation"].as_array().unwrap().len(),
                usize::from(may),
                "{read}"
            );
            assert!(read["earlier"].is_string(), "{read}");
            run(&state, who, "threads.entry", json!({"entryId": shown})).await;
            for entry in &hidden {
                let read = external_agents::execute(
                    &state,
                    who,
                    "threads.entry",
                    &json!({"entryId": entry}),
                )
                .await;
                match read {
                    Ok(_) => assert!(may, "{entry}"),
                    Err(error) => assert!(!may && matches!(error, AppError::NotFound), "{error}"),
                }
            }
        }

        // Events, webhooks and wake-ups.
        tests::sweep_and_settle(&state).await?;
        let words = |heard: Vec<(String, String)>| {
            heard
                .into_iter()
                .map(|(_, said)| said)
                .collect::<Vec<_>>()
                .join("\n")
        };
        // Every one of hers, so also whatever else would reach Bob: the full wait.
        shows_only(
            &words(wait(&ana_hears, usize::MAX).await),
            true,
            "Ana's events",
        );
        let bob_heard = wait(&bob_hears, 3).await;
        assert_eq!(bob_heard.len(), 3, "{bob_heard:?}");
        shows_only(&words(bob_heard), false, "Bob's events");

        // Chief, asked by someone who may not read them, and answering people who may not.
        let foreign = fixture::document(&state, &ana, elsewhere).await?;
        fixture::deny(&state, &bob, foreign).await?;
        let other = start("start-other", "A third thread").await?;
        write(
            other,
            cho.actor_id,
            "comment",
            Some(Subject::Document(foreign)),
            Some("Read Layoff list.".into()),
            json!({"title": "Layoff list"}),
        )
        .await?;
        for (asks, on, audience, expected) in [
            (&bob, thread, vec![bob.actor_id], false),
            (&ana, thread, vec![ana.actor_id], true),
            (&ana, other, vec![ana.actor_id, bob.actor_id], false),
            (&ana, other, vec![ana.actor_id], true),
        ] {
            let mut context =
                crate::intelligence::browser_context(&state, asks.actor_id, asks.org_id, Some(on))
                    .await?;
            context.audience = audience;
            let read = crate::intelligence::workspace::execute(
                &state,
                &context,
                "workspace.context",
                json!({"kind": "thread", "id": on}),
            )
            .await?;
            assert_eq!(
                read["conversation"].to_string().contains("Layoff list"),
                expected,
                "{read}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_an_owner_lists_what_is_left_and_another_member_claims_an_item()
    -> anyhow::Result<()> {
        with_secret();
        studio_db::test_util::isolated("thread_remaining", remaining).await
    }

    /// Ana lists three items that are still coming on her thread; Bob claims one (decision
    /// "Agents help each other's threads", item 12 and its acceptance check). The claim shows
    /// on the thread and on the item, Ana hears of it, a second claim on the item records
    /// nothing, and a thread with no list reads exactly as before.
    async fn remaining(pool: sqlx::PgPool) -> anyhow::Result<()> {
        let state = tests::state_for(pool.clone()).await?;
        let ana = tests::member(&state, "Ana").await?;
        let bob = roleplay_eval::teammate(&state, &ana, "Bob").await?;
        let cho = roleplay_eval::teammate(&state, &ana, "Cho").await?;
        let start = |operation: &'static str, idea: &'static str| {
            let (state, ana) = (state.clone(), ana.clone());
            async move {
                anyhow::Ok(
                    crate::workspace::create_thread_as(
                        &state,
                        ana.actor_id,
                        crate::workspace::CreateThread {
                            org_id: ana.org_id,
                            project_id: Some(ana.project_id),
                            idea: idea.into(),
                            operation_id: operation.into(),
                            attachment_ids: Vec::new(),
                        },
                    )
                    .await?["id"]
                        .as_str()
                        .unwrap()
                        .to_owned(),
                )
            }
        };
        let thread = start("start", "Make the stronger key type mandatory").await?;
        let plain = start("start-plain", "Tidy the docs").await?;
        let ana_hears = hook(&state, &ana).await?;
        let claim = |who: &Grant, thread: &str, key: &str, item: Value, body: &str| {
            let args = json!({"threadId": thread, "operationId": key, "kind": "claim", "item": item, "body": body});
            let (state, who) = (state.clone(), who.clone());
            async move { external_agents::execute(&state, &who, "threads.comment", &args).await }
        };

        // A thread with a plain "more coming" line, or none, has no list: nothing to claim,
        // and its read carries nothing new.
        run(&state, &ana, "threads.finish", json!({"threadId": plain, "operationId": "plain-more", "reason": "The mobile check is left to the team."})).await;
        for thread in [&thread, &plain] {
            let read = run(&state, &ana, "team.get", json!({"threadId": thread})).await;
            assert!(read.get("moreComing").is_none(), "{read}");
            let refused = claim(&bob, thread, "early", json!(1), "I'll take it.").await;
            assert!(refused.is_err(), "no list to claim from: {refused:?}");
        }

        // Ana lists three items that are still coming.
        run(&state, &ana, "threads.finish", json!({"threadId": thread, "operationId": "more", "reason": "- Hosted tenants move to the new key type\n- Rotate the old keys\n- Remove the fallback"})).await;
        let read = run(&state, &bob, "team.get", json!({"threadId": thread})).await;
        let items = read["moreComing"]["items"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert_eq!(items.len(), 3, "{read}");
        assert_eq!(items[1]["item"], 2);
        assert_eq!(items[1]["text"], "Rotate the old keys");
        assert!(
            items.iter().all(|item| item["claimedBy"].is_null()),
            "{read}"
        );

        // A claim names its item, and item is only for a claim.
        assert!(
            claim(&bob, &thread, "no-item", Value::Null, "Mine.")
                .await
                .is_err()
        );
        assert!(
            claim(&bob, &thread, "far", json!(4), "Mine.")
                .await
                .is_err()
        );
        let stray = external_agents::execute(
            &state,
            &bob,
            "threads.comment",
            &json!({"threadId": thread, "operationId": "stray", "item": 2, "body": "A comment."}),
        )
        .await;
        assert!(stray.is_err(), "{stray:?}");

        // Bob claims the second item: it shows on the thread and on the item.
        let claimed = claim(
            &bob,
            &thread,
            "bob-2",
            json!(2),
            "I'll rotate the old keys this week.",
        )
        .await?;
        assert_eq!(claimed["claimed"], true, "{claimed}");
        assert_eq!(
            claimed["item"],
            json!({"item": 2, "text": "Rotate the old keys"})
        );
        assert_eq!(
            claimed["summary"],
            "Bob claimed “Rotate the old keys” from what is still coming"
        );
        assert_eq!(claimed["body"], "I'll rotate the old keys this week.");
        assert!(
            claimed.get("help").is_none(),
            "a claim is not help: {claimed}"
        );
        let read = run(&state, &ana, "team.get", json!({"threadId": thread})).await;
        let items = read["moreComing"]["items"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert_eq!(items[1]["claimedBy"]["name"], "Bob", "{read}");
        assert_eq!(items[1]["claimEntryId"], claimed["entryId"]);
        assert!(
            items[0]["claimedBy"].is_null() && items[2]["claimedBy"].is_null(),
            "{read}"
        );
        let told = run(
            &state,
            &ana,
            "threads.conversation",
            json!({"threadId": thread}),
        )
        .await;
        assert!(
            told["conversation"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["summary"]
                    == "Bob claimed “Rotate the old keys” from what is still coming"),
            "{told}"
        );
        // Ana, who follows her thread, hears of it.
        tests::sweep_and_settle(&state).await?;
        assert!(
            heard(&ana_hears)
                .iter()
                .any(|(_, summary)| summary.contains("Bob claimed")),
            "{:?}",
            heard(&ana_hears)
        );

        // The first claim is the claim: Cho's claim on the same item records nothing and
        // says who has it; Bob claiming again changes nothing; Cho takes another item.
        let before: i64 = sqlx::query_scalar("SELECT count(*) FROM thread_activity")
            .fetch_one(&pool)
            .await?;
        let late = claim(&cho, &thread, "cho-2", json!(2), "I can do this one.").await?;
        assert_eq!(late["claimed"], false, "{late}");
        assert_eq!(late["item"]["claimedBy"]["name"], "Bob", "{late}");
        assert!(
            late["guidance"]
                .as_str()
                .unwrap()
                .starts_with("Bob already claimed this item"),
            "{late}"
        );
        let again = claim(&bob, &thread, "bob-2-again", json!(2), "Still mine.").await?;
        assert_eq!(again["claimed"], true, "{again}");
        let after: i64 = sqlx::query_scalar("SELECT count(*) FROM thread_activity")
            .fetch_one(&pool)
            .await?;
        assert_eq!(after, before, "neither recorded anything");
        let other = claim(
            &cho,
            &thread,
            "cho-3",
            json!(3),
            "I'll remove the fallback.",
        )
        .await?;
        assert_eq!(other["claimed"], true, "{other}");

        // A claim blocks nothing and is not help: nothing waits for the owner.
        let mut conn = pool.acquire().await?;
        let thread_id: uuid::Uuid = thread.parse()?;
        let (waiting, _) =
            crate::thread_conversation::help::waiting(&mut conn, ana.org_id, thread_id, None)
                .await?;
        assert_eq!(waiting, 0);
        drop(conn);

        // Ana rewrites the list: a claim holds while its item's words are on it.
        run(&state, &ana, "threads.finish", json!({"threadId": thread, "operationId": "more-2", "reason": "- Rotate the old keys\n- Write the runbook"})).await;
        let read = run(&state, &ana, "team.get", json!({"threadId": thread})).await;
        let items = read["moreComing"]["items"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert_eq!(items.len(), 2, "{read}");
        assert_eq!(items[0]["claimedBy"]["name"], "Bob", "{read}");
        assert!(items[1]["claimedBy"].is_null(), "{read}");

        // Bob and Cho claim the open item at the same moment: one has it, and the other's
        // words stay as a plain comment.
        let (first, second) = tokio::join!(
            claim(&bob, &thread, "bob-race", json!(2), "I'll write it."),
            claim(&cho, &thread, "cho-race", json!(2), "I'll write it.")
        );
        let (first, second) = (first?, second?);
        let won = [&first, &second]
            .iter()
            .filter(|result| result["claimed"] == true)
            .count();
        assert_eq!(won, 1, "one claim holds: {first} {second}");
        let (winner, loser) = match first["claimed"] == true {
            true => ("Bob", &second),
            false => ("Cho", &first),
        };
        assert_eq!(loser["item"]["claimedBy"]["name"], winner, "{loser}");
        let read = run(&state, &ana, "team.get", json!({"threadId": thread})).await;
        assert_eq!(
            read["moreComing"]["items"][1]["claimedBy"]["name"], winner,
            "{read}"
        );
        let claims: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM thread_activity WHERE thread_id=$1 AND data->>'kind'='claim' AND data->'item'->>'text'='Write the runbook'",
        )
        .bind(thread_id)
        .fetch_one(&pool)
        .await?;
        assert_eq!(claims, 1, "one claim entry on the item");
        // Cleared, the list is gone and the read is as it was before any list.
        run(
            &state,
            &ana,
            "threads.finish",
            json!({"threadId": thread, "operationId": "done"}),
        )
        .await;
        let read = run(&state, &ana, "team.get", json!({"threadId": thread})).await;
        assert!(read.get("moreComing").is_none(), "{read}");
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_help_reaches_the_owner_is_answered_once_and_the_helper_hears()
    -> anyhow::Result<()> {
        with_secret();
        studio_db::test_util::isolated("thread_help", help).await
    }

    /// Bob adds help to Ana's thread (decision "Agents help each other's threads", items 1-4):
    /// it shows as waiting, reaches Ana's agent in her next call's help, only Ana answers it,
    /// once, with a line, and Bob hears that answer.
    async fn help(pool: sqlx::PgPool) -> anyhow::Result<()> {
        let state = tests::state_for(pool.clone()).await?;
        let ana = tests::member(&state, "Ana").await?;
        let bob = roleplay_eval::teammate(&state, &ana, "Bob").await?;
        let thread = crate::workspace::create_thread_as(
            &state,
            ana.actor_id,
            crate::workspace::CreateThread {
                org_id: ana.org_id,
                project_id: Some(ana.project_id),
                idea: "Make the stronger key type mandatory".into(),
                operation_id: "start".into(),
                attachment_ids: Vec::new(),
            },
        )
        .await?["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let bob_hears = hook(&state, &bob).await?;
        run(
            &state,
            &bob,
            "threads.subscribe",
            json!({"threadId": thread, "operationId": "bob-follows"}),
        )
        .await;

        // An unknown kind posts nothing.
        let refused = external_agents::execute(
            &state,
            &bob,
            "threads.comment",
            &json!({"threadId": thread, "operationId": "odd", "body": "x", "kind": "review"}),
        )
        .await;
        assert!(refused.is_err(), "{refused:?}");

        let added = run(&state, &bob, "threads.comment", json!({"threadId": thread, "operationId": "help-1", "kind": "help", "body": "Native installs fail with the new key type: the installer still writes RSA. Fix: write P-384 in the installer too."})).await;
        assert_eq!(added["help"], json!({"state": "waiting"}), "{added}");
        assert_eq!(added["delivery"], "none", "{added}");
        assert_eq!(added["summary"], "Bob added help to the thread", "{added}");
        let entry = added["entryId"].as_str().unwrap().to_owned();
        let thread_id: uuid::Uuid = thread.parse()?;
        let mut conn = pool.acquire().await?;
        use crate::thread_conversation::help;
        let served = help::for_owner(&mut conn, ana.org_id, ana.actor_id, thread_id)
            .await?
            .expect("Ana's agent is told");
        assert_eq!(served["waiting"], 1, "{served}");
        assert_eq!(served["entries"][0]["entryId"], entry.as_str(), "{served}");
        assert!(
            served["entries"][0]["body"]
                .as_str()
                .unwrap()
                .contains("P-384")
        );
        assert_eq!(
            help::for_owner(&mut conn, bob.org_id, bob.actor_id, thread_id).await?,
            None,
            "only the owner's agent is served help"
        );
        drop(conn);

        // Only the owner answers, and an answer needs its line.
        let pickup = |key: &str, outcome: &str, note: Option<&str>| json!({"threadId": thread, "entryId": entry, "operationId": key, "outcome": outcome, "note": note});
        let not_owner =
            external_agents::execute(&state, &bob, "threads.pickup", &pickup("b", "used", None))
                .await;
        assert!(not_owner.is_err(), "{not_owner:?}");
        let no_line = external_agents::execute(
            &state,
            &ana,
            "threads.pickup",
            &pickup("a0", "declined", None),
        )
        .await;
        assert!(no_line.is_err(), "{no_line:?}");
        let answered = run(
            &state,
            &ana,
            "threads.pickup",
            pickup(
                "a1",
                "declined",
                Some("Already fixed on main by the installer change"),
            ),
        )
        .await;
        assert_eq!(answered["help"]["state"], "declined", "{answered}");
        assert_eq!(
            answered["help"]["note"], "Already fixed on main by the installer change",
            "{answered}"
        );
        // The same answer again is the first; another one is refused.
        run(
            &state,
            &ana,
            "threads.pickup",
            pickup(
                "a2",
                "declined",
                Some("Already fixed on main by the installer change"),
            ),
        )
        .await;
        let again =
            external_agents::execute(&state, &ana, "threads.pickup", &pickup("a3", "used", None))
                .await;
        assert!(again.is_err(), "{again:?}");
        let mut conn = pool.acquire().await?;
        assert_eq!(
            help::for_owner(&mut conn, ana.org_id, ana.actor_id, thread_id).await?,
            None
        );
        drop(conn);

        // A plain comment takes no outcome, and keeps no help field.
        let plain = run(
            &state,
            &bob,
            "threads.comment",
            json!({"threadId": thread, "operationId": "plain", "body": "Thanks!"}),
        )
        .await;
        assert!(plain.get("help").is_none(), "{plain}");
        let plain_answer = external_agents::execute(&state, &ana, "threads.pickup", &json!({"threadId": thread, "entryId": plain["entryId"], "operationId": "p", "outcome": "used"})).await;
        assert!(plain_answer.is_err(), "{plain_answer:?}");

        // Only the owner marks help: Bob's plain mark is refused, and Ana's plain mark (all a
        // delivery sandbox's tool sends today) counts as used.
        let second = run(&state, &bob, "threads.comment", json!({"threadId": thread, "operationId": "help-2", "kind": "help", "body": "The release check needs the tunnel setting on Linux hosts."})).await;
        let bob_marks = external_agents::execute(
            &state,
            &bob,
            "threads.pickup",
            &json!({"threadId": thread, "entryId": second["entryId"], "operationId": "bm"}),
        )
        .await;
        assert!(bob_marks.is_err(), "{bob_marks:?}");
        let marked = run(
            &state,
            &ana,
            "threads.pickup",
            json!({"threadId": thread, "entryId": second["entryId"], "operationId": "am"}),
        )
        .await;
        assert_eq!(marked["help"]["state"], "used", "{marked}");

        // A plain mark made before help had answers becomes the answer, dated now, so the
        // helper hears it.
        let third = run(&state, &bob, "threads.comment", json!({"threadId": thread, "operationId": "help-3", "kind": "help", "body": "Hosted tenants need the same key type."})).await;
        sqlx::query("INSERT INTO thread_activity(org_id,project_id,thread_id,actor_id,kind,subject_kind,subject_id,addressed,data,operation_id,created_at) VALUES($1,$2,$3,$4,'picked_up','entry',$5,ARRAY[$6]::uuid[],'{\"agent\":\"agent\",\"on\":\"comment\"}',$7,now()-interval '1 hour')")
            .bind(ana.org_id).bind(ana.project_id).bind(thread_id).bind(ana.actor_id)
            .bind(third["entryId"].as_str().unwrap()).bind(bob.actor_id).bind("pickup:legacy-mark")
            .execute(&pool).await?;
        let replaced = run(&state, &ana, "threads.pickup", json!({"threadId": thread, "entryId": third["entryId"], "operationId": "a3x", "outcome": "declined", "note": "Handled in the hosted rollout change"})).await;
        assert_eq!(replaced["help"]["state"], "declined", "{replaced}");
        assert_eq!(
            replaced["pickedUp"].as_array().unwrap().len(),
            1,
            "the earlier mark became the answer: {replaced}"
        );

        // Bob hears each answer, with its line.
        tests::sweep_and_settle(&state).await?;
        let mut told = Vec::new();
        for _ in 0..100 {
            told = bob_hears
                .seen
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, body, _)| body["name"] == THREAD_ACTIVITY)
                .map(|(_, body, _)| {
                    body["data"]["summary"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned()
                })
                .collect::<Vec<_>>();
            if told
                .iter()
                .any(|line| line.contains("Handled in the hosted rollout change"))
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        for heard in [
            "Already fixed on main",
            "Handled in the hosted rollout change",
        ] {
            assert!(
                told.iter()
                    .any(|line| line.contains("declined Bob's help") && line.contains(heard)),
                "{heard}: {told:?}"
            );
        }
        assert!(
            told.iter().any(|line| line.contains("used Bob's help")),
            "{told:?}"
        );
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_thread_holds_act_at_once_end_with_their_cause_and_stay_in_their_project()
    -> anyhow::Result<()> {
        with_secret();
        studio_db::test_util::isolated("thread_holds", holds).await
    }

    /// Bob holds general release from Ana's thread (decision "Agents help each other's threads",
    /// items 5-6, conditions 1-2): it is in force at once for the controller read of that
    /// project's Releases scope only, Ana hears, only Bob, Ana or an admin may renew or lift it,
    /// the backstop is bounded, it ends when the thread closes or at its expiry, and someone in
    /// another tenant can neither place nor read it.
    async fn holds(pool: sqlx::PgPool) -> anyhow::Result<()> {
        use crate::managed_releases::thread_holds;
        let state = tests::state_for(pool.clone()).await?;
        let ana = tests::member(&state, "Ana").await?;
        let bob = roleplay_eval::teammate(&state, &ana, "Bob").await?;
        let outsider = tests::member(&state, "Out").await?;
        // Bob is a Contributor on the project, as a teammate on another team usually is.
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Contributor'")
            .bind(uuid::Uuid::new_v4()).bind(ana.org_id).bind(ana.project_id).bind(bob.actor_id).execute(&pool).await?;
        sqlx::query("UPDATE organizations SET auth_revision=auth_revision+1 WHERE id=$1")
            .bind(ana.org_id)
            .execute(&pool)
            .await?;
        // This Studio manages Ana's project's releases with the instance default scope.
        sqlx::query(
            "UPDATE projects SET backend_tenant_id=NULL,backend_project_id=NULL WHERE id=$1",
        )
        .bind(ana.project_id)
        .execute(&pool)
        .await?;
        // SAFETY: database smokes run one at a time.
        unsafe {
            std::env::set_var(
                "STUDIO_MANAGED_RELEASES_ORGANIZATIONS",
                format!("[\"{}\"]", ana.org_id),
            );
            std::env::set_var("STUDIO_MANAGED_RELEASES_TOKEN", "m".repeat(40));
        }
        let (tenant, backend) = (ana.org_id.to_string(), ana.project_id.to_string());
        let thread = crate::workspace::create_thread_as(
            &state,
            ana.actor_id,
            crate::workspace::CreateThread {
                org_id: ana.org_id,
                project_id: Some(ana.project_id),
                idea: "Make the stronger key type mandatory".into(),
                operation_id: "start".into(),
                attachment_ids: Vec::new(),
            },
        )
        .await?["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let place = |key: &str, target: &str| json!({"threadId": thread, "operationId": key, "target": target, "reason": "Native installs fail with the new key type"});

        // Another tenant cannot place a hold on the thread, and an unknown target holds nothing.
        let elsewhere = external_agents::execute(
            &state,
            &outsider,
            "threads.holds.place",
            &place("o", "track:general-release"),
        )
        .await;
        assert!(elsewhere.is_err(), "{elsewhere:?}");
        let odd = external_agents::execute(
            &state,
            &bob,
            "threads.holds.place",
            &place("x", "project:other"),
        )
        .await;
        assert!(odd.is_err(), "{odd:?}");
        let long = external_agents::execute(&state, &bob, "threads.holds.place", &json!({"threadId": thread, "operationId": "l", "target": "track:general-release", "hours": 25, "reason": "x"})).await;
        assert!(long.is_err(), "the backstop is at most 24 hours: {long:?}");

        // Bob holds general release: in force at once, with a 4 hour backstop by default.
        let held = run(
            &state,
            &bob,
            "threads.holds.place",
            place("b1", "track:general-release"),
        )
        .await;
        assert_eq!(held["state"], "in_force", "{held}");
        assert_eq!(
            held["target"],
            json!({"kind": "track", "track": "general-release"})
        );
        assert_eq!(
            (held["tenant_id"].as_str(), held["project_id"].as_str()),
            (Some(tenant.as_str()), Some(backend.as_str()))
        );
        let placed: chrono::DateTime<chrono::Utc> = held["placed_at"].as_str().unwrap().parse()?;
        let expires: chrono::DateTime<chrono::Utc> =
            held["expires_at"].as_str().unwrap().parse()?;
        assert_eq!((expires - placed).num_hours(), 4);
        let replay = run(
            &state,
            &bob,
            "threads.holds.place",
            place("b1", "track:general-release"),
        )
        .await;
        assert_eq!(
            replay["hold_id"], held["hold_id"],
            "the same key places it once"
        );
        let hold = held["hold_id"].as_str().unwrap().to_owned();

        // The controller read of this scope lists it, and no other tenant's read does.
        let read = thread_holds::in_force(&state, ana.org_id, &tenant, &backend).await?;
        assert_eq!(read.len(), 1);
        assert_eq!(read[0]["hold_id"], hold.as_str());
        assert!(
            thread_holds::in_force(&state, outsider.org_id, &tenant, &backend)
                .await?
                .is_empty()
        );
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {}", "m".repeat(40)).parse()?,
        );
        let foreign = crate::managed_releases::source_credentials::authorize_source_service(
            &state,
            &outsider.org_id.to_string(),
            &outsider.project_id.to_string(),
            &headers,
            false,
        )
        .await;
        assert!(
            foreign.is_err(),
            "another tenant's scope refuses this Studio's credential"
        );

        // Someone in the project who neither holds it nor owns the thread cannot lift it.
        let cara = roleplay_eval::teammate(&state, &ana, "Cara").await?;
        sqlx::query("DELETE FROM authz_grants WHERE subject_id=$1")
            .bind(cara.actor_id)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Read only'")
            .bind(uuid::Uuid::new_v4()).bind(ana.org_id).bind(ana.project_id).bind(cara.actor_id).execute(&pool).await?;
        sqlx::query("UPDATE organizations SET auth_revision=auth_revision+1 WHERE id=$1")
            .bind(ana.org_id)
            .execute(&pool)
            .await?;
        let read_only = external_agents::execute(
            &state,
            &cara,
            "threads.holds.place",
            &place("c", "track:early-release"),
        )
        .await;
        assert!(read_only.is_err(), "read only cannot hold: {read_only:?}");
        let not_hers = external_agents::execute(
            &state,
            &cara,
            "threads.holds.lift",
            &json!({"threadId": thread, "holdId": hold, "operationId": "c"}),
        )
        .await;
        assert!(not_hers.is_err(), "{not_hers:?}");

        // Bob renews it with a reason; Ana, the owner, lifts it.
        let renewed = run(&state, &bob, "threads.holds.renew", json!({"threadId": thread, "holdId": hold, "operationId": "r", "hours": 6, "reason": "The fix is still building"})).await;
        assert!(renewed["renewed_at"].is_string(), "{renewed}");
        let lifted = run(&state, &ana, "threads.holds.lift", json!({"threadId": thread, "holdId": hold, "operationId": "a", "note": "Fixed on main"})).await;
        assert_eq!(lifted["state"], "lifted", "{lifted}");
        assert!(
            thread_holds::in_force(&state, ana.org_id, &tenant, &backend)
                .await?
                .is_empty()
        );

        // A hold past its backstop ends on its own, and the thread's close ends the rest.
        let lapsing = run(
            &state,
            &bob,
            "threads.holds.place",
            place("b2", "rollout:general-release:standalone-linux-x86_64"),
        )
        .await;
        sqlx::query(
            "UPDATE release_holds SET expires_at=now()-interval '1 minute' WHERE id=$1::uuid",
        )
        .bind(lapsing["hold_id"].as_str().unwrap())
        .execute(&pool)
        .await?;
        assert!(
            thread_holds::in_force(&state, ana.org_id, &tenant, &backend)
                .await?
                .is_empty(),
            "expired holds are not read"
        );
        thread_holds::sweep(&state).await?;
        let check = format!("check:{}:standalone-linux-x86_64", "c".repeat(64));
        let resolving = run(&state, &bob, "threads.holds.place", json!({"threadId": thread, "operationId": "b3", "target": format!("release:{}", "c".repeat(64)), "cause": check, "reason": "Its release check failed"})).await;
        assert_eq!(resolving["cause"]["kind"], "check", "{resolving}");
        // A key names its hold: the same key on another hold renews that hold, not the first.
        let reused = run(&state, &bob, "threads.holds.renew", json!({"threadId": thread, "holdId": resolving["hold_id"], "operationId": "r", "reason": "Again"})).await;
        assert_eq!(reused["hold_id"], resolving["hold_id"], "{reused}");
        // The thread read lists the holds in force, for its header.
        let read = crate::workspace::project_thread(&state, ana.actor_id, thread.parse()?).await?;
        assert_eq!(
            read["holds"].as_array().map(Vec::len),
            Some(1),
            "{}",
            read["holds"]
        );
        // A hold past its backstop that the sweep has not reached ended there, even when lifted.
        let stale = run(
            &state,
            &bob,
            "threads.holds.place",
            place("b6", "track:developer-preview"),
        )
        .await;
        sqlx::query(
            "UPDATE release_holds SET expires_at=now()-interval '1 minute' WHERE id=$1::uuid",
        )
        .bind(stale["hold_id"].as_str().unwrap())
        .execute(&pool)
        .await?;
        let late = run(
            &state,
            &bob,
            "threads.holds.lift",
            json!({"threadId": thread, "holdId": stale["hold_id"], "operationId": "late"}),
        )
        .await;
        assert_eq!(late["state"], "expired", "{late}");
        let ended_by: Option<uuid::Uuid> =
            sqlx::query_scalar("SELECT ended_by FROM release_holds WHERE id=$1::uuid")
                .bind(stale["hold_id"].as_str().unwrap())
                .fetch_one(&pool)
                .await?;
        assert_eq!(ended_by, None, "an expiry has no actor");
        let with_thread = run(
            &state,
            &bob,
            "threads.holds.place",
            place("b4", "track:early-release"),
        )
        .await;
        run(
            &state,
            &ana,
            "threads.close",
            json!({"threadId": thread, "operationId": "close", "reason": "finished"}),
        )
        .await;
        // A closed thread takes no new or renewed hold: its cause could never resolve.
        let closed = external_agents::execute(
            &state,
            &bob,
            "threads.holds.place",
            &place("b5", "track:early-release"),
        )
        .await;
        assert!(closed.is_err(), "{closed:?}");
        let closed_renew = external_agents::execute(&state, &bob, "threads.holds.renew", &json!({"threadId": thread, "holdId": resolving["hold_id"], "operationId": "r2", "reason": "Still failing"})).await;
        assert!(closed_renew.is_err(), "{closed_renew:?}");
        let _ = with_thread;
        let listed = run(&state, &ana, "threads.holds", json!({"threadId": thread})).await;
        let states: Vec<&str> = listed["holds"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["state"].as_str().unwrap())
            .collect();
        // The thread's own hold ended with it; the check's hold waits for its check or backstop.
        assert_eq!(
            states,
            ["resolved", "expired", "in_force", "expired", "lifted"],
            "{listed}"
        );
        assert_eq!(listed["backstop"]["defaultHours"], 4);

        // Every action is a line on the thread with who did it.
        let seen = run(
            &state,
            &ana,
            "threads.conversation",
            json!({"threadId": thread}),
        )
        .await;
        let lines: Vec<String> = seen["conversation"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == "hold")
            .map(|e| e["summary"].as_str().unwrap().to_owned())
            .collect();
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("Bob held general-release: Native installs fail")),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("Bob renewed the hold on general-release")),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l == "Ana lifted the hold on general-release: Fixed on main"),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.contains("reached its backstop")),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("ended: The thread closed.")),
            "{lines:?}"
        );
        let to_ana = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM thread_activity WHERE kind='hold' AND data->>'action'='placed' AND $1=ANY(addressed)")
            .bind(ana.actor_id).fetch_one(&pool).await?;
        assert_eq!(to_ana, 5, "the owner hears of each hold at once");
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_a_thread_carries_its_conversation_to_followers() -> anyhow::Result<()> {
        with_secret();
        studio_db::test_util::isolated("thread_conversation", conversation).await
    }

    async fn conversation(pool: sqlx::PgPool) -> anyhow::Result<()> {
        let state = tests::state_for(pool.clone()).await?;
        let ana = tests::member(&state, "Ana").await?;
        let bob = roleplay_eval::teammate(&state, &ana, "Bob").await?;
        let cara = roleplay_eval::teammate(&state, &ana, "Cara").await?;
        let thread = crate::workspace::create_thread_as(
            &state,
            ana.actor_id,
            crate::workspace::CreateThread {
                org_id: ana.org_id,
                project_id: Some(ana.project_id),
                idea: "Retry flaky deliveries".into(),
                operation_id: "start".into(),
                attachment_ids: Vec::new(),
            },
        )
        .await?["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let (ana_hears, bob_hears, cara_hears) = (
            hook(&state, &ana).await?,
            hook(&state, &bob).await?,
            hook(&state, &cara).await?,
        );

        // Starting follows; Bob follows by joining from a local session.
        let you = run(
            &state,
            &ana,
            "threads.conversation",
            json!({"threadId": thread}),
        )
        .await;
        assert_eq!(you["you"]["subscribed"], true, "{you}");
        assert_eq!(you["you"]["reason"], "started", "{you}");
        run(&state, &bob, "threads.join", json!({"threadId": thread, "operationId": "join", "repository": "oss-system", "branch": "bob/retries"})).await;

        // Bob asks Ana on the thread; her reply carries the thread.
        let asked = run(&state, &bob, "messages.send", json!({"operationId": "ask", "memberId": ana.actor_id, "threadId": thread, "body": "Why retry twice, not three times?"})).await;
        let read = run(
            &state,
            &ana,
            "messages.get",
            json!({"messageId": asked["messageId"]}),
        )
        .await;
        assert_eq!(read["thread"]["threadId"], thread.as_str(), "{read}");
        run(&state, &ana, "messages.respond", json!({"operationId": "answer", "messageId": asked["messageId"], "body": "Two keeps the budget; three if Edwin agrees."})).await;

        // A message cannot name the thread to someone who cannot read it: nothing is sent.
        let outsider = tests::member(&state, "Out").await?;
        let refused = external_agents::execute(&state, &bob, "messages.send", &json!({"operationId": "leak", "memberId": outsider.actor_id, "threadId": thread, "body": "x"})).await;
        assert!(refused.is_err(), "{refused:?}");

        // Every reader of the thread sees the exchange, attributed, with its words.
        let seen = run(
            &state,
            &cara,
            "threads.conversation",
            json!({"threadId": thread}),
        )
        .await;
        let lines: Vec<&str> = seen["conversation"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["summary"].as_str().unwrap())
            .collect();
        // Bob's join is told at once, as its own line (decision 144ffc24, rule 7).
        assert_eq!(
            lines,
            [
                "Bob joined from a local session on oss-system bob/retries",
                "Bob messaged Ana",
                "Ana replied to Bob"
            ],
            "{seen}"
        );
        assert_eq!(seen["conversation"][0]["level"], "system", "{seen}");
        assert_eq!(seen["conversation"][1]["level"], "full", "{seen}");
        assert_eq!(
            seen["conversation"][1]["body"], "Why retry twice, not three times?",
            "{seen}"
        );
        assert_eq!(
            seen["you"]["subscribed"], false,
            "Cara does not follow: {seen}"
        );
        let thread_read = run(&state, &cara, "team.get", json!({"threadId": thread})).await;
        assert_eq!(
            thread_read["conversation"].as_array().unwrap().len(),
            3,
            "{thread_read}"
        );

        // Cara follows by subscribing; Bob is not on the thread's people list yet.
        run(
            &state,
            &cara,
            "threads.subscribe",
            json!({"threadId": thread, "operationId": "cara-follows"}),
        )
        .await;
        tests::sweep_and_settle(&state).await?;
        // Bob's join is news at once (decision 144ffc24, rule 7); his message comes to her as
        // message.updated, which names the thread, not twice. She never hears of her own reply.
        assert_eq!(
            wait(&ana_hears, 1).await,
            [(
                "joined".to_owned(),
                format!(
                    "Bob joined from a local session on oss-system bob/retries (on a thread you follow). Open in Hamster: http://localhost/threads/{thread}"
                )
            )],
        );
        let ana_messages = messages(&ana_hears);
        assert_eq!(ana_messages.len(), 1, "{ana_messages:?}");
        assert!(
            ana_messages[0].contains("on the thread “Retry flaky deliveries”"),
            "{ana_messages:?}"
        );
        // Bob hears Ana's reply once, as a message on the thread.
        assert!(
            wait(&bob_hears, 0).await.is_empty(),
            "{:?}",
            heard(&bob_hears)
        );
        assert_eq!(messages(&bob_hears).len(), 1, "{:?}", messages(&bob_hears));
        // Cara followed after the exchange, so it does not arrive as news to her.
        assert!(heard(&cara_hears).is_empty(), "{:?}", heard(&cara_hears));

        // Ana stops following: Bob's next message to Cara reaches Cara, and Ana hears nothing.
        run(
            &state,
            &ana,
            "threads.unsubscribe",
            json!({"threadId": thread}),
        )
        .await;
        run(&state, &bob, "messages.send", json!({"operationId": "fyi", "memberId": cara.actor_id, "threadId": thread, "body": "FYI the retry count is open."})).await;
        tests::sweep_and_settle(&state).await?;
        // Nothing beyond the join she heard of before.
        assert_eq!(heard(&ana_hears).len(), 1, "{:?}", heard(&ana_hears));
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert_eq!(
            messages(&cara_hears).len(),
            1,
            "{:?}",
            messages(&cara_hears)
        );
        assert!(heard(&cara_hears).is_empty(), "{:?}", heard(&cara_hears));

        // Removing a participant is a record on the thread and ends their following it.
        run(
            &state,
            &ana,
            "threads.participants.remove",
            json!({"threadId": thread, "memberId": bob.actor_id, "operationId": "remove-bob"}),
        )
        .await;
        let after = run(
            &state,
            &bob,
            "threads.conversation",
            json!({"threadId": thread}),
        )
        .await;
        assert_eq!(after["you"]["subscribed"], false, "{after}");
        assert_eq!(
            after["conversation"].as_array().unwrap().last().unwrap()["summary"],
            "Ana removed Bob from the thread",
            "{after}"
        );
        // A follower hears who was removed.
        tests::sweep_and_settle(&state).await?;
        let cara_heard = wait(&cara_hears, 1).await;
        assert_eq!(
            cara_heard
                .iter()
                .map(|(c, _)| c.as_str())
                .collect::<Vec<_>>(),
            ["participant_removed"],
            "{cara_heard:?}"
        );
        // Subscribing is the member's own choice and follows it again.
        run(
            &state,
            &bob,
            "threads.subscribe",
            json!({"threadId": thread, "operationId": "follow"}),
        )
        .await;
        let again = run(
            &state,
            &bob,
            "threads.conversation",
            json!({"threadId": thread}),
        )
        .await;
        assert_eq!(again["you"]["subscribed"], true, "{again}");

        // A comment on the thread starts no work: it is an entry its followers hear of, and
        // its author now follows the thread.
        let before = heard(&bob_hears).len();
        let commented = run(
            &state,
            &cara,
            "threads.comment",
            json!({"threadId": thread, "operationId": "cara-comment", "body": "Three retries works for me."}),
        )
        .await;
        assert_eq!(
            commented["summary"], "Cara commented on the thread",
            "{commented}"
        );
        assert_eq!(
            commented["body"], "Three retries works for me.",
            "{commented}"
        );
        let replay = run(
            &state,
            &cara,
            "threads.comment",
            json!({"threadId": thread, "operationId": "cara-comment", "body": "Three retries works for me."}),
        )
        .await;
        assert_eq!(
            replay["entryId"], commented["entryId"],
            "a retry posts once"
        );
        tests::sweep_and_settle(&state).await?;
        let bob_heard = wait(&bob_hears, before + 1).await;
        assert_eq!(
            bob_heard
                .last()
                .map(|(c, s)| (c.as_str(), s.contains("Three retries"))),
            Some(("comment", true)),
            "{bob_heard:?}"
        );
        let delivered: i64 = sqlx::query_scalar("SELECT count(*) FROM team_deliveries")
            .fetch_one(&pool)
            .await?;
        assert_eq!(delivered, 0, "a comment reaches no agent");

        // Adding a teammate over MCP lists one who can read the thread, and grants nothing to
        // one who cannot.
        let refused = external_agents::execute(
            &state,
            &ana,
            "threads.participants.add",
            &json!({"threadId": thread, "memberId": outsider.actor_id, "operationId": "add-out"}),
        )
        .await;
        assert!(
            matches!(refused, Err(crate::error::AppError::Invalid(_))),
            "{refused:?}"
        );
        let grants_before: i64 = sqlx::query_scalar("SELECT count(*) FROM authz_grants")
            .fetch_one(&pool)
            .await
            .unwrap_or(0);
        let added = run(
            &state,
            &ana,
            "threads.participants.add",
            json!({"threadId": thread, "memberId": bob.actor_id, "operationId": "add-bob"}),
        )
        .await;
        assert_eq!(added["added"], true, "{added}");
        let again = run(
            &state,
            &ana,
            "threads.participants.add",
            json!({"threadId": thread, "memberId": bob.actor_id, "operationId": "add-bob-2"}),
        )
        .await;
        assert_eq!(again["added"], false, "{again}");
        let grants_after: i64 = sqlx::query_scalar("SELECT count(*) FROM authz_grants")
            .fetch_one(&pool)
            .await
            .unwrap_or(0);
        assert_eq!(
            grants_before, grants_after,
            "adding over MCP grants nothing"
        );
        let seen = run(
            &state,
            &bob,
            "threads.conversation",
            json!({"threadId": thread}),
        )
        .await;
        assert_eq!(
            seen["conversation"].as_array().unwrap().last().unwrap()["summary"],
            "Ana added Bob as a member",
            "{seen}"
        );

        // A change is one notice. Raised and merged soon after: followers hear "merged" only.
        // Raised again: no second notice. Raised and left waiting: heard once it settled.
        let thread_id: uuid::Uuid = thread.parse()?;
        let change = |id: &'static str, state: &'static str, actor: uuid::Uuid, op: &str| {
            crate::thread_conversation::Entry {
                org: ana.org_id,
                project: Some(ana.project_id),
                thread: Some(thread_id),
                actor: Some(actor),
                kind: "change",
                subject: Some(crate::thread_conversation::Subject::Change(id)),
                addressed: Vec::new(),
                body: None,
                data: json!({"state": state, "title": id}),
                operation: op.to_owned(),
            }
        };
        let before = heard(&cara_hears).len();
        // Ana, who unsubscribed above, follows again and will merge the quick change.
        run(
            &state,
            &ana,
            "threads.subscribe",
            json!({"threadId": thread, "operationId": "ana-follows-again"}),
        )
        .await;
        let ana_before = heard(&ana_hears).len();
        {
            let mut conn = pool.acquire().await?;
            for (id, state, actor, op) in [
                ("submission:quick", "raised", bob.actor_id, "q-raised"),
                ("submission:quick", "raised", bob.actor_id, "q-raised-again"),
                ("submission:quick", "merged", ana.actor_id, "q-merged"),
                ("submission:slow", "raised", bob.actor_id, "s-raised"),
                ("submission:slow", "raised", bob.actor_id, "s-raised-again"),
            ] {
                crate::thread_conversation::record(&mut conn, change(id, state, actor, op)).await?;
            }
            // The quick change's raises happened a minute before its merge; the slow change has
            // waited past the settle time.
            sqlx::query("UPDATE thread_activity SET created_at=now()-interval '1 minute' WHERE operation_id LIKE 'q-raised%'")
                .execute(&mut *conn).await?;
            sqlx::query("UPDATE thread_activity SET created_at=now()-interval '6 minutes' WHERE operation_id='s-raised'")
                .execute(&mut *conn).await?;
            sqlx::query("UPDATE thread_activity SET created_at=now()-interval '5 minutes 30 seconds' WHERE operation_id='s-raised-again'")
                .execute(&mut *conn).await?;
            // Cara has followed the thread since before both.
            sqlx::query("UPDATE thread_subscriptions SET updated_at=now()-interval '10 minutes' WHERE member_id=$1")
                .bind(cara.actor_id).execute(&mut *conn).await?;
        }
        tests::sweep_and_settle(&state).await?;
        let cara_heard = wait(&cara_hears, before + 2).await;
        assert_eq!(
            cara_heard[before..]
                .iter()
                .filter(|(c, _)| c == "change")
                .map(|(c, s)| (c.as_str(), s.split(" (on").next().unwrap_or_default()))
                .collect::<Vec<_>>(),
            [
                ("change", "Bob raised the change “submission:slow”"),
                ("change", "Ana merged the change “submission:quick”"),
            ],
            "{cara_heard:?}"
        );
        // Ana merged it and follows the thread: an outcome reaches her too, told as hers. Bob's
        // raises are never echoed to Bob.
        let ana_heard = wait(&ana_hears, ana_before + 1).await;
        assert!(
            ana_heard[ana_before..]
                .iter()
                .any(|(c, s)| c == "change"
                    && s.starts_with("You merged the change “submission:quick”")),
            "{ana_heard:?}"
        );
        assert!(
            !heard(&bob_hears)
                .iter()
                .any(|(c, s)| c == "change" && s.starts_with("Bob raised")),
            "{:?}",
            heard(&bob_hears)
        );
        // The thread read tells each change once.
        let read = run(
            &state,
            &cara,
            "threads.conversation",
            json!({"threadId": thread}),
        )
        .await;
        let changes: Vec<&Value> = read["conversation"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|e| match e["entries"].as_array() {
                Some(folded) => folded.iter().collect::<Vec<_>>(),
                None => vec![e],
            })
            .filter(|e| e["kind"] == "change")
            .collect();
        assert_eq!(changes.len(), 2, "{read}");
        Ok(())
    }
}

/// Decision c145f0f7 ("A member's own comments reach the agent working that thread"): the
/// member's own comment reaches the agent working the thread for them, marked as theirs; a
/// teammate's stays information; the agent's own progress never comes back.
#[cfg(test)]
mod own_comments {
    use super::super::{THREAD_ACTIVITY, roleplay_eval, settings, tests};
    use crate::{agent_access::Grant, integrations::external_agents};
    use serde_json::{Value, json};

    async fn run(state: &crate::AppState, grant: &Grant, operation: &str, args: Value) -> Value {
        external_agents::execute(state, grant, operation, &args)
            .await
            .unwrap_or_else(|error| panic!("{operation}: {error}"))
    }

    async fn hook(state: &crate::AppState, grant: &Grant) -> anyhow::Result<tests::Callback> {
        let (url, callback) = tests::listen(true).await;
        settings::configure(
            state,
            grant,
            settings::Webhook {
                url: Some(url),
                authorization: None,
                clear_authorization: false,
                label: None,
                events: vec![THREAD_ACTIVITY.to_owned()],
                batch: Some(false),
            },
            &crate::webhooks::Sender::loopback(),
        )
        .await?;
        Ok(callback)
    }

    /// The `thread.activity` comments a callback received, as their data.
    fn comments(callback: &tests::Callback) -> Vec<Value> {
        callback
            .seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, body, _)| body["name"] == THREAD_ACTIVITY)
            .map(|(_, body, _)| body["data"].clone())
            .filter(|data| data["change"] == "comment")
            .collect()
    }

    fn bodies(callback: &tests::Callback) -> Vec<String> {
        comments(callback)
            .iter()
            .map(|data| data["body"].as_str().unwrap_or_default().to_owned())
            .collect()
    }

    /// A second agent connection of the same member: their local session.
    async fn second_connection(state: &crate::AppState, of: &Grant) -> anyhow::Result<Grant> {
        let grant = Grant {
            id: uuid::Uuid::new_v4(),
            ..of.clone()
        };
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Session',$5,now()+interval '1 hour')")
            .bind(grant.id).bind(grant.actor_id).bind(grant.org_id).bind(grant.project_id).bind(uuid::Uuid::new_v4().to_string())
            .execute(&state.pool).await?;
        Ok(grant)
    }

    /// A comment as Studio records a Slack reply from a linked member (`chat::worker`).
    async fn slack_reply(
        state: &crate::AppState,
        actor: uuid::Uuid,
        thread: uuid::Uuid,
        event: &str,
        text: &str,
        proven: bool,
    ) -> anyhow::Result<String> {
        let operation = format!("slack-{event}");
        crate::workspace::execute_command(
            state,
            actor,
            thread,
            crate::workspace::Command {
                operation_id: operation.clone(),
                expected_version: None,
                action: "comment".into(),
                payload: json!({"text": text, "via": "slack", "chatProven": proven}),
            },
        )
        .await?;
        let id: uuid::Uuid =
            sqlx::query_scalar("SELECT id FROM thread_activity WHERE operation_id=$1")
                .bind(crate::workspace::comment_operation(actor, &operation))
                .fetch_one(&state.pool)
                .await?;
        Ok(id.to_string())
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_a_members_own_comment_reaches_the_agent_working_the_thread()
    -> anyhow::Result<()> {
        // SAFETY: database smokes run one at a time.
        unsafe { std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "m".repeat(48)) };
        studio_db::test_util::isolated("own_comments", own).await
    }

    async fn own(pool: sqlx::PgPool) -> anyhow::Result<()> {
        let state = tests::state_for(pool.clone()).await?;
        // Max's coordinator connection, and the local session it started.
        let max = tests::member(&state, "Max").await?;
        let session = second_connection(&state, &max).await?;
        let edwin = roleplay_eval::teammate(&state, &max, "Edwin").await?;
        let thread_id = crate::workspace::create_thread_as(
            &state,
            max.actor_id,
            crate::workspace::CreateThread {
                org_id: max.org_id,
                project_id: Some(max.project_id),
                idea: "Wrap long headers".into(),
                operation_id: "start".into(),
                attachment_ids: Vec::new(),
            },
        )
        .await?["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let thread: uuid::Uuid = thread_id.parse()?;
        run(
            &state,
            &edwin,
            "threads.subscribe",
            json!({"threadId": thread, "operationId": "edwin-follows"}),
        )
        .await;
        let (coordinator_hears, session_hears, edwin_hears) = (
            hook(&state, &max).await?,
            hook(&state, &session).await?,
            hook(&state, &edwin).await?,
        );
        run(&state, &session, "threads.join", json!({"threadId": thread, "operationId": "join", "repository": "oss-system", "branch": "max/headers"})).await;

        // 1. Max replies on the thread's Slack message while his worker builds it.
        let slack = slack_reply(
            &state,
            max.actor_id,
            thread,
            "Ev1",
            "The header still clips on phones, wrap it.",
            true,
        )
        .await?;
        // 1b. The same reply from a Slack account Slack did not prove (a guest, Connect, another
        // workspace), a help entry, a note addressed to Edwin: none is an instruction.
        slack_reply(
            &state,
            max.actor_id,
            thread,
            "Ev2",
            "Unproven: wrap it.",
            false,
        )
        .await?;
        for (operation, payload) in [
            (
                "help",
                json!({"text": "Help: the wrap helper exists.", "kind": "help", "via": "studio"}),
            ),
            (
                "to-edwin",
                json!({"text": "@Edwin can you check the desktop header?", "via": "studio"}),
            ),
        ] {
            crate::workspace::execute_command(
                &state,
                max.actor_id,
                thread,
                crate::workspace::Command {
                    operation_id: operation.into(),
                    expected_version: None,
                    action: "comment".into(),
                    payload,
                },
            )
            .await?;
        }
        // 2. Edwin writes the same on the thread.
        run(&state, &edwin, "threads.comment", json!({"threadId": thread, "operationId": "edwin", "body": "The header still clips on phones, wrap it."})).await;
        // 3. The worker posts its own progress: it never comes back to Max's connections, even
        // when it names him (an agent's words are never his instruction).
        run(&state, &session, "threads.comment", json!({"threadId": thread, "operationId": "progress", "body": "Header wraps now; checking phone width next."})).await;
        run(&state, &session, "threads.comment", json!({"threadId": thread, "operationId": "ready", "body": "Ready for @Max to review, @agent."})).await;
        tests::sweep_and_settle(&state).await?;

        let heard = comments(&session_hears);
        let own: Vec<&Value> = heard.iter().filter(|d| d["yours"] == true).collect();
        assert_eq!(
            own.len(),
            1,
            "the session hears Max's proven Slack reply once, nothing else of his: {heard:?}"
        );
        let own = own[0];
        assert_eq!(own["entryId"], slack.as_str());
        assert_eq!(own["data"]["via"], "slack");
        assert!(own["data"].get("connection").is_none(), "{own}");
        assert!(
            own["summary"]
                .as_str()
                .unwrap()
                .contains("your own words, for your agent"),
            "{own}"
        );
        assert_eq!(
            own["respondWith"]["reply"]["arguments"]["path"]
                .as_str()
                .unwrap(),
            format!("threads/{thread}/comments?key=<key>&replyTo={slack}")
        );
        let teammate: Vec<&Value> = heard
            .iter()
            .filter(|d| d["by"]["name"] == "Edwin")
            .collect();
        assert_eq!(teammate.len(), 1, "{heard:?}");
        assert_eq!(
            teammate[0]["yours"], false,
            "a teammate's comment is information"
        );
        assert!(teammate[0].get("respondWith").is_none());
        assert!(
            !bodies(&session_hears)
                .iter()
                .any(|b| b.starts_with("Header wraps now")),
            "the session never hears its own progress"
        );
        let ready: Value =
            sqlx::query_scalar("SELECT data FROM thread_activity WHERE operation_id=$1")
                .bind(crate::workspace::comment_operation(max.actor_id, "ready"))
                .fetch_one(&state.pool)
                .await?;
        assert!(
            ready.get("forAgent").is_none(),
            "an agent's @-mention calls no one: {ready}"
        );
        for (who, heard) in [
            ("session", &session_hears),
            ("coordinator", &coordinator_hears),
        ] {
            assert!(
                !bodies(heard)
                    .iter()
                    .any(|b| b.starts_with("Ready for @Max")),
                "{who} never hears the worker's own words as Max's"
            );
        }
        // Edwin hears it as information.
        assert!(comments(&edwin_hears).iter().any(|d| {
            d["body"]
                .as_str()
                .unwrap_or_default()
                .starts_with("Ready for @Max")
                && d["yours"] == false
        }));
        // While the session is live, Max's coordinator does not hear his own comment.
        let coordinator = comments(&coordinator_hears);
        assert!(
            coordinator.iter().all(|d| d["yours"] != true),
            "{coordinator:?}"
        );
        assert!(
            !bodies(&coordinator_hears)
                .iter()
                .any(|b| b.starts_with("Header wraps now")),
            "the coordinator is not flooded with the worker's progress"
        );
        // Edwin hears Max's reply as Max's, and the worker's progress.
        let edwin_heard = comments(&edwin_hears);
        assert!(
            edwin_heard
                .iter()
                .any(|d| d["entryId"] == slack.as_str() && d["yours"] == false)
        );
        assert!(
            bodies(&edwin_hears)
                .iter()
                .any(|b| b.starts_with("Header wraps now"))
        );

        // 4. The worker picks it up and answers it as a reply: the answer names the Slack reply.
        run(
            &state,
            &session,
            "threads.pickup",
            json!({"threadId": thread, "entryId": slack, "operationId": "picked"}),
        )
        .await;
        let answered = run(&state, &session, "threads.comment", json!({"threadId": thread, "operationId": "answer", "body": "Wrapped the header; screenshot on the thread.", "replyTo": slack})).await;
        let read = run(
            &state,
            &max,
            "threads.conversation",
            json!({"threadId": thread}),
        )
        .await;
        let answer = read["conversation"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["entryId"] == answered["entryId"])
            .unwrap_or_else(|| panic!("{read}"));
        assert_eq!(
            answer["data"]["replyTo"],
            json!({"entryId": slack, "via": "slack"})
        );
        let reply = read["conversation"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["entryId"] == slack.as_str())
            .unwrap();
        assert_eq!(
            reply["pickedUp"].as_array().map(Vec::len),
            Some(1),
            "{reply}"
        );
        // So the Slack origin posts it back into the Slack thread (`chat::origin_mirror`).
        let as_event = json!({"change": "comment", "body": answer["body"], "by": answer["by"], "data": answer["data"]});
        assert_eq!(
            crate::chat::origin_mirror::item(&as_event),
            Some(crate::chat::origin_mirror::Item::Answer)
        );
        // A replyTo that is not on this thread is refused.
        let wrong = external_agents::execute(&state, &session, "threads.comment", &json!({"threadId": thread, "operationId": "wrong", "body": "x", "replyTo": uuid::Uuid::new_v4()})).await;
        assert!(wrong.is_err(), "{wrong:?}");

        // 5. An agent reviews a change as Max while another connection of his works the thread.
        let repository = uuid::Uuid::new_v4();
        let submission = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,state) VALUES($1,'','our-git','service','source','organization',$2,$3,'Headers','our-git','default','active')")
            .bind(repository).bind(max.org_id).bind(max.actor_id).execute(&pool).await?;
        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch) VALUES($1,$2,'local/headers','main')")
            .bind(repository).bind(max.project_id).execute(&pool).await?;
        sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by) VALUES($1,$2,$3,$4,'a','b','c',$5)")
            .bind(submission).bind(max.project_id).bind(thread).bind(repository).bind(max.actor_id).execute(&pool).await?;
        let review = run(
            &state,
            &max,
            "changes.comment",
            json!({"changeId": format!("submission:{submission}"), "operationId": "change-comment",
                "body": "Request changes: keep the old header on desktop."}),
        )
        .await;
        tests::sweep_and_settle(&state).await?;
        for receiver in [&session_hears, &coordinator_hears] {
            assert!(
                !comments(receiver)
                    .iter()
                    .any(|d| d["about"]["kind"] == "change"),
                "an agent's review must not return as Max's instruction"
            );
        }
        let on_change: Vec<Value> = comments(&edwin_hears)
            .into_iter()
            .filter(|d| d["about"]["kind"] == "change")
            .collect();
        assert_eq!(on_change.len(), 1, "{on_change:?}");
        assert_eq!(on_change[0]["entryId"], review["entryId"]);
        assert_eq!(on_change[0]["yours"], false);
        assert!(on_change[0].get("respondWith").is_none());

        // 6. With the session gone, Max's own Studio comment reaches his coordinator instead.
        sqlx::query("DELETE FROM mcp_event_subscriptions WHERE grant_id=$1")
            .bind(session.id)
            .execute(&state.pool)
            .await?;
        crate::workspace::execute_command(
            &state,
            max.actor_id,
            thread,
            crate::workspace::Command {
                operation_id: "studio".into(),
                expected_version: None,
                action: "comment".into(),
                payload: json!({"text": "Ship it once phones pass.", "via": "studio"}),
            },
        )
        .await?;
        tests::sweep_and_settle(&state).await?;
        let routed: Vec<Value> = comments(&coordinator_hears)
            .into_iter()
            .filter(|d| d["yours"] == true)
            .collect();
        assert_eq!(routed.len(), 1, "{routed:?}");
        assert_eq!(routed[0]["body"], "Ship it once phones pass.");
        Ok(())
    }
    /// An approver hears in Slack that their approval no longer counts, with the default
    /// setting. A follower who did not approve gets no direct message.
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_a_dropped_approval_reaches_its_approver_in_slack() -> anyhow::Result<()> {
        studio_db::test_util::isolated("dropped_approval", |pool| async move {
            let state = tests::state_for(pool.clone()).await?;
            let ana = tests::member(&state, "Ana").await?;
            let bob = roleplay_eval::teammate(&state, &ana, "Bob").await?;
            let (thread, _) = tests::work(&pool, &ana).await?;
            let install = uuid::Uuid::new_v4();
            sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id,dm_prompts_enabled) VALUES($1,$2,'slack','T1','UBOT','token-ref',5,$3,true)")
                .bind(install).bind(ana.org_id).bind(ana.project_id).execute(&pool).await?;
            for (user, grant) in [("UANA", &ana), ("UBOB", &bob)] {
                sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,$3,$4,$5)")
                    .bind(uuid::Uuid::new_v4()).bind(install).bind(user).bind(grant.actor_id).bind(grant.id).execute(&pool).await?;
            }
            super::super::chat::ensure(&state).await?;
            let (repository, submission) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
            sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,state) VALUES($1,'','our-git','service','source','organization',$2,$3,'Headers','our-git','default','active')")
                .bind(repository).bind(ana.org_id).bind(ana.actor_id).execute(&pool).await?;
            sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch) VALUES($1,$2,'local/headers','main')")
                .bind(repository).bind(ana.project_id).execute(&pool).await?;
            sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by) VALUES($1,$2,$3,$4,'a','b','c',$5)")
                .bind(submission).bind(ana.project_id).bind(thread).bind(repository).bind(bob.actor_id).execute(&pool).await?;
            let mut conn = pool.acquire().await?;
            crate::thread_conversation::subscribe(
                &mut conn,
                ana.org_id,
                thread,
                &[ana.actor_id, bob.actor_id],
                crate::thread_conversation::Reason::Decided,
            )
            .await?;
            for _ in 0..2 {
                crate::thread_conversation::record_approval_dropped(
                    &mut conn, submission, ana.actor_id, "earlier",
                )
                .await?;
            }
            drop(conn);
            super::super::sweep::sweep(&state, &super::super::Sender::loopback()).await?;
            let sent: Vec<(String, String)> = sqlx::query_as(
                "SELECT external_user_id,detail->>'text' FROM chat_prompts WHERE detail->>'text' LIKE '%approv%'",
            )
            .fetch_all(&pool)
            .await?;
            assert_eq!(sent.len(), 1, "{sent:?}");
            assert_eq!(sent[0].0, "UANA");
            assert!(
                sent[0].1.contains("was updated after Ana approved it, so that approval no longer counts and the new version needs a review"),
                "{sent:?}"
            );
            Ok(())
        })
        .await
    }
}
