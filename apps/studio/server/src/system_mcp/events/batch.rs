//! Debounced, batched delivery per receiver (accepted decision "Event deliveries are debounced
//! and batched per receiver"). A receiver is one connection's address with its signing secret
//! and Authorization value: a Studio webhook's events share one, and a client's
//! `events/subscribe` subscription is its own. Its events wait until it has had none for
//! [`QUIET`], or the first has waited [`MAX_WAIT`]. One waiting event goes out as itself, in
//! the single-event shape every receiver reads; several go out as one `events.batch` payload
//! with each event in order and a combined summary. Every Studio webhook batches unless it
//! opted out (`batch=off`); an MCP Events client subscription batches only when it asked
//! (`"batch": true` in its delivery), since a client hears only the event names it was offered.
//! One that does not batch gets each event at once.
//!
//! Held events live in memory, as in-flight retries do: the sweep's cursor already moved past
//! them, so a restart can lose at most [`MAX_WAIT`] of them, as it loses a retry under way.
use super::{store::Subscription, sweep::Outgoing};
use crate::webhooks::{MAX_BODY, Sender};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::Duration;
use studio_core::PRODUCT_NAME;
use tokio::time::Instant;
use uuid::Uuid;

/// The batch payload's event name and version.
pub const BATCH: &str = "events.batch";
pub const VERSION: u64 = 2;

/// A little longer than one sweep interval, so the events of consecutive sweeps join.
#[cfg(not(test))]
pub const QUIET: Duration = Duration::from_secs(8);
#[cfg(not(test))]
pub const MAX_WAIT: Duration = Duration::from_secs(20);
#[cfg(test)]
pub const QUIET: Duration = Duration::from_millis(400);
#[cfg(test)]
pub const MAX_WAIT: Duration = Duration::from_millis(1500);

/// How much of each event's summary the combined summary quotes.
const LINE_CHARS: usize = 1000;

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
struct Receiver {
    grant: Uuid,
    url: String,
    secret: String,
    authorization: Option<String>,
}

impl Receiver {
    fn of(subscription: &Subscription) -> Self {
        Self {
            grant: subscription.grant_id,
            url: subscription.url.clone(),
            secret: subscription.secret.clone(),
            authorization: subscription.auth_header.clone(),
        }
    }
}

struct Held {
    events: Vec<Outgoing>,
    first: Instant,
    last: Instant,
}

static HELD: LazyLock<Mutex<HashMap<Receiver, Held>>> = LazyLock::new(Default::default);

fn held() -> MutexGuard<'static, HashMap<Receiver, Held>> {
    HELD.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Hold `event` for its receiver; the first event a receiver waits on starts its timer.
pub(super) fn hold(pool: sqlx::PgPool, sender: Sender, event: Outgoing) {
    let receiver = Receiver::of(&event.subscription);
    let now = Instant::now();
    let started = {
        let mut held = held();
        match held.get_mut(&receiver) {
            Some(waiting) => {
                waiting.events.push(event);
                waiting.last = now;
                false
            }
            None => {
                held.insert(
                    receiver.clone(),
                    Held {
                        events: vec![event],
                        first: now,
                        last: now,
                    },
                );
                true
            }
        }
    };
    if started {
        studio_core::db_pool::spawn("event delivery", flush_when_due(pool, sender, receiver));
    }
}

async fn flush_when_due(pool: sqlx::PgPool, sender: Sender, receiver: Receiver) {
    loop {
        let due = {
            let held = held();
            let Some(waiting) = held.get(&receiver) else {
                return;
            };
            (waiting.last + QUIET).min(waiting.first + MAX_WAIT)
        };
        if Instant::now() >= due {
            let Some(waiting) = held().remove(&receiver) else {
                return;
            };
            for (subscriptions, id, body) in deliveries(waiting.events) {
                studio_core::db_pool::spawn(
                    "event delivery",
                    super::sweep::send(pool.clone(), sender.clone(), subscriptions, id, body),
                );
            }
            return;
        }
        tokio::time::sleep_until(due).await;
    }
}

/// What to send for one receiver's held events, oldest first: each as itself when alone,
/// otherwise batches no larger than the receiver accepts. Each delivery names the subscriptions
/// whose events it carries.
fn deliveries(events: Vec<Outgoing>) -> Vec<(Vec<Subscription>, String, String)> {
    let mut parsed: Vec<(Value, Outgoing)> = events
        .into_iter()
        .map(|event| {
            (
                serde_json::from_str(&event.body).unwrap_or(Value::Null),
                event,
            )
        })
        .collect();
    // RFC 3339 times in one format sort as text; the sort is stable for equal times.
    parsed.sort_by(|a, b| {
        a.0["timestamp"]
            .as_str()
            .unwrap_or_default()
            .cmp(b.0["timestamp"].as_str().unwrap_or_default())
    });
    let mut out = Vec::new();
    split(&parsed, &mut out);
    out
}

