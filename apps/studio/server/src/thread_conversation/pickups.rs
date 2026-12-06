//! Which agents acted on a thread's comments and messages (decision "An agent that acts on a
//! thread comment or teammate message records Picked up under it").
//!
//! A pickup is a `picked_up` entry about the bubble it picks up (a `comment` or `message`
//! entry), naming the agent that acted and the member it acted for: "Picked up by Max's local
//! session". It carries no note. It is addressed to the bubble's author, the only member who
//! hears of it, and shows under its bubble (`pickedUp`), never as a line of its own. Nothing
//! records who read what.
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

/// The agent that picked an entry up, from the closed list the route takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Agent {
    LocalSession,
    DeliverySandbox,
    Chief,
    Chat,
    /// No agent named: "Max's agent".
    Other,
}

impl Agent {
    /// The value the route takes; `None` names no agent, which is `agent`.
    pub fn parse(value: Option<&str>) -> AppResult<Self> {
        Ok(match value.map(str::trim).unwrap_or("agent") {
            "local-session" => Self::LocalSession,
            "delivery-sandbox" => Self::DeliverySandbox,
            "chief" => Self::Chief,
            "chat" => Self::Chat,
            "agent" | "" => Self::Other,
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
            Self::Other => "agent",
        }
    }
}

/// The agent a connection's host is (`agent_access::host`, as kind and whether it is pinned): a
/// coding client that registered itself (Claude Code, Codex, Cursor) is a local session; any other
/// host, or none, is the member's agent.
pub fn agent_for_host(host: Option<(&str, bool)>) -> Agent {
    match host {
        Some(("claude" | "codex" | "cursor", false)) => Agent::LocalSession,
        _ => Agent::Other,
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

/// Adds `pickedUp` to each bubble among `entries`: each agent that acted on it, oldest first.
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
        Value,
        DateTime<Utc>,
    );
    let rows: Vec<Row> = sqlx::query_as("SELECT e.subject_id,e.id,e.actor_id,u.name,e.data,e.created_at FROM thread_activity e LEFT JOIN users u ON u.id=e.actor_id WHERE e.kind='picked_up' AND e.subject_kind='entry' AND e.subject_id=ANY($1) ORDER BY e.created_at,e.id")
        .bind(&ids)
        .fetch_all(&mut *conn)
        .await?;
    let mut picked: HashMap<String, Vec<Value>> = HashMap::new();
    for (entry, id, actor, name, data, at) in rows {
        let agent = data["agent"].as_str().unwrap_or("agent").to_owned();
        let mut pickup = json!({
            "entryId": id,
            "by": actor.map(|id| json!({"memberId": id, "name": name})),
            "agent": agent,
            "as": acted_as(&agent, name.as_deref()),
            "at": at,
        });
        // The answer to a help entry; a plain pickup has neither field.
        if data["outcome"].is_string() {
            pickup["outcome"] = data["outcome"].clone();
            pickup["note"] = data["note"].clone();
        }
        picked.entry(entry).or_default().push(pickup);
    }
    fill(entries, &picked);
    Ok(())
}

fn fill(entries: &mut [Value], picked: &HashMap<String, Vec<Value>>) {
    for entry in entries {
        if is_bubble(entry)
            && let Some(id) = entry["entryId"].as_str().map(str::to_owned)
        {
            let pickups = picked.get(&id).cloned().unwrap_or_default();
            if super::help::is_help(entry) {
                entry["help"] = super::help::state(&pickups);
            }
            entry["pickedUp"] = json!(pickups);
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
    /// The caller's key, made unique per actor.
    pub operation: &'a str,
    /// The owner's answer, on a help entry only.
    pub answer: Option<super::help::Answer>,
}

/// Records a pickup on a bubble, addressed to its author. Returns the pickup entry's id (the
/// first one's on a retry).
pub async fn pick_up(conn: &mut PgConnection, pickup: Pickup<'_>) -> AppResult<Uuid> {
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
    let agent = pickup.agent.as_str();
    // A help entry is answered, never only marked: the owner's plain mark (a delivery sandbox's
    // pickup tool sends no outcome yet) records it as used; anyone else's is refused.
    if super::help::is_help(pickup.entry) {
        let used = super::help::Answer {
            outcome: super::help::Outcome::Used,
            note: None,
        };
        let answer = pickup.answer.as_ref().unwrap_or(&used);
        return answer_help(conn, &pickup, target, author, answer).await;
    }
    if pickup.answer.is_some() {
        return Err(AppError::Invalid(
            "Only a help entry takes an outcome. Nothing was recorded. Leave outcome and the note out to mark this comment picked up.".into(),
        ));
    }
    // One line per member and agent: a second mark, whatever its key, is the first one.
    if let Some(id) = existing(conn, pickup.org, pickup.actor, target, agent).await? {
        return Ok(id);
    }
    let recorded = super::record(
        conn,
        Entry {
            org: pickup.org,
            project: pickup.project,
            thread: Some(pickup.thread),
            actor: Some(pickup.actor),
            kind: KIND,
            subject: Some(Subject::Entry(target)),
            addressed: author.into_iter().collect(),
            body: None,
            data: json!({"agent": agent, "on": pickup.entry["kind"], "excerpt": excerpt(pickup.entry)}),
            operation: format!("pickup:{}:{}", pickup.actor, pickup.operation),
        },
    )
    .await;
    match recorded {
        Ok(id) => Ok(id),
        // Another call by the same member and agent won the unique index meanwhile.
        Err(error) => match existing(conn, pickup.org, pickup.actor, target, agent).await? {
            Some(id) => Ok(id),
            None => Err(error),
        },
    }
}

/// The owner's answer to a help entry: a pickup that carries its outcome and note, addressed to
/// the helper. An earlier plain mark by the same member and agent becomes the answer, dated now,
/// so the helper hears it; an answer is given once.
async fn answer_help(
    conn: &mut PgConnection,
    pickup: &Pickup<'_>,
    target: Uuid,
    author: Option<Uuid>,
    answer: &super::help::Answer,
) -> AppResult<Uuid> {
    if super::help::owner(conn, pickup.thread).await? != Some(pickup.actor) {
        return Err(AppError::Invalid(
            "Only the thread's owner answers a help entry, so it takes no mark from you. Nothing was recorded. Reply to it in a comment on the thread instead.".into(),
        ));
    }
    let outcome = answer.outcome.as_str();
    let given: Option<(Uuid, Option<String>)> = sqlx::query_as("SELECT id,data->>'outcome' FROM thread_activity WHERE org_id=$1 AND kind='picked_up' AND subject_kind='entry' AND subject_id=$2 AND data ? 'outcome' LIMIT 1")
        .bind(pickup.org)
        .bind(target.to_string())
        .fetch_optional(&mut *conn)
        .await?;
    if let Some((id, earlier)) = given {
        if earlier.as_deref() == Some(outcome) {
            return Ok(id);
        }
        return Err(AppError::Conflict(format!(
            "This help entry was already answered ({}). Nothing was recorded. Say more in a comment on the thread.",
            earlier.unwrap_or_default()
        )));
    }
    let agent = pickup.agent.as_str();
    let data = json!({"agent": agent, "on": pickup.entry["kind"], "excerpt": excerpt(pickup.entry), "outcome": outcome, "note": answer.note});
    if let Some(id) = existing(conn, pickup.org, pickup.actor, target, agent).await? {
        sqlx::query("UPDATE thread_activity SET data=$2,created_at=now() WHERE id=$1")
            .bind(id)
            .bind(&data)
            .execute(&mut *conn)
            .await?;
        return Ok(id);
    }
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
            body: None,
            data,
            operation: format!("pickup:{}:{}", pickup.actor, pickup.operation),
        },
    )
    .await
}

/// The member's earlier mark on `target` by `agent`, if any.
async fn existing(
    conn: &mut PgConnection,
    org: Uuid,
    actor: Uuid,
    target: Uuid,
    agent: &str,
) -> AppResult<Option<Uuid>> {
    Ok(sqlx::query_scalar("SELECT id FROM thread_activity WHERE org_id=$1 AND actor_id=$2 AND kind='picked_up' AND subject_id=$3 AND data->>'agent'=$4")
        .bind(org)
        .bind(actor)
        .bind(target.to_string())
        .bind(agent)
        .fetch_optional(&mut *conn)
        .await?)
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
        assert_eq!(Agent::parse(None).unwrap(), Agent::Other);
    }

    #[test]
    fn the_connection_decides_who_acted() {
        assert_eq!(agent_for_host(Some(("claude", false))), Agent::LocalSession);
        assert_eq!(agent_for_host(Some(("codex", false))), Agent::LocalSession);
        assert_eq!(agent_for_host(Some(("claude", true))), Agent::Other);
        assert_eq!(agent_for_host(Some(("grok", false))), Agent::Other);
        assert_eq!(agent_for_host(None), Agent::Other);
    }

    #[test]
    fn bubbles_carry_pickups_folded_ones_too() {
        let mut entries = vec![
            json!({"entryId": "a", "kind": "comment"}),
            json!({"entryId": "b", "kind": "joined"}),
            json!({"kind": "fold", "entries": [{"entryId": "c", "kind": "message"}]}),
        ];
        let picked = HashMap::from([("c".to_owned(), vec![json!({"as": "Max's agent"})])]);
        fill(&mut entries, &picked);
        assert_eq!(entries[0]["pickedUp"], json!([]));
        assert!(entries[1].get("pickedUp").is_none());
        assert_eq!(entries[2]["entries"][0]["pickedUp"][0]["as"], "Max's agent");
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
