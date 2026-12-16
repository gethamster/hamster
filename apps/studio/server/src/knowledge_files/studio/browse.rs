//! Paginated human browsing over the same authorized, revision-cached graph as MCP.
use super::*;
use crate::knowledge_files::graph::Graph;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};

const PAGE_SIZE: usize = 50;

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Browse {
    #[serde(default)]
    q: String,
    #[serde(default, rename = "type")]
    types: String,
    #[serde(default)]
    standing: String,
    #[serde(default)]
    include_system: bool,
    #[serde(default)]
    offset: usize,
    revision: Option<Uuid>,
    /// `updated` lists the most recently changed first; anything else lists by title.
    #[serde(default)]
    sort: String,
}

type Stamps = Arc<HashMap<Uuid, String>>;

const STAMP_CACHE_CAPACITY: usize = 64;

#[derive(Clone)]
struct StampSnapshot {
    stamps: Stamps,
    /// Latest change `(revision, created_at)` for each document currently in the revision.
    entries: HashMap<Uuid, (Uuid, String)>,
    /// Each document's content SHA-256 at this revision.
    shas: HashMap<Uuid, String>,
    /// Revisions in the bounded history window, newest first.
    window: VecDeque<Uuid>,
    /// Whether publications older than `window` exist for this project.
    full: bool,
}

type StampCacheKey = (Uuid, Uuid, String);
type StampCache = Mutex<VecDeque<(StampCacheKey, Arc<StampSnapshot>)>>;
static STAMPS: OnceLock<StampCache> = OnceLock::new();

fn stamp_cache_get(key: &StampCacheKey) -> Option<Arc<StampSnapshot>> {
    STAMPS
        .get_or_init(Default::default)
        .lock()
        .ok()
        .and_then(|mut cache| {
            let pos = cache.iter().position(|(k, _)| k == key)?;
            let entry = cache.remove(pos)?;
            let snapshot = entry.1.clone();
            cache.push_front(entry);
            Some(snapshot)
        })
}

fn stamp_cache_put(key: StampCacheKey, snapshot: Arc<StampSnapshot>) {
    if let Ok(mut cache) = STAMPS.get_or_init(Default::default).lock() {
        if let Some(pos) = cache.iter().position(|(k, _)| k == &key) {
            cache.remove(pos);
        }
        cache.push_front((key, snapshot));
        cache.truncate(STAMP_CACHE_CAPACITY);
    }
}

/// Advances a cached `StampSnapshot` by one newer revision using only that revision's manifest.
fn advance_stamp_snapshot(
    prev: &StampSnapshot,
    revision: Uuid,
    at: String,
    files: &[(Uuid, String)],
    window_limit: usize,
) -> StampSnapshot {
    let mut window = prev.window.clone();
    window.push_front(revision);
    let mut full = prev.full;
    if window.len() > window_limit {
        full = true;
        window.truncate(window_limit);
    }
    let oldest = window.back().copied();
    let mut shas = HashMap::with_capacity(files.len());
    let mut entries = HashMap::with_capacity(files.len());
    for (id, sha) in files {
        shas.insert(*id, sha.clone());
        if prev.shas.get(id).map(String::as_str) != Some(sha.as_str()) {
            entries.insert(*id, (revision, at.clone()));
        } else if let Some((stamp_rev, stamp_at)) = prev.entries.get(id) {
            // A document unchanged across a full window has no known first author within the window.
            let still_known = window.contains(stamp_rev) && !(full && oldest == Some(*stamp_rev));
            if still_known {
                entries.insert(*id, (*stamp_rev, stamp_at.clone()));
            }
        }
    }
    let stamps = Arc::new(
        entries
            .iter()
            .map(|(id, (_, stamp_at))| (*id, stamp_at.clone()))
            .collect(),
    );
    StampSnapshot {
        stamps,
        entries,
        shas,
        window,
        full,
    }
}

