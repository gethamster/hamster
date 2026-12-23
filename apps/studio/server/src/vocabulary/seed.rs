//! Starter vocabulary and bootstrap (ADR 0012). Every project starts with a few seed
//! terms for how work gets done (Brief, Spec, Plan, Task, Release), so Chief understands
//! "let's write a brief" before anything is learned. Seed terms carry no behaviour;
//! learning and people override them freely, and an Undo restores them.
//!
//! When a project's code is scanned for the first time, its inventory is split into
//! areas (top-level directories) so the first vocabulary is learned area by area, each
//! a bounded run, rather than in one huge batch.
use super::{evidence, terms};
use crate::{
    AppState,
    error::AppResult,
    knowledge_files::{
        self,
        okf::{Origin, Status},
    },
};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;
use system_product_inventory::Inventory;
use uuid::Uuid;

/// The starter terms: names for how work gets done, not for any product's domain.
pub const SEED: [(&str, &str); 5] = [
    (
        "Brief",
        "A short write-up of a problem, who has it, the outcome wanted and how success will show; the agreed starting point for a piece of work.",
    ),
    (
        "Spec",
        "What must be true for a piece of work to be done: the behaviour it adds or changes and how that is checked.",
    ),
    (
        "Plan",
        "An ordered list of steps for a piece of work, written only when someone asks for one; no work needs a plan to start or be delivered.",
    ),
    (
        "Task",
        "One piece of work small enough to be done and checked on its own, usually part of a larger piece of work.",
    ),
    (
        "Release",
        "A version of the product made available to the people who use it.",
    ),
];

/// Projects without seed terms get them; a few per call, so the loop stays short.
pub async fn seed_pending(state: &AppState) -> AppResult<()> {
    let projects: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT p.org_id,p.id FROM projects p LEFT JOIN vocabulary_settings s ON s.project_id=p.id WHERE p.archived_at IS NULL AND (s.project_id IS NULL OR NOT (s.bootstrap ? 'seeded')) ORDER BY p.id LIMIT 5",
    )
    .fetch_all(&state.pool)
    .await?;
    for (org, project) in projects {
        if let Err(error) = seed(state, org, project).await {
            tracing::warn!(%project, %error, "Seeding the project vocabulary is pending");
        }
    }
    Ok(())
}

