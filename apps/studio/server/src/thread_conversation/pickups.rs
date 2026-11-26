//! What agents did with a thread's comments and messages (decision "An agent that acts on a
//! thread comment or teammate message records a Picked up note under it").
//!
//! A pickup is a `picked_up` entry about the bubble it picks up (a `comment` or `message`
//! entry), with a short note and the agent that acted. It is addressed to the bubble's author,
//! the only member who hears of it. It shows under its bubble (`pickedUp`), never as a line of
//! its own. Nothing records who read what.
use super::{Entry, Subject};
use crate::error::{AppError, AppResult};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::HashMap;
use uuid::Uuid;

/// Entry kinds that are bubbles and can be picked up.
pub const BUBBLES: [&str; 2] = ["comment", "message"];
/// The kind of a pickup entry.
pub const KIND: &str = "picked_up";
/// The longest pickup note, in characters.
pub const NOTE_MAX: usize = 500;

/// The agent that picked an entry up, from the closed list the route takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Agent {
    LocalSession,
    DeliverySandbox,
    Chief,
    Chat,
    Agent,
}

impl Agent {
    /// The value the route takes; `None` names no agent, which is `agent`.
    pub fn parse(value: Option<&str>) -> AppResult<Self> {
        Ok(match value.map(str::trim).unwrap_or("agent") {
            "local-session" => Self::LocalSession,
            "delivery-sandbox" => Self::DeliverySandbox,
            "chief" => Self::Chief,
            "chat" => Self::Chat,
            "agent" | "" => Self::Agent,
            other => {
                return Err(AppError::Invalid(format!(
                    "agent={other} is not one of local-session, delivery-sandbox, chief, chat or agent. Nothing was recorded. Name the agent that acted, or leave agent out."
                )));
            }
        })
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LocalSession => "local-session",
            Self::DeliverySandbox => "delivery-sandbox",
            Self::Chief => "chief",
            Self::Chat => "chat",
            Self::Agent => "agent",
        }
    }
}

/// Who acted, in plain words, with the member the agent acted for: "Max's local session".
pub fn acted_as(agent: &str, member: Option<&str>) -> String {
    let member = member.unwrap_or("A teammate");
    let owner = if member.ends_with('s') {
        format!("{member}'")
    } else {
        format!("{member}'s")
    };
    match agent {
        "local-session" => format!("{owner} local session"),
        "delivery-sandbox" => format!("the delivery sandbox, for {member}"),
        "chief" => format!("Chief, for {member}"),
        "chat" => format!("{owner} chat bot"),
        _ => format!("{owner} agent"),
    }
}

/// The ids of the bubbles among rendered entries, folded ones included.
fn bubble_ids(entries: &[Value]) -> Vec<Uuid> {
    let mut ids = Vec::new();
    for entry in entries {
        if is_bubble(entry)
            && let Some(id) = entry["entryId"].as_str().and_then(|s| s.parse().ok())
        {
            ids.push(id);
        }
        if let Some(inner) = entry["entries"].as_array() {
            ids.extend(bubble_ids(inner));
        }
    }
    ids
}

fn is_bubble(entry: &Value) -> bool {
    entry["kind"]
        .as_str()
        .is_some_and(|kind| BUBBLES.contains(&kind))
}

/// Adds `pickedUp` to each bubble among `entries`: each agent's note on what it did with it,
/// oldest first.
pub async fn attach(conn: &mut PgConnection, entries: &mut [Value]) -> AppResult<()> {
    let ids: Vec<String> = bubble_ids(entries).iter().map(Uuid::to_string).collect();
    if ids.is_empty() {
        return Ok(());
    }
    type Row = (
        String,
        Uuid,
        Option<Uuid>,
        Option<String>,
        Option<String>,
        Value,
        DateTime<Utc>,
    );
    let rows: Vec<Row> = sqlx::query_as("SELECT e.subject_id,e.id,e.actor_id,u.name,e.body,e.data,e.created_at FROM thread_activity e LEFT JOIN users u ON u.id=e.actor_id WHERE e.kind='picked_up' AND e.subject_kind='entry' AND e.subject_id=ANY($1) ORDER BY e.created_at,e.id")
        .bind(&ids)
        .fetch_all(&mut *conn)
        .await?;
    let mut picked: HashMap<String, Vec<Value>> = HashMap::new();
    for (entry, id, actor, name, body, data, at) in rows {
        let agent = data["agent"].as_str().unwrap_or("agent").to_owned();
        picked.entry(entry).or_default().push(json!({
            "entryId": id,
            "by": actor.map(|id| json!({"memberId": id, "name": name})),
            "agent": agent,
            "as": acted_as(&agent, name.as_deref()),
            "note": body,
            "at": at,
        }));
    }
    fill(entries, &picked);
    Ok(())
}