/// Builds a `StampSnapshot` from a full window of manifests (newest first).
fn build_stamp_snapshot(
    revisions: &[(Uuid, String, HashMap<Uuid, String>)],
    full: bool,
) -> StampSnapshot {
    let window: VecDeque<Uuid> = revisions.iter().map(|(rev, _, _)| *rev).collect();
    let Some((head_rev, head_at, head_files)) = revisions.first() else {
        return StampSnapshot {
            stamps: Arc::default(),
            entries: HashMap::new(),
            shas: HashMap::new(),
            window,
            full,
        };
    };
    let mut entries = HashMap::with_capacity(head_files.len());
    for (id, head_sha) in head_files {
        let mut earliest = (*head_rev, head_at.as_str());
        let mut unchanged_across_window = true;
        for (rev, at, files) in &revisions[1..] {
            if files.get(id).map(String::as_str) == Some(head_sha.as_str()) {
                earliest = (*rev, at.as_str());
            } else {
                unchanged_across_window = false;
                break;
            }
        }
        if !(full && unchanged_across_window) {
            entries.insert(*id, (earliest.0, earliest.1.to_owned()));
        }
    }
    let stamps = Arc::new(
        entries
            .iter()
            .map(|(id, (_, stamp_at))| (*id, stamp_at.clone()))
            .collect(),
    );
    StampSnapshot {
        stamps,
        entries,
        shas: head_files.clone(),
        window,
        full,
    }
}

#[derive(Clone, Debug)]
struct PublicationRow {
    revision: Uuid,
    parent_revision: Option<Uuid>,
    created_at: chrono::DateTime<chrono::Utc>,
    manifest_ref: Value,
}

/// Orders publications newest-first by `(created_at DESC, revision DESC)` and breaks
/// identical-timestamp ties using `parent_revision` so a child always precedes its parent.
fn order_publications(rows: &mut [PublicationRow]) {
    rows.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.revision.cmp(&a.revision))
    });
    let mut start = 0;
    while start < rows.len() {
        let ts = rows[start].created_at;
        let mut end = start + 1;
        while end < rows.len() && rows[end].created_at == ts {
            end += 1;
        }
        if end - start > 1 {
            let group = &mut rows[start..end];
            let by_rev: HashMap<Uuid, usize> = group
                .iter()
                .enumerate()
                .map(|(i, row)| (row.revision, i))
                .collect();
            let is_parent: std::collections::HashSet<Uuid> = group
                .iter()
                .filter_map(|row| row.parent_revision)
                .filter(|parent| by_rev.contains_key(parent))
                .collect();
            let mut visited = vec![false; group.len()];
            let mut order = Vec::with_capacity(group.len());
            // Group is already sorted by `revision DESC`, so chain heads are visited deterministically.
            for idx in 0..group.len() {
                if is_parent.contains(&group[idx].revision) || visited[idx] {
                    continue;
                }
                let mut curr = Some(idx);
                while let Some(i) = curr {
                    if visited[i] {
                        break;
                    }
                    visited[i] = true;
                    order.push(i);
                    curr = group[i]
                        .parent_revision
                        .and_then(|parent| by_rev.get(&parent).copied());
                }
            }
            for (idx, seen) in visited.iter().enumerate() {
                if !seen {
                    order.push(idx);
                }
            }
            let reordered: Vec<PublicationRow> =
                order.into_iter().map(|i| group[i].clone()).collect();
            group.clone_from_slice(&reordered);
        }
        start = end;
    }
}

/// Whether a cached `StampSnapshot` can be incrementally advanced to the current window.
/// Rejects the cached snapshot if any publication inside its window was pruned or if the
/// `full` flag no longer matches the database state.
fn can_advance_from(
    base: &StampSnapshot,
    tail_revs: &[Uuid],
    full: bool,
    window_limit: usize,
) -> bool {
    if tail_revs.is_empty() || base.window.len() < tail_revs.len() {
        return false;
    }
    if !tail_revs
        .iter()
        .zip(base.window.iter())
        .all(|(rev, cached)| rev == cached)
    {
        return false;
    }
    if base.window.len() > tail_revs.len() {
        // Older entries from `base.window` were shifted past `window_limit` by newer
        // publications, so the new window must be full.
        full && tail_revs.len() < window_limit
    } else {
        base.full == full
    }
}

