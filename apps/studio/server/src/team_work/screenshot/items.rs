//! Reading a thread's walkthrough items in both forms: media items attached to the thread, and
//! audit events from before media that pinned their own stored PNG.
use super::ACTION;
use crate::{AppState, error::AppResult, knowledge_files::storage::ObjectRef};
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::{BTreeMap, HashMap, HashSet};
use uuid::Uuid;

/// One recorded `thread.screenshot` event.
pub(super) struct Event {
    pub(super) id: Uuid,
    pub(super) data: Value,
    pub(super) at: chrono::DateTime<chrono::Utc>,
}

/// One item as the walkthrough shows it, with the stored version of its PNG.
pub(super) struct Entry {
    /// The item in the thread read's shape, before `item` adds `at` and `path`.
    pub(super) data: Value,
    pub(super) at: chrono::DateTime<chrono::Utc>,
    pub(super) object: ObjectRef,
}

/// A live walkthrough media item on a thread, with its place.
pub(super) struct Placed {
    pub(super) media: Uuid,
    pub(super) uploader: Uuid,
    pub(super) caption: String,
    pub(super) size: i64,
    pub(super) sha256: String,
    pub(super) object: Option<ObjectRef>,
    pub(super) side: Option<String>,
    pub(super) pair: Option<String>,
    pub(super) generation: i64,
    pub(super) index: i64,
    pub(super) attached_at: chrono::DateTime<chrono::Utc>,
}

/// Every `thread.screenshot` event of the thread, oldest first.
pub(super) async fn events(state: &AppState, org: Uuid, thread: Uuid) -> AppResult<Vec<Event>> {
    let rows: Vec<(Value, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
        "SELECT data,created_at FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action=$3 ORDER BY id",
    )
    .bind(org)
    .bind(thread)
    .bind(ACTION)
    .fetch_all(&state.pool)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(data, at)| {
            let id = data["id"]
                .as_str()
                .and_then(|id| Uuid::parse_str(id).ok())?;
            Some(Event { id, data, at })
        })
        .collect())
}

/// A walkthrough place: the sandbox generation and the index.
fn place(data: &Value) -> Option<(i64, i64)> {
    Some((data["generation"].as_i64()?, data["index"].as_i64()?))
}

/// The newest event at each place, in place order: what the walkthrough showed before media.
pub(super) fn newest_per_place(events: Vec<Event>) -> Vec<Event> {
    let mut newest = BTreeMap::new();
    for event in events {
        if let Some(place) = place(&event.data) {
            newest.insert(place, event);
        }
    }
    newest.into_values().collect()
}

/// Which of `ids` name a media item, whatever its state: those events moved into media.
pub(super) async fn moved(state: &AppState, ids: &[Uuid]) -> AppResult<HashSet<Uuid>> {
    let found: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM media WHERE id=ANY($1)")
        .bind(ids)
        .fetch_all(&state.pool)
        .await?;
    Ok(found.into_iter().collect())
}

/// The thread's live, ready walkthrough media items.
pub(super) async fn placed_media<'e>(
    db: impl sqlx::PgExecutor<'e>,
    thread: Uuid,
) -> AppResult<Vec<Placed>> {
    let rows = sqlx::query(
        "SELECT m.id,m.uploader_id,m.caption,m.size,m.sha256,m.object,a.side,a.pair,a.generation,a.walkthrough_index,a.attached_at FROM media_attachments a JOIN media m ON m.id=a.media_id WHERE a.target_kind='thread' AND a.target_id=$1 AND a.source='walkthrough' AND a.removed_at IS NULL AND m.state='ready' AND a.generation IS NOT NULL AND a.walkthrough_index IS NOT NULL ORDER BY a.attached_at,a.id",
    )
    .bind(thread.to_string())
    .fetch_all(db)
    .await?;
    rows.iter()
        .map(|row| {
            Ok(Placed {
                media: row.get("id"),
                uploader: row.get("uploader_id"),
                caption: row.get("caption"),
                size: row.get("size"),
                sha256: row.get("sha256"),
                object: row
                    .get::<Option<Value>, _>("object")
                    .map(serde_json::from_value)
                    .transpose()
                    .map_err(anyhow::Error::from)?,
                side: row.get("side"),
                pair: row.get("pair"),
                generation: row.get("generation"),
                index: row.get("walkthrough_index"),
                attached_at: row.get("attached_at"),
            })
        })
        .collect()
}

/// Whether `screenshot` moved into media: `Some(true)` while it is a live walkthrough item of
/// `thread`, `Some(false)` when it is a media item but not that (detached, deleted or
/// elsewhere), `None` when it is still only an audit event.
pub(super) async fn in_media(
    state: &AppState,
    thread: Uuid,
    screenshot: Uuid,
) -> AppResult<Option<bool>> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM media_attachments a WHERE a.media_id=m.id AND a.target_kind='thread' AND a.target_id=$2 AND a.source='walkthrough' AND a.removed_at IS NULL) AND m.state='ready' FROM media m WHERE m.id=$1",
    )
    .bind(screenshot)
    .bind(thread.to_string())
    .fetch_optional(&state.pool)
    .await?)
}