fn fill(entries: &mut [Value], picked: &HashMap<String, Vec<Value>>) {
    for entry in entries {
        if is_bubble(entry)
            && let Some(id) = entry["entryId"].as_str().map(str::to_owned)
        {
            entry["pickedUp"] = json!(picked.get(&id).cloned().unwrap_or_default());
        }
        if let Some(inner) = entry.get_mut("entries").and_then(Value::as_array_mut) {
            fill(inner, picked);
        }
    }
}

/// One pickup to record.
pub struct Pickup<'a> {
    pub org: Uuid,
    pub actor: Uuid,
    /// The entry picked up, as [`super::entry`] renders it.
    pub entry: &'a Value,
    pub thread: Uuid,
    pub project: Option<Uuid>,
    pub agent: Agent,
    pub note: &'a str,
    /// The caller's key, made unique per actor.
    pub operation: &'a str,
}

/// Records a pickup on a bubble, addressed to its author. Returns the pickup entry's id (the
/// first one's on a retry).
pub async fn pick_up(conn: &mut PgConnection, pickup: Pickup<'_>) -> AppResult<Uuid> {
    let note = pickup.note.trim();
    if note.is_empty() || note.chars().count() > NOTE_MAX {
        return Err(AppError::Invalid(format!(
            "Say in body what you did with it, in one plain sentence of 1 to {NOTE_MAX} characters. Nothing was recorded."
        )));
    }
    if !is_bubble(pickup.entry) {
        return Err(AppError::Invalid(
            "Only a comment or a teammate message on the thread can be picked up. Nothing was recorded. Use the entryId of a comment or message from read threads/<threadId>/conversation.".into(),
        ));
    }
    let target: Uuid = pickup.entry["entryId"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .ok_or(AppError::NotFound)?;
    let author: Option<Uuid> = pickup.entry["by"]["memberId"]
        .as_str()
        .and_then(|s| s.parse().ok());
    super::record(
        conn,
        Entry {
            org: pickup.org,
            project: pickup.project,
            thread: Some(pickup.thread),
            actor: Some(pickup.actor),
            kind: KIND,
            subject: Some(Subject::Entry(target)),
            addressed: author.into_iter().collect(),
            body: Some(note),
            data: json!({"agent": pickup.agent.as_str(), "excerpt": excerpt(pickup.entry)}),
            operation: format!("pickup:{}:{}", pickup.actor, pickup.operation),
        },
    )
    .await
}

/// The start of the words a pickup is about, so its event can say which comment it was.
fn excerpt(entry: &Value) -> Value {
    let body = entry["body"].as_str().unwrap_or_default();
    let text = super::marked_media(body)
        .iter()
        .fold(body.to_owned(), |text, id| {
            text.replace(&format!("[media:{id}]"), "")
        });
    let line = text.trim().lines().next().unwrap_or_default().trim();
    if line.is_empty() {
        return Value::Null;
    }
    let short: String = line.chars().take(80).collect();
    json!(if short.chars().count() < line.chars().count() {
        format!("{short}…")
    } else {
        short
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_acted_reads_plainly() {
        assert_eq!(
            acted_as("local-session", Some("Max")),
            "Max's local session"
        );
        assert_eq!(acted_as("agent", Some("Chris")), "Chris' agent");
        assert_eq!(
            acted_as("delivery-sandbox", Some("Max")),
            "the delivery sandbox, for Max"
        );
        assert_eq!(acted_as("chief", Some("Andrew")), "Chief, for Andrew");
        assert!(Agent::parse(Some("robot")).is_err());
        assert_eq!(Agent::parse(None).unwrap(), Agent::Agent);
    }

    #[test]
    fn bubbles_carry_pickups_folded_ones_too() {
        let mut entries = vec![
            json!({"entryId": "a", "kind": "comment"}),
            json!({"entryId": "b", "kind": "joined"}),
            json!({"kind": "fold", "entries": [{"entryId": "c", "kind": "message"}]}),
        ];
        let picked = HashMap::from([("c".to_owned(), vec![json!({"note": "Done"})])]);
        fill(&mut entries, &picked);
        assert_eq!(entries[0]["pickedUp"], json!([]));
        assert!(entries[1].get("pickedUp").is_none());
        assert_eq!(entries[2]["entries"][0]["pickedUp"][0]["note"], "Done");
    }

    #[test]
    fn an_excerpt_is_the_first_line_without_media() {
        let id = Uuid::new_v4();
        let entry =
            json!({"body": format!("[media:{id}] Please fold this into the proposal\nmore")});
        assert_eq!(excerpt(&entry), json!("Please fold this into the proposal"));
        assert_eq!(excerpt(&json!({"body": ""})), Value::Null);
    }
}