/// When each document's bytes last changed, from the publication history. A revision never
/// changes, so one read of its whole corpus serves every list of it, whoever asks. On a new
/// revision whose ancestor is already cached, only the intervening manifests are read from
/// storage instead of rescanning the full history window. Best effort: without history the
/// rows go without a time and sort last.
pub(in crate::knowledge_files) async fn stamps(
    state: &AppState,
    project: Uuid,
    revision: Uuid,
    storage: &Storage,
) -> Stamps {
    let store_id = storage.identity().to_owned();
    let key = (project, revision, store_id.clone());
    if let Some(hit) = stamp_cache_get(&key) {
        return hit.stamps.clone();
    }
    let computed: AppResult<Arc<StampSnapshot>> = async {
        let mut rows: Vec<PublicationRow> = sqlx::query(
            "SELECT revision,parent_revision,created_at,manifest_ref FROM knowledge_file_publications WHERE project_id=$1 ORDER BY created_at DESC, revision DESC LIMIT $2",
        )
        .bind(project)
        .bind(super::HISTORY_WINDOW as i64 + 1)
        .fetch_all(&state.pool)
        .await?
        .into_iter()
        .map(|row| PublicationRow {
            revision: row.get("revision"),
            parent_revision: row.get("parent_revision"),
            created_at: row.get("created_at"),
            manifest_ref: row.get("manifest_ref"),
        })
        .collect();
        let full = rows.len() > super::HISTORY_WINDOW;
        rows.truncate(super::HISTORY_WINDOW);
        order_publications(&mut rows);
        let at_string = |row: &PublicationRow| -> String {
            json!(row.created_at).as_str().unwrap_or_default().to_owned()
        };
        if rows.first().map(|r| r.revision) == Some(revision) {
            // Incremental path: if any ancestor in the window is cached with an intact snapshot
            // matching the remaining database window, read only the newer manifests.
            for (idx, row) in rows.iter().enumerate().skip(1) {
                let ancestor = row.revision;
                let tail_revs: Vec<Uuid> = rows[idx..].iter().map(|r| r.revision).collect();
                if let Some(base) = stamp_cache_get(&(project, ancestor, store_id.clone()))
                    && can_advance_from(&base, &tail_revs, full, super::HISTORY_WINDOW)
                {
                    let delta_rows = &rows[..idx];
                    let references = delta_rows
                        .iter()
                        .map(|r| serde_json::from_value::<ObjectRef>(r.manifest_ref.clone()))
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(anyhow::Error::from)?;
                    let manifests: Vec<Vec<u8>> = futures::stream::iter(references)
                        .map(|reference| {
                            let storage = storage.clone();
                            async move { storage.read(&reference).await }
                        })
                        .buffered(super::MANIFEST_READS)
                        .try_collect()
                        .await?;
                    let mut current = (*base).clone();
                    for (r, bytes) in delta_rows.iter().zip(manifests).rev() {
                        let manifest: Manifest =
                            serde_json::from_slice(&bytes).map_err(anyhow::Error::from)?;
                        let files: Vec<(Uuid, String)> = manifest
                            .files
                            .into_iter()
                            .map(|f| (f.id, f.object.sha256().to_owned()))
                            .collect();
                        current = advance_stamp_snapshot(
                            &current,
                            r.revision,
                            at_string(r),
                            &files,
                            super::HISTORY_WINDOW,
                        );
                    }
                    return Ok(Arc::new(current));
                }
            }
            // Cold start for head revision: read the window once and populate the full snapshot.
            let references = rows
                .iter()
                .map(|r| serde_json::from_value::<ObjectRef>(r.manifest_ref.clone()))
                .collect::<Result<Vec<_>, _>>()
                .map_err(anyhow::Error::from)?;
            let manifests: Vec<Vec<u8>> = futures::stream::iter(references)
                .map(|reference| {
                    let storage = storage.clone();
                    async move { storage.read(&reference).await }
                })
                .buffered(super::MANIFEST_READS)
                .try_collect()
                .await?;
            let mut parsed = Vec::with_capacity(rows.len());
            for (r, bytes) in rows.iter().zip(manifests) {
                let manifest: Manifest =
                    serde_json::from_slice(&bytes).map_err(anyhow::Error::from)?;
                let files: HashMap<Uuid, String> = manifest
                    .files
                    .into_iter()
                    .map(|f| (f.id, f.object.sha256().to_owned()))
                    .collect();
                parsed.push((r.revision, at_string(r), files));
            }
            return Ok(Arc::new(build_stamp_snapshot(&parsed, full)));
        }
        // Historical (non-head) revision fallback.
        let corpus = retrieval::published_graph(state, project, Some(revision), storage).await?;
        let ids: Vec<Uuid> = corpus.nodes.keys().copied().collect();
        let histories = super::histories(state, project, &ids, storage).await?;
        let stamps: Stamps = Arc::new(
            histories
                .into_iter()
                .filter_map(|(id, h)| Some((id, h.first()?["at"].as_str()?.to_owned())))
                .collect(),
        );
        Ok(Arc::new(StampSnapshot {
            stamps,
            entries: HashMap::new(),
            shas: HashMap::new(),
            window: VecDeque::new(),
            full,
        }))
    }
    .await;
    let snapshot = match computed {
        Ok(snapshot) => snapshot,
        Err(error) => {
            tracing::warn!(?error, %project, "knowledge.list could not read when documents changed");
            return Arc::default();
        }
    };
    let result = snapshot.stamps.clone();
    stamp_cache_put(key, snapshot);
    result
}