/// Adds the seed terms a project does not already have a term for, once.
pub async fn seed(state: &AppState, org: Uuid, project: Uuid) -> AppResult<()> {
    // Read before the transaction: the background pool has one connection on a small
    // workspace, and storage can be slow.
    let graph = knowledge_files::system_graph(state, project).await?;
    let mut tx = state.pool.begin().await?;
    super::settings::ensure(&mut tx, org, project).await?;
    let seeded: bool = sqlx::query_scalar(
        "SELECT bootstrap ? 'seeded' FROM vocabulary_settings WHERE project_id=$1 FOR UPDATE",
    )
    .bind(project)
    .fetch_one(&mut *tx)
    .await?;
    if seeded {
        return Ok(());
    }
    let head: Option<Uuid> =
        sqlx::query_scalar("SELECT revision FROM knowledge_file_heads WHERE project_id=$1")
            .bind(project)
            .fetch_optional(&mut *tx)
            .await?
            .flatten();
    if head.unwrap_or(Uuid::nil()) != graph.revision {
        // Someone published meanwhile; the project stays unseeded, and the next check seeds it.
        return Ok(());
    }
    let index = graph.vocabulary();
    let taken: Vec<String> = graph.nodes.values().map(|n| n.path.clone()).collect();
    let mut files = Vec::new();
    let mut applied = Vec::new();
    for (preferred, definition) in SEED {
        let named = index
            .entries
            .values()
            .any(|e| e.spec.names().any(|n| n.eq_ignore_ascii_case(preferred)));
        if named {
            continue;
        }
        let draft = terms::Draft {
            preferred: preferred.into(),
            definition: definition.into(),
            ..terms::Draft::default()
        };
        let spec = draft.spec(Origin::Seed);
        let id = Uuid::new_v4();
        let mut paths = taken.clone();
        paths.extend(files.iter().map(|f: &(Uuid, String, String)| f.1.clone()));
        let path = terms::path_for(preferred, &paths);
        let content = terms::render(terms::Render {
            id,
            previous: None,
            spec: &spec,
            status: Status::Accepted,
            sources: &["seed:supabuild".to_owned()],
            note: "Starter vocabulary; the project's own words replace it.",
            capture_id: None,
        })?;
        files.push((id, path, content));
        applied.push(terms::Applied {
            term: id,
            operation: "seed",
            origin: Origin::Seed,
            summary: json!({"preferred":preferred,"names":[preferred],"definition":definition}),
            evidence_refs: Vec::new(),
        });
    }
    if !files.is_empty() {
        terms::apply(
            state,
            &mut tx,
            org,
            project,
            None,
            terms::system_actor(),
            head,
            &format!("vocabulary-seed:{project}"),
            "Starter vocabulary; the project's own words replace it.",
            files,
            &applied,
        )
        .await?;
    }
    sqlx::query("UPDATE vocabulary_settings SET bootstrap=bootstrap||'{\"seeded\":true}'::jsonb WHERE project_id=$1")
        .bind(project)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// The top-level area a path belongs to; root files form their own area.
fn area(path: &str) -> String {
    match path.split_once('/') {
        Some((top, rest)) if !rest.is_empty() => top.to_owned(),
        _ => "(root)".into(),
    }
}

/// Splits a first inventory into per-area evidence, most identifier-rich areas first,
/// and records each as its own item so bootstrap runs one area at a time.
pub async fn bootstrap(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    inventory: &Inventory,
) -> AppResult<usize> {
    bootstrap_arc(state, org, project, Arc::new(inventory.clone())).await
}

/// Same as [`bootstrap`], reusing an existing `Arc<Inventory>` without cloning.
pub async fn bootstrap_arc(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    inventory: Arc<Inventory>,
) -> AppResult<usize> {
    let repo = inventory.repo.clone();
    let commit = inventory.commit.clone();
    let ordered = tokio::task::spawn_blocking(move || bootstrap_areas(&inventory))
        .await
        .map_err(anyhow::Error::from)?;
    let total = ordered.len();
    for (area, (identifiers, anchors)) in ordered {
        if identifiers.is_empty() {
            continue;
        }
        evidence::record(
            state,
            org,
            project,
            evidence::Source::Inventory,
            &format!("inventory:{repo}@{commit}#{area}"),
            None,
            &format!(
                "Bootstrap area {area} of {repo} at {commit}.\nIdentifiers: {}\nAnchors: {}",
                identifiers.join(", "),
                anchors.join(", ")
            ),
        )
        .await?;
    }
    Ok(total)
}

type AreaTerms = (Vec<String>, Vec<String>);

fn bootstrap_areas(inventory: &Inventory) -> Vec<(String, AreaTerms)> {
    let mut areas: BTreeMap<String, AreaTerms> = BTreeMap::new();
    for anchor in &inventory.anchors {
        let path = match anchor {
            system_product_inventory::Anchor::Code {
                path,
                symbol: Some(_),
            }
            | system_product_inventory::Anchor::Doc {
                path,
                heading: Some(_),
            } => path.clone(),
            system_product_inventory::Anchor::Code { .. }
            | system_product_inventory::Anchor::Doc { .. } => continue,
            _ => String::from("(shared)/x"),
        };
        let entry = areas.entry(area(&path)).or_default();
        if entry.1.len() < 80 {
            entry.1.push(anchor.to_string());
        }
        if let Some(name) = anchor.to_string().rsplit(['#', ':', '/', '.']).next()
            && let Some(phrase) = system_product_inventory::identifier_phrase(name)
            && !entry.0.contains(&phrase)
            && entry.0.len() < 60
        {
            entry.0.push(phrase);
        }
    }
    let mut ordered: Vec<_> = areas.into_iter().collect();
    ordered.sort_by(|a, b| b.1.0.len().cmp(&a.1.0.len()).then_with(|| a.0.cmp(&b.0)));
    ordered
}

/// Glossaries kept as code (approved research repository sources of this project)
/// become shared evidence for the first vocabulary.
pub async fn research_glossaries(state: &AppState, org: Uuid, project: Uuid) -> AppResult<usize> {
    let files = crate::intelligence::research::project_repository_files(org, project);
    for (reference, content) in &files {
        evidence::record(
            state,
            org,
            project,
            evidence::Source::Knowledge,
            reference,
            None,
            content,
        )
        .await?;
    }
    Ok(files.len())
}

/// Bootstrap progress for status: areas recorded, and how many a run has settled.
pub async fn progress(state: &AppState, project: Uuid) -> AppResult<serde_json::Value> {
    let rows: Vec<(String, i64)> = sqlx::query_as("SELECT state,count(*) FROM vocabulary_evidence WHERE project_id=$1 AND source='inventory' AND reference LIKE 'inventory:%#%' GROUP BY state")
        .bind(project).fetch_all(&state.pool).await?;
    let total: i64 = rows.iter().map(|r| r.1).sum();
    let done: i64 = rows.iter().filter(|r| r.0 == "settled").map(|r| r.1).sum();
    Ok(json!({"areas":total,"settled":done}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn areas_are_top_level_directories() {
        assert_eq!(area("apps/web/src/brief.ts"), "apps");
        assert_eq!(area("README.md"), "(root)");
    }

    #[test]
    fn seed_terms_are_bounded_and_render_as_seed() {
        for (preferred, definition) in SEED {
            let spec = terms::Draft {
                preferred: preferred.into(),
                definition: definition.into(),
                ..terms::Draft::default()
            }
            .spec(Origin::Seed);
            terms::check_bounds(&spec).expect("seed term within bounds");
            let content = terms::render(terms::Render {
                id: Uuid::nil(),
                previous: None,
                spec: &spec,
                status: Status::Accepted,
                sources: &["seed:supabuild".to_owned()],
                note: "seed",
                capture_id: None,
            })
            .unwrap();
            let parsed = knowledge_files::okf::parse(&content).unwrap();
            assert_eq!(parsed.term.unwrap().origin, Origin::Seed);
            assert_eq!(parsed.status, Some(Status::Accepted));
        }
    }
}