fn split(events: &[(Value, Outgoing)], out: &mut Vec<(Vec<Subscription>, String, String)>) {
    if let [(_, event)] = events {
        out.push((
            vec![event.subscription.clone()],
            event.id.clone(),
            event.body.clone(),
        ));
        return;
    }
    let values: Vec<Value> = events.iter().map(|(value, _)| value.clone()).collect();
    let (id, body) = envelope(&values);
    let body = body.to_string();
    if body.len() > MAX_BODY && events.len() > 1 {
        let (left, right) = events.split_at(events.len() / 2);
        split(left, out);
        split(right, out);
        return;
    }
    let mut subscriptions: Vec<Subscription> = Vec::new();
    for (_, event) in events {
        if !subscriptions.iter().any(|s| s.id == event.subscription.id) {
            subscriptions.push(event.subscription.clone());
        }
    }
    out.push((subscriptions, id, body));
}

/// The batch payload of `events`, in order: its ID, derived from theirs so a retry sends the
/// same one, and the body. Every event is carried whole, as a single delivery carries it.
pub fn envelope(events: &[Value]) -> (String, Value) {
    let ids: Vec<&str> = events
        .iter()
        .map(|event| event["eventId"].as_str().unwrap_or_default())
        .collect();
    let id = format!(
        "batch_{}",
        &hex::encode(Sha256::digest(ids.join("\n").as_bytes()))[..32]
    );
    let lines: Vec<String> = events
        .iter()
        .enumerate()
        .map(|(n, event)| {
            let summary = event["data"]["summary"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(concat!(
                    "Something changed in ",
                    studio_core::product_name!(),
                    "."
                ));
            let more = if summary.chars().count() > LINE_CHARS {
                "…"
            } else {
                ""
            };
            format!(
                "{}. {}{more}",
                n + 1,
                summary.chars().take(LINE_CHARS).collect::<String>()
            )
        })
        .collect();
    let summary = format!(
        "{} updates from {PRODUCT_NAME}:\n{}",
        events.len(),
        lines.join("\n")
    );
    let mut data = json!({"summary": summary, "count": events.len()});
    let links: Vec<&str> = events
        .iter()
        .filter_map(|event| event["data"]["studioUrl"].as_str())
        .collect();
    if let Some(first) = links.first()
        && links.len() == events.len()
        && links.iter().all(|link| link == first)
    {
        data["studioUrl"] = json!(first);
    }
    // The combined summary quotes people's and agents' words when any event's summary does.
    if events.iter().any(|event| {
        event["data"]["untrusted"]
            .as_array()
            .is_some_and(|fields| fields.iter().any(|f| f == "summary"))
    }) {
        data["untrusted"] = json!(["summary"]);
    }
    let timestamp = events
        .last()
        .map_or(Value::Null, |event| event["timestamp"].clone());
    (
        id.clone(),
        json!({
            "eventId": id,
            "name": BATCH,
            "version": VERSION,
            "timestamp": timestamp,
            "data": data,
            "events": events,
            "cursor": null,
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(id: &str, at: &str, summary: &str, link: &str) -> Value {
        json!({"eventId": id, "name": "thread.activity", "timestamp": at, "cursor": null,
            "data": {"summary": summary, "studioUrl": link, "untrusted": ["summary"]}})
    }

    #[test]
    fn a_batch_keeps_each_event_whole_in_order_with_one_summary() {
        let events = [
            event(
                "evt_a",
                "2026-11-26T01:00:00.000Z",
                "Ana merged the change “A”.",
                "s/#thread=t",
            ),
            event(
                "evt_b",
                "2026-11-26T01:00:02.000Z",
                "The change “A” is live.",
                "s/#thread=t",
            ),
        ];
        let (id, body) = envelope(&events);
        assert_eq!(body["eventId"], id.as_str());
        assert_eq!(body["name"], BATCH);
        assert_eq!(body["version"], 2);
        assert_eq!(body["timestamp"], "2026-11-26T01:00:02.000Z");
        assert_eq!(body["events"], json!(events));
        assert_eq!(
            body["data"]["summary"],
            concat!(
                "2 updates from ",
                studio_core::product_name!(),
                ":\n1. Ana merged the change “A”.\n2. The change “A” is live."
            )
        );
        assert_eq!(body["data"]["count"], 2);
        assert_eq!(body["data"]["studioUrl"], "s/#thread=t");
        assert_eq!(body["data"]["untrusted"], json!(["summary"]));
        // The same events are the same batch: a retry keeps its ID.
        assert_eq!(envelope(&events).0, id);
        // Events about different threads carry no single link.
        let other = event("evt_c", "2026-11-26T01:00:03.000Z", "x", "s/#thread=u");
        let (_, mixed) = envelope(&[events[0].clone(), other]);
        assert!(mixed["data"].get("studioUrl").is_none(), "{mixed}");
    }
}
