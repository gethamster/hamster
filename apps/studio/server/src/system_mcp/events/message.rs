//! `message.updated`: a teammate's message arrived for the member (`received`), or a
//! recipient acknowledged one the member sent (`acknowledged`). A reply is a new message, so
//! it arrives as `received`. The status is `read messages/<messageId>` under the grant.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// How much of the message the summary quotes; the payload carries the whole body.
const QUOTE_CHARS: usize = 280;

/// A message as its reader last saw it: whether they received it, and who acknowledged it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageKey {
    pub received: bool,
    pub acknowledged: Vec<String>,
}

impl MessageKey {
    pub fn of(status: &Value) -> Self {
        let mut acknowledged: Vec<String> = status["to"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r["state"] == "acknowledged")
            .filter_map(|r| r["memberId"].as_str().map(str::to_owned))
            .collect();
        acknowledged.sort_unstable();
        Self {
            received: status["yourState"].is_string(),
            acknowledged,
        }
    }

    /// `received` once, when a recipient first sees the message; `acknowledged` for its
    /// sender each time another recipient acknowledges it.
    pub fn changes(previous: Option<&Self>, now: &Self) -> Vec<&'static str> {
        if previous == Some(now) {
            return Vec::new();
        }
        if now.received {
            return if previous.is_none() {
                vec!["received"]
            } else {
                Vec::new()
            };
        }
        let before = previous.map(|p| p.acknowledged.as_slice()).unwrap_or(&[]);
        if now.acknowledged.iter().any(|id| !before.contains(id)) {
            vec!["acknowledged"]
        } else {
            Vec::new()
        }
    }
}

pub fn payload(change: &str, status: &Value) -> Value {
    let mut data = json!({
        "messageId": status["messageId"],
        "change": change,
        "from": status["from"],
        "to": status["to"],
        "body": status["body"],
        "replyTo": status["replyTo"],
        "sentAt": status["sentAt"],
        "untrusted": ["from", "to", "body"],
    });
    if let Some(state) = status["yourState"].as_str() {
        data["yourState"] = json!(state);
    }
    data
}