pub(super) async fn search(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(project): Path<Uuid>,
    Query(query): Query<Browse>,
) -> AppResult<Json<Value>> {
    if query.q.trim().is_empty() {
        return Err(invalid("Enter a search query."));
    }
    browse(&state, &user, project, query).await
}

pub(super) async fn list(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(project): Path<Uuid>,
    Query(query): Query<Browse>,
) -> AppResult<Json<Value>> {
    browse(&state, &user, project, query).await
}

async fn browse(
    state: &AppState,
    user: &CurrentUser,
    project: Uuid,
    query: Browse,
) -> AppResult<Json<Value>> {
    let org = authority(state, user, project).await?;
    if query.q.len() > 2000 {
        return Err(invalid("Keep the search query under 2,000 bytes."));
    }
    if query.offset > 0 && query.revision.is_none() {
        return Err(invalid("Include the revision when loading another page."));
    }
    if query
        .standing
        .split(',')
        .filter(|s| !s.is_empty())
        .any(|s| !["accepted", "proposed", "historical", "reference"].contains(&s))
    {
        return Err(invalid(
            "Choose accepted, proposed, historical or reference.",
        ));
    }
    let authority = Authority {
        actor_id: user.user_id,
        org_id: org,
        project_id: project,
        grant: None,
        native: None,
    };
    let graph = match retrieval::graph_at(
        state,
        &authority,
        query.revision,
        &Storage::configured()?,
    )
    .await
    {
        Ok(graph) => graph,
        Err(AppError::NotFound)
            if query.revision.is_none() && head(state, project).await?.is_none() =>
        {
            return Ok(Json(
                json!({"revision":null,"documents":[],"results":[],"types":[],"total":0,"nextOffset":null}),
            ));
        }
        Err(error) => return Err(error),
    };
    let stamps = stamps(state, project, graph.revision, &Storage::configured()?).await;
    Ok(Json(page(&graph, &query, &stamps)))
}

