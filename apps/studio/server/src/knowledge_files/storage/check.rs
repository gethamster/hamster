//! `studio storage check`: whether every stored file a restored workspace still names in its
//! old store has exactly one copy here. It reads only.
use super::*;
use futures::StreamExt;
use sqlx::PgPool;
use std::collections::{BTreeMap, HashSet};

/// One place that names stored files. `inside` is the kind of the files that the named file
/// itself lists.
struct Place {
    kind: &'static str,
    /// Selects one JSON reference per row.
    query: &'static str,
    inside: Option<&'static str>,
}

const fn place(kind: &'static str, query: &'static str) -> Place {
    Place {
        kind,
        query,
        inside: None,
    }
}

/// Every place Studio keeps a reference to a stored file.
const PLACES: &[Place] = &[
    Place {
        kind: "published lists",
        query: "SELECT manifest_ref FROM knowledge_file_publications",
        inside: Some("documents in published lists"),
    },
    place(
        "project documents",
        "SELECT object_ref FROM knowledge_project_files WHERE object_ref IS NOT NULL",
    ),
    Place {
        kind: "draft lists",
        query: "SELECT manifest FROM knowledge_draft_checkpoints",
        inside: Some("documents in draft lists"),
    },
    Place {
        kind: "memory lists",
        query: "SELECT manifest_ref FROM memory_publications",
        inside: Some("facts in memory lists"),
    },
    place(
        "facts in the index",
        "SELECT object_ref FROM memory_fact_index",
    ),
    place(
        "vocabulary inventories",
        "SELECT object_ref FROM vocabulary_inventories",
    ),
    place(
        "media",
        "SELECT object FROM media WHERE object IS NOT NULL AND swept_at IS NULL",
    ),
    place(
        "media previews",
        "SELECT preview_object FROM media WHERE preview_object IS NOT NULL AND swept_at IS NULL",
    ),
    place(
        "feedback images",
        "SELECT image_ref FROM mcp_feedback WHERE image_ref IS NOT NULL",
    ),
    place(
        "saved code of deliveries",
        "SELECT object FROM team_code_checkpoint_parts",
    ),
    place("attachments", "SELECT object FROM workspace_attachments"),
    place(
        "walkthrough screenshots",
        "SELECT data->'object' FROM audit_events WHERE action='thread.screenshot' AND data ? 'object'",
    ),
    // The parts of a finished upload were joined into its file and are not read again.
    place(
        "parts of unfinished uploads",
        "SELECT e.data->'object' FROM audit_events e JOIN media m ON m.id=e.resource_id WHERE e.action='media.part' AND e.data ? 'object' AND m.state='uploading'",
    ),
];

/// Files looked up at once.
const PARALLEL: usize = 16;

/// What the check found for one kind of file. Each stored version counts once.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Counts {
    /// Files named in the old store.
    pub(crate) old: usize,
    pub(crate) found: usize,
    pub(crate) missing: usize,
    pub(crate) not_unique: usize,
    /// Files whose one copy is there but could not be read as expected.
    pub(crate) unreadable: usize,
    /// Files written here, which need no copy.
    pub(crate) here: usize,
    /// Files named in a store that is neither this one nor the one restored from.
    pub(crate) unknown_store: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Report {
    restored_from: Option<String>,
    pub(crate) kinds: BTreeMap<&'static str, Counts>,
}

impl Report {
    pub(crate) fn sound(&self) -> bool {
        self.kinds.values().all(|counts| {
            counts.missing + counts.not_unique + counts.unreadable + counts.unknown_store == 0
        })
    }
}

/// Every stored file `value` names, at any depth.
fn named(value: &Value, into: &mut Vec<ObjectRef>) {
    if let Ok(reference) = serde_json::from_value(value.clone()) {
        into.push(reference);
        return;
    }
    match value {
        Value::Array(items) => items.iter().for_each(|item| named(item, into)),
        Value::Object(fields) => fields.values().for_each(|field| named(field, into)),
        _ => {}
    }
}

fn distinct(references: Vec<ObjectRef>) -> Vec<ObjectRef> {
    let mut seen = HashSet::new();
    references
        .into_iter()
        .filter(|reference| seen.insert(reference.cache_key()))
        .collect()
}

async fn count(storage: &Storage, references: &[ObjectRef]) -> AppResult<Counts> {
    let mut counts = Counts::default();
    let mut answers = futures::stream::iter(references.to_vec())
        .map(|reference| async move {
            if reference.store == storage.identity {
                return Ok((true, None));
            }
            if !storage.restored(&reference) {
                return Ok((false, None));
            }
            storage
                .find_copy(&reference)
                .await
                .map(|found| (false, Some(found)))
        })
        .buffer_unordered(PARALLEL);
    while let Some(answer) = answers.next().await {
        match answer? {
            (true, _) => counts.here += 1,
            (false, None) => counts.unknown_store += 1,
            (false, Some(found)) => {
                counts.old += 1;
                match found {
                    copies::Found::One(_) => counts.found += 1,
                    copies::Found::Missing => counts.missing += 1,
                    copies::Found::Several(_) => counts.not_unique += 1,
                }
            }
        }
    }
    Ok(counts)
}

/// Every stored file named in the database and in the lists.
#[cfg(test)]
pub(super) async fn every_reference(
    pool: &PgPool,
    storage: &Storage,
) -> anyhow::Result<Vec<ObjectRef>> {
    let mut references = Vec::new();
    for place in PLACES {
        let rows: Vec<Value> = sqlx::query_scalar(place.query).fetch_all(pool).await?;
        for row in &rows {
            named(row, &mut references);
            if place.inside.is_some() {
                let list = storage.read(&serde_json::from_value(row.clone())?).await?;
                named(&serde_json::from_slice(&list)?, &mut references);
            }
        }
    }
    Ok(distinct(references))
}

/// Looks up every stored file the database names, and those named inside the lists.
pub(crate) async fn run(pool: &PgPool, storage: &Storage) -> AppResult<Report> {
    let mut kinds = BTreeMap::new();
    for place in PLACES {
        let rows: Vec<Value> = sqlx::query_scalar(place.query).fetch_all(pool).await?;
        let mut references = Vec::new();
        rows.iter().for_each(|row| named(row, &mut references));
        let references = distinct(references);
        let mut counts = count(storage, &references).await?;
        if let Some(kind) = place.inside {
            let mut inside = Vec::new();
            let mut lists = futures::stream::iter(references)
                .map(|list| async move {
                    let readable = list.store == storage.identity
                        || storage.restored(&list)
                            && matches!(storage.find_copy(&list).await?, copies::Found::One(_));
                    if !readable {
                        return Ok(None);
                    }
                    let bytes = storage.read(&list).await;
                    AppResult::Ok(Some(
                        bytes
                            .ok()
                            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok()),
                    ))
                })
                .buffer_unordered(PARALLEL);
            while let Some(list) = lists.next().await {
                match list? {
                    // Already counted above.
                    None => {}
                    Some(None) => counts.unreadable += 1,
                    Some(Some(list)) => named(&list, &mut inside),
                }
            }
            kinds.insert(kind, count(storage, &distinct(inside)).await?);
        }
        kinds.insert(place.kind, counts);
    }
    Ok(Report {
        restored_from: storage.configuration.restored_from.clone(),
        kinds,
    })
}