/// The summary for the person, whether it quotes written words, the read call, and the
/// answer call while the message waits for the member.
pub fn facts(change: &str, data: &Value) -> (String, bool, String, Option<(&'static str, Value)>) {
    let id = data["messageId"].as_str().unwrap_or_default();
    let read = format!("messages/{id}");
    if change == "acknowledged" {
        let names: Vec<&str> = data["to"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r["state"] == "acknowledged")
            .filter_map(|r| r["name"].as_str())
            .collect();
        let summary = format!("{} acknowledged your message.", names.join(", "));
        return (summary, true, read, None);
    }
    let from = data["from"]["name"].as_str().unwrap_or("A teammate");
    let body = data["body"].as_str().unwrap_or_default();
    let quote: String = body.chars().take(QUOTE_CHARS).collect();
    let more = if body.chars().count() > QUOTE_CHARS {
        "…"
    } else {
        ""
    };
    let verb = if data["replyTo"].is_string() {
        "replied"
    } else {
        "sent you a message"
    };
    let summary = format!("{from} {verb}: “{quote}{more}”");
    let answer = (data["yourState"] == "pending").then(|| {
        (
            "answerWith",
            json!({"tool": "update", "arguments": {"path": format!("messages/{id}?key=<key>")}, "description": "Offer the person both choices in plain words: reply, or mark it as seen. Send what they say back as the reply. When they only acknowledge it (for example ok, thanks or seen), call this with no body."}),
        )
    });
    (summary, true, read, answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(your: Option<&str>, acks: &[&str]) -> Value {
        let to: Vec<Value> = ["a", "b"]
            .iter()
            .map(|id| {
                let state = if acks.contains(id) {
                    "acknowledged"
                } else {
                    "pending"
                };
                json!({"memberId": id, "name": id.to_uppercase(), "state": state})
            })
            .collect();
        let mut s = json!({"messageId": "m", "from": {"name": "Ana"}, "to": to, "body": "look at threads/x", "replyTo": null});
        if let Some(your) = your {
            s["yourState"] = json!(your);
        }
        s
    }

    #[test]
    fn a_recipient_hears_once_and_a_sender_hears_each_acknowledgement() {
        let received = MessageKey::of(&status(Some("pending"), &[]));
        assert_eq!(MessageKey::changes(None, &received), ["received"]);
        let answered = MessageKey::of(&status(Some("replied"), &["b"]));
        assert!(MessageKey::changes(Some(&received), &answered).is_empty());

        let sent = MessageKey::of(&status(None, &[]));
        assert!(MessageKey::changes(None, &sent).is_empty());
        let one = MessageKey::of(&status(None, &["a"]));
        assert_eq!(MessageKey::changes(Some(&sent), &one), ["acknowledged"]);
        assert!(MessageKey::changes(Some(&one), &one).is_empty());
        let two = MessageKey::of(&status(None, &["a", "b"]));
        assert_eq!(MessageKey::changes(Some(&one), &two), ["acknowledged"]);
    }

    #[test]
    fn the_summary_quotes_the_sender_and_offers_an_answer_while_pending() {
        let data = payload("received", &status(Some("pending"), &[]));
        let (summary, written, read, answer) = facts("received", &data);
        assert_eq!(summary, "Ana sent you a message: “look at threads/x”");
        assert!(written);
        assert_eq!(read, "messages/m");
        assert_eq!(
            answer.unwrap().1["arguments"]["path"],
            "messages/m?key=<key>"
        );
        let data = payload("acknowledged", &status(None, &["b"]));
        assert_eq!(
            facts("acknowledged", &data).0,
            "B acknowledged your message."
        );
    }

    use crate::{agent_access::Grant, error::AppError, team_messages};
    use chrono::{DateTime, Utc};

    async fn run(
        state: &crate::AppState,
        grant: &Grant,
        operation: &str,
        args: Value,
    ) -> Result<Value, AppError> {
        team_messages::execute(state, grant, operation, &args).await
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_teammates_message_reply_and_acknowledge() -> anyhow::Result<()> {
        studio_db::test_util::isolated("team_messages", conversation).await
    }

    async fn conversation(pool: sqlx::PgPool) -> anyhow::Result<()> {
        let state = super::super::tests::state_for(pool.clone()).await?;
        let ana = super::super::tests::member(&state, "Ana").await?;
        let bob = super::super::roleplay_eval::teammate(&state, &ana, "Bob").await?;
        let cara = super::super::roleplay_eval::teammate(&state, &ana, "Cara").await?;
        let outsider = super::super::tests::member(&state, "Out").await?;

        let listed = run(&state, &ana, "teammates.list", json!({})).await?;
        let names: Vec<&str> = listed["teammates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["Bob", "Cara"], "{listed}");
        assert_eq!(listed["teammates"][0]["connected"], true);

        // A group send, its exact retry, and the same key with other words.
        let send = json!({"operationId":"k1","body":"Please look at threads/x.","recipientIds":[bob.actor_id.to_string(),cara.actor_id.to_string()]});
        let sent = run(&state, &ana, "messages.send", send.clone()).await?;
        let id = sent["messageId"].as_str().unwrap().to_owned();
        assert_eq!(sent["replayed"], false);
        assert_eq!(sent["recipients"][0]["notified"], false, "{sent}");
        // Bob's agent is connected but hears no message events: the sender learns why.
        assert_eq!(
            sent["recipients"][0]["reason"], "no_message_events",
            "{sent}"
        );
        assert!(
            sent["guidance"]
                .as_str()
                .unwrap()
                .contains("Bob's agent does not get message alerts"),
            "{sent}"
        );
        assert_eq!(team_messages::pending(&pool, &bob).await?, 1);
        assert_eq!(team_messages::pending(&pool, &ana).await?, 0);
        let again = run(&state, &ana, "messages.send", send).await?;
        assert_eq!(
            (again["messageId"].as_str(), &again["replayed"]),
            (Some(id.as_str()), &json!(true))
        );
        let other = json!({"operationId":"k1","body":"Other words.","memberId":bob.actor_id});
        assert!(matches!(
            run(&state, &ana, "messages.send", other).await,
            Err(AppError::Conflict(_))
        ));

        // Nobody outside the project, and not yourself; a refused group send stores nothing.
        let mixed = json!({"operationId":"k2","body":"Hi","recipientIds":[bob.actor_id.to_string(),outsider.actor_id.to_string()]});
        assert!(matches!(
            run(&state, &ana, "messages.send", mixed).await,
            Err(AppError::Invalid(_))
        ));
        let own = json!({"operationId":"k3","body":"Hi","memberId":ana.actor_id});
        assert!(matches!(
            run(&state, &ana, "messages.send", own).await,
            Err(AppError::Invalid(_))
        ));
        let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM team_messages")
            .fetch_one(&pool)
            .await?;
        assert_eq!(stored, 1);

        // Only the people on it read it.
        let pending = run(&state, &bob, "messages.list", json!({"state":"pending"})).await?;
        assert_eq!(
            pending["messages"][0]["messageId"],
            id.as_str(),
            "{pending}"
        );
        assert_eq!(pending["messages"][0]["yourState"], "pending");
        let read = json!({"messageId": id});
        assert!(matches!(
            run(&state, &outsider, "messages.get", read.clone()).await,
            Err(AppError::NotFound | AppError::Forbidden)
        ));

        // Bob acknowledges; Cara replies to everyone else on it.
        let before: DateTime<Utc> = Utc::now() - chrono::Duration::minutes(1);
        let acked = run(
            &state,
            &bob,
            "messages.respond",
            json!({"operationId":"a1","messageId":id}),
        )
        .await?;
        assert_eq!(acked["yourState"], "acknowledged", "{acked}");
        let reply = run(
            &state,
            &cara,
            "messages.respond",
            json!({"operationId":"r1","messageId":id,"body":"On it."}),
        )
        .await?;
        let reply_id = reply["messageId"].as_str().unwrap().to_owned();
        let thread = run(&state, &ana, "messages.get", read).await?;
        let states: Vec<&str> = thread["to"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["state"].as_str().unwrap())
            .collect();
        assert_eq!(states, ["acknowledged", "replied"], "{thread}");
        assert_eq!(thread["replies"][0]["body"], "On it.");
        let inbox = run(&state, &bob, "messages.list", json!({})).await?;
        assert_eq!(
            inbox["messages"][0]["messageId"],
            reply_id.as_str(),
            "Bob also gets the reply"
        );

        // The event sweep sees Ana's acknowledgement and Bob's new reply.
        let status = run(&state, &ana, "messages.get", json!({"messageId": id})).await?;
        assert_eq!(
            MessageKey::changes(
                Some(&MessageKey {
                    received: false,
                    acknowledged: vec![]
                }),
                &MessageKey::of(&status)
            ),
            ["acknowledged"]
        );
        let for_ana =
            team_messages::changed(&pool, &ana, &[ana.project_id], None, before, 10).await?;
        assert!(
            for_ana.iter().any(|(_, m, _)| m.to_string() == id),
            "{for_ana:?}"
        );
        let for_bob =
            team_messages::changed(&pool, &bob, &[bob.project_id], None, before, 10).await?;
        let ids: Vec<String> = for_bob.iter().map(|(_, m, _)| m.to_string()).collect();
        assert!(ids.contains(&id) && ids.contains(&reply_id), "{ids:?}");
        Ok(())
    }
}