fn page(graph: &Graph, query: &Browse, stamps: &HashMap<Uuid, String>) -> Value {
    let types: Vec<String> = query
        .types
        .split(',')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let standings: Vec<&str> = query
        .standing
        .split(',')
        .filter(|s| !s.is_empty())
        .collect();
    let searching = !query.q.trim().is_empty();
    // Search ranks once; filters and pagination never discard matches behind a top-N cut.
    let mut matches: Vec<(Uuid, f64)> = if searching {
        graph.search(&query.q, None, &types, graph.nodes.len())
    } else {
        graph.nodes.keys().map(|id| (*id, 0.0)).collect()
    };
    // History is not a list row. An explicit standing, including historical, still filters to
    // that standing. The type menu is this set, not the rows left after a type is chosen, so
    // picking one type does not remove the others.
    let listed = |id: Uuid| {
        let pending = graph.outgoing(id).any(|e| e.rel == okf::REVISES);
        !pending
            && if standings.is_empty() {
                graph.standing(id) != "historical"
            } else {
                standings.contains(&graph.standing(id))
            }
    };
    matches.retain(|(id, _)| {
        let kind = graph.nodes[id]
            .concept
            .as_ref()
            .map(|c| c.kind.as_str())
            .unwrap_or("");
        listed(*id)
            && (query.include_system || !kind.eq_ignore_ascii_case("term"))
            && (types.is_empty() || types.iter().any(|t| t.eq_ignore_ascii_case(kind)))
    });
    if !searching {
        let by_updated = query.sort == "updated";
        matches.sort_by_cached_key(|(id, _)| {
            let node = &graph.nodes[id];
            (
                // Newest first; a document with no time sorts after every dated one.
                std::cmp::Reverse(by_updated.then(|| stamps.get(id).cloned()).flatten()),
                node.concept
                    .as_ref()
                    .map(|c| c.title.as_str())
                    .filter(|t| !t.is_empty())
                    .unwrap_or(&node.path)
                    .to_lowercase(),
                *id,
            )
        });
    }

    let available_types: BTreeSet<String> = graph
        .nodes
        .keys()
        .copied()
        .filter(|id| listed(*id))
        .filter_map(|id| {
            graph.nodes[&id]
                .concept
                .as_ref()
                .map(|c| c.kind.to_lowercase())
        })
        .collect();
    let total = matches.len();
    let documents: Vec<Value> = matches
        .into_iter()
        .skip(query.offset)
        .take(PAGE_SIZE)
        .map(|(id, score)| {
            let mut summary = graph.summary(id);
            summary["snippet"] = json!(graph.snippet(id, &query.q));
            summary["updatedAt"] = json!(stamps.get(&id));
            if searching {
                summary["score"] = json!(score);
            }
            summary
        })
        .collect();
    let end = query.offset.saturating_add(documents.len());
    let mut result = json!({"revision":graph.revision,"total":total,"types":available_types,"nextOffset":(end < total).then_some(end)});
    result[if searching { "results" } else { "documents" }] = json!(documents);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lists with no change times known.
    fn page(graph: &Graph, query: &Browse) -> Value {
        super::page(graph, query, &HashMap::new())
    }

    #[test]
    fn browsing_filters_before_paging_and_keeps_search_matches_beyond_the_old_limit() {
        let files = (0..120)
            .map(|i| {
                let kind = if i < 60 { "term" } else { "Reference" };
                (
                    Uuid::from_u128(i + 1),
                    format!("{i}.md"),
                    format!(
                        "---\ntype: {kind}\ntitle: Document {i:03}\n---\nShared search phrase."
                    ),
                )
            })
            .collect();
        let graph = Graph::build(Uuid::new_v4(), files);
        let first = page(&graph, &Browse::default());
        assert_eq!(first["total"], 60);
        assert_eq!(first["documents"].as_array().unwrap().len(), PAGE_SIZE);
        assert_eq!(first["nextOffset"], 50);
        let second = page(
            &graph,
            &Browse {
                offset: 50,
                ..Browse::default()
            },
        );
        assert_eq!(second["documents"].as_array().unwrap().len(), 10);
        assert!(second["nextOffset"].is_null());
        let search = page(
            &graph,
            &Browse {
                q: "shared".into(),
                ..Browse::default()
            },
        );
        assert_eq!(search["total"], 60);
        assert_eq!(search["results"].as_array().unwrap().len(), PAGE_SIZE);
        let terms = page(
            &graph,
            &Browse {
                include_system: true,
                types: "TERM".into(),
                ..Browse::default()
            },
        );
        assert_eq!(terms["total"], 60);
        assert!(
            terms["documents"]
                .as_array()
                .unwrap()
                .iter()
                .all(|d| d["type"] == "term")
        );
    }

    #[test]
    fn browsing_and_search_show_only_live_documents() {
        let doc = |i: u128, kind: &str, status: Option<&str>| {
            let status = status.map_or(String::new(), |s| format!("supabuild:\n  status: {s}\n"));
            (
                Uuid::from_u128(i),
                format!("{i}.md"),
                format!("---\ntype: {kind}\ntitle: Slack bots {i}\n{status}---\nSlack oss bots."),
            )
        };
        let graph = Graph::build(
            Uuid::new_v4(),
            vec![
                doc(1, "Decision", Some("accepted")),
                doc(2, "Decision", Some("proposed")),
                doc(3, "Reference", None),
                doc(4, "Feature", Some("superseded")),
                doc(5, "Feature", Some("rejected")),
                doc(6, "Feature", Some("retired")),
            ],
        );
        let ids = |page: &Value, key: &str| -> Vec<String> {
            page[key]
                .as_array()
                .unwrap()
                .iter()
                .map(|d| d["id"].as_str().unwrap().to_owned())
                .collect()
        };
        let live: Vec<String> = (1..=3).map(|i| Uuid::from_u128(i).to_string()).collect();
        let list = page(&graph, &Browse::default());
        assert_eq!(list["total"], 3, "{list}");
        assert_eq!(ids(&list, "documents"), live);
        let search = page(
            &graph,
            &Browse {
                q: "slack oss".into(),
                ..Browse::default()
            },
        );
        assert_eq!(search["total"], 3, "{search}");
        let mut found = ids(&search, "results");
        found.sort();
        assert_eq!(found, live);
        assert_eq!(list["types"], json!(["decision", "reference"]));
        let narrowed = page(
            &graph,
            &Browse {
                types: "decision".into(),
                ..Browse::default()
            },
        );
        assert_eq!(narrowed["total"], 2, "{narrowed}");
        assert_eq!(narrowed["types"], json!(["decision", "reference"]));
        let history = page(
            &graph,
            &Browse {
                standing: "historical".into(),
                ..Browse::default()
            },
        );
        assert_eq!(history["total"], 3, "{history}");
        let historical: Vec<String> = (4..=6).map(|i| Uuid::from_u128(i).to_string()).collect();
        assert_eq!(ids(&history, "documents"), historical);
    }

    #[test]
    fn sorting_by_updated_lists_the_newest_first_and_undated_last() {
        let doc = |i: u128, title: &str| {
            (
                Uuid::from_u128(i),
                format!("{i}.md"),
                format!("---\ntype: Note\ntitle: {title}\n---\nBody."),
            )
        };
        let graph = Graph::build(
            Uuid::new_v4(),
            vec![doc(1, "Alpha"), doc(2, "Beta"), doc(3, "Gamma")],
        );
        let stamps: HashMap<Uuid, String> = [
            (Uuid::from_u128(2), "2026-11-02T00:00:00Z".to_owned()),
            (Uuid::from_u128(3), "2026-11-03T00:00:00Z".to_owned()),
        ]
        .into();
        let titles = |sort: &str| -> Vec<String> {
            let found = super::page(
                &graph,
                &Browse {
                    sort: sort.into(),
                    ..Browse::default()
                },
                &stamps,
            );
            found["documents"]
                .as_array()
                .unwrap()
                .iter()
                .map(|d| d["title"].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(titles("updated"), ["Gamma", "Beta", "Alpha"]);
        assert_eq!(titles(""), ["Alpha", "Beta", "Gamma"]);
        let found = super::page(&graph, &Browse::default(), &stamps);
        assert_eq!(found["documents"][1]["updatedAt"], "2026-11-02T00:00:00Z");
    }

    #[test]
    fn incremental_stamp_snapshot_matches_full_window_scan_including_eviction() {
        let (a, b, c, d) = (
            Uuid::from_u128(1),
            Uuid::from_u128(2),
            Uuid::from_u128(3),
            Uuid::from_u128(4),
        );
        let (r1, r2, r3, r4) = (
            Uuid::from_u128(101),
            Uuid::from_u128(102),
            Uuid::from_u128(103),
            Uuid::from_u128(104),
        );
        let window_limit = 3;

        // R1: a=sha_a1, b=sha_b1
        let rev1_files: HashMap<Uuid, String> = [(a, "sha_a1".into()), (b, "sha_b1".into())].into();
        let snap1 = build_stamp_snapshot(&[(r1, "t1".into(), rev1_files.clone())], false);
        assert_eq!(snap1.stamps.get(&a).map(String::as_str), Some("t1"));
        assert_eq!(snap1.stamps.get(&b).map(String::as_str), Some("t1"));

        // R2: a unchanged, b modified (sha_b2), c added (sha_c1)
        let rev2_vec = vec![
            (a, "sha_a1".into()),
            (b, "sha_b2".into()),
            (c, "sha_c1".into()),
        ];
        let rev2_files: HashMap<Uuid, String> = rev2_vec.iter().cloned().collect();
        let snap2 = advance_stamp_snapshot(&snap1, r2, "t2".into(), &rev2_vec, window_limit);
        let full2 = build_stamp_snapshot(
            &[
                (r2, "t2".into(), rev2_files.clone()),
                (r1, "t1".into(), rev1_files.clone()),
            ],
            false,
        );
        assert_eq!(*snap2.stamps, *full2.stamps);
        assert_eq!(snap2.stamps.get(&a).map(String::as_str), Some("t1"));
        assert_eq!(snap2.stamps.get(&b).map(String::as_str), Some("t2"));
        assert_eq!(snap2.stamps.get(&c).map(String::as_str), Some("t2"));

        // R3: a unchanged, b unchanged, c unchanged, d added
        let rev3_vec = vec![
            (a, "sha_a1".into()),
            (b, "sha_b2".into()),
            (c, "sha_c1".into()),
            (d, "sha_d1".into()),
        ];
        let rev3_files: HashMap<Uuid, String> = rev3_vec.iter().cloned().collect();
        let snap3 = advance_stamp_snapshot(&snap2, r3, "t3".into(), &rev3_vec, window_limit);
        let full3 = build_stamp_snapshot(
            &[
                (r3, "t3".into(), rev3_files.clone()),
                (r2, "t2".into(), rev2_files.clone()),
                (r1, "t1".into(), rev1_files),
            ],
            false,
        );
        assert_eq!(*snap3.stamps, *full3.stamps);

        // R4: window_limit=3 overflows (full=true, R1 evicted; R2 is now oldest in window).
        // a (unchanged since R1) and b,c (unchanged since R2, now oldest of full window) must
        // all drop their stamps; d (added at R3) keeps "t3"; a modified would get "t4".
        let rev4_vec = vec![
            (a, "sha_a1".into()),
            (b, "sha_b2".into()),
            (c, "sha_c1".into()),
            (d, "sha_d1".into()),
        ];
        let rev4_files: HashMap<Uuid, String> = rev4_vec.iter().cloned().collect();
        let snap4 = advance_stamp_snapshot(&snap3, r4, "t4".into(), &rev4_vec, window_limit);
        let full4 = build_stamp_snapshot(
            &[
                (r4, "t4".into(), rev4_files),
                (r3, "t3".into(), rev3_files),
                (r2, "t2".into(), rev2_files),
            ],
            true,
        );
        assert_eq!(*snap4.stamps, *full4.stamps);
        assert!(!snap4.stamps.contains_key(&a));
        assert!(!snap4.stamps.contains_key(&b));
        assert!(!snap4.stamps.contains_key(&c));
        assert_eq!(snap4.stamps.get(&d).map(String::as_str), Some("t3"));
    }

    #[test]
    fn order_publications_places_child_before_parent_on_identical_timestamp() {
        let t1 = chrono::DateTime::parse_from_rfc3339("2026-12-04T00:00:01Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let t2 = chrono::DateTime::parse_from_rfc3339("2026-12-04T00:00:02Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let t3 = chrono::DateTime::parse_from_rfc3339("2026-12-04T00:00:03Z")
            .unwrap()
            .with_timezone(&chrono::Utc);

        // Adversarial UUID order: parent UUIDs are strictly larger than child UUIDs, so a plain
        // `ORDER BY created_at DESC, revision DESC` would invert the causal order.
        let r0 = Uuid::from_u128(500);
        let r1 = Uuid::from_u128(400);
        let r2 = Uuid::from_u128(300);
        let r3 = Uuid::from_u128(200);
        let r4 = Uuid::from_u128(100);
        let row = |revision, parent_revision, created_at| PublicationRow {
            revision,
            parent_revision,
            created_at,
            manifest_ref: Value::Null,
        };
        let mut rows = vec![
            row(r1, Some(r0), t2),
            row(r3, Some(r2), t2),
            row(r0, None, t1),
            row(r4, Some(r3), t3),
            row(r2, Some(r1), t2),
        ];
        order_publications(&mut rows);
        let ordered: Vec<Uuid> = rows.iter().map(|r| r.revision).collect();
        assert_eq!(ordered, vec![r4, r3, r2, r1, r0]);
    }

    #[test]
    fn can_advance_from_rejects_pruned_window_entries_and_accepts_intact_shifts() {
        let (r1, r2, r3, r4) = (
            Uuid::from_u128(1),
            Uuid::from_u128(2),
            Uuid::from_u128(3),
            Uuid::from_u128(4),
        );
        let snap = |window: &[Uuid], full: bool| StampSnapshot {
            stamps: Arc::default(),
            entries: HashMap::new(),
            shas: HashMap::new(),
            window: window.iter().copied().collect(),
            full,
        };

        // Normal append under window_limit=3: [R2, R1] -> [R3, R2, R1]
        assert!(can_advance_from(
            &snap(&[r2, r1], false),
            &[r2, r1],
            false,
            3
        ));
        // Normal append overflowing window_limit=3: [R3, R2, R1] -> [R4, R3, R2], full=true
        assert!(can_advance_from(
            &snap(&[r3, r2, r1], false),
            &[r3, r2],
            true,
            3
        ));
        // Middle row R2 pruned: cached [R3, R2, R1], DB tail is [R3, R1] -> must reject!
        assert!(!can_advance_from(
            &snap(&[r3, r2, r1], false),
            &[r3, r1],
            false,
            3
        ));
        assert!(!can_advance_from(
            &snap(&[r3, r2, r1], true),
            &[r3, r1],
            true,
            3
        ));
        // Tail row R1 pruned while under window_limit=3: cached [R2, R1], DB tail is [R2], full=false -> must reject!
        assert!(!can_advance_from(&snap(&[r2, r1], false), &[r2], false, 3));
        // Rows older than window pruned so full flipped true -> false: must reject!
        assert!(!can_advance_from(
            &snap(&[r4, r3, r2], true),
            &[r4, r3, r2],
            false,
            3
        ));
    }
}