/// Each generation's current walkthrough, oldest generation first, each in index order. At
/// each place the newest item wins, a media item or an audit event that has not moved yet.
/// An event whose media item was detached or deleted shows nothing at its place.
pub(super) async fn current(state: &AppState, org: Uuid, thread: Uuid) -> AppResult<Vec<Entry>> {
    let events = events(state, org, thread).await?;
    let ids: Vec<Uuid> = events.iter().map(|event| event.id).collect();
    let moved = moved(state, &ids).await?;
    let recorded: HashMap<Uuid, (Value, chrono::DateTime<chrono::Utc>)> = events
        .iter()
        .map(|event| (event.id, (event.data.clone(), event.at)))
        .collect();
    let mut shown: BTreeMap<(i64, i64), Entry> = BTreeMap::new();
    for event in newest_per_place(events) {
        if moved.contains(&event.id) {
            continue;
        }
        let (Some(place), Ok(object)) = (
            place(&event.data),
            serde_json::from_value::<ObjectRef>(event.data["object"].clone()),
        ) else {
            continue;
        };
        shown.insert(
            place,
            Entry {
                data: event.data,
                at: event.at,
                object,
            },
        );
    }
    for placed in placed_media(&state.pool, thread).await? {
        let Some(object) = placed.object.clone() else {
            continue;
        };
        let place = (placed.generation, placed.index);
        let (data, at) = from_media(&placed, recorded.get(&placed.media));
        if shown.get(&place).is_some_and(|entry| entry.at > at) {
            continue;
        }
        shown.insert(place, Entry { data, at, object });
    }
    Ok(shown.into_values().collect())
}

/// A media item in the thread read's shape. Its operation record supplies `operationId` and
/// `sandboxId` and its time; the media record and attachment are the item.
fn from_media(
    placed: &Placed,
    recorded: Option<&(Value, chrono::DateTime<chrono::Utc>)>,
) -> (Value, chrono::DateTime<chrono::Utc>) {
    let (mut data, at) = recorded
        .cloned()
        .unwrap_or_else(|| (json!({}), placed.attached_at));
    data["id"] = json!(placed.media);
    data["index"] = json!(placed.index);
    data["kind"] = json!("image");
    data["caption"] = json!(placed.caption);
    data["size"] = json!(placed.size);
    data["sha256"] = json!(placed.sha256);
    data["generation"] = json!(placed.generation);
    match &placed.side {
        Some(side) => data["side"] = json!(side),
        None => {
            if let Some(fields) = data.as_object_mut() {
                fields.remove("side");
            }
        }
    }
    (data, at)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(generation: i64, index: i64, caption: &str) -> Event {
        Event {
            id: Uuid::new_v4(),
            data: json!({"generation":generation,"index":index,"caption":caption}),
            at: chrono::Utc::now(),
        }
    }

    #[test]
    fn a_retake_is_the_newest_event_at_its_place() {
        let current = newest_per_place(vec![
            event(2, 1, "second generation"),
            event(1, 0, "first"),
            event(1, 0, "retake"),
            event(1, 3, "last"),
        ]);
        let captions: Vec<&str> = current
            .iter()
            .map(|event| event.data["caption"].as_str().unwrap())
            .collect();
        assert_eq!(captions, ["retake", "last", "second generation"]);
    }

    #[test]
    fn a_media_item_reads_in_the_walkthrough_shape() {
        let media = Uuid::new_v4();
        let placed = Placed {
            media,
            uploader: Uuid::new_v4(),
            caption: "Green button".into(),
            size: 42,
            sha256: "a".repeat(64),
            object: None,
            side: None,
            pair: None,
            generation: 3,
            index: 1,
            attached_at: chrono::Utc::now(),
        };
        let at = chrono::Utc::now() - chrono::Duration::seconds(5);
        let recorded = (
            json!({"id":media,"operationId":"shot-1","sandboxId":"sbx","side":"before","object":{}}),
            at,
        );
        let (data, shown_at) = from_media(&placed, Some(&recorded));
        assert_eq!(shown_at, at, "the operation's time");
        assert_eq!(data["operationId"], "shot-1");
        assert_eq!(data["sandboxId"], "sbx");
        assert_eq!(
            (data["index"].as_i64(), data["generation"].as_i64()),
            (Some(1), Some(3))
        );
        assert!(data.get("side").is_none(), "the attachment's side wins");
        let (alone, alone_at) = from_media(&placed, None);
        assert_eq!(alone_at, placed.attached_at);
        assert_eq!(alone["caption"], "Green button");
    }
}
