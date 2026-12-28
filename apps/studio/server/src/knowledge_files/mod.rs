//! Filesystem OKF knowledge: the only store for documents, decisions and the graph.
//! PostgreSQL stores only heads/receipts and exact S3 references, never file bytes.
pub(crate) mod acceptance;
#[cfg(test)]
mod access_lock_smoke;
mod amend;
pub mod artifacts;
#[cfg(test)]
mod binding_repair_smoke;
pub(crate) mod build;
mod changes;
#[cfg(test)]
mod connections_smoke;
pub(crate) mod context;
mod create;
pub(crate) mod decision_items;
mod decisions;
mod drafts;
pub(crate) mod graph;
pub(crate) mod grep;
pub(crate) mod guidance;
pub(crate) mod lesson_index;
mod lesson_topics;
pub(crate) mod lesson_uses;
#[cfg(test)]
mod lesson_uses_smoke;
mod lessons;
pub(crate) mod maintenance;
pub(crate) use decisions::{SameDecision, find_same_decision};
pub use maintenance::run as run_maintenance;
#[cfg(test)]
mod lifecycle_smoke;
mod normalize;
pub(crate) mod okf;
pub(crate) mod origin_threads;
mod own;
mod read_page;
pub(crate) mod request_scope;
#[cfg(test)]
mod restored_smoke;
mod retrieval;
pub(crate) use retrieval::open_decisions;
pub mod revision_lines;
mod selection;
pub(crate) mod storage;
mod studio;
#[cfg(test)]
mod tests;
pub mod thread;
mod topics;
pub(crate) mod vocabulary;
use crate::{
    AppState,
    agent_access::{self, Grant},
    error::{AppError, AppResult},
};
use futures::{StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::collections::BTreeSet;
use storage::ObjectRef;
pub use storage::Storage;
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct File {
    id: Uuid,
    path: String,
    content: String,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Publish {
    operation_id: String,
    expected_revision: Option<Uuid>,
    /// A complete snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    files: Option<Vec<File>>,
    /// A delta over `expected_revision`: files added or replaced by stable ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    changed: Option<Vec<File>>,
    /// A delta over `expected_revision`: stable IDs removed from the base.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    removed: Option<Vec<Uuid>>,
    /// Lets a new lesson without `applies_to` through: only a delivery sandbox's, which cannot
    /// name keys yet (`topics`). Never read from a request.
    #[serde(skip)]
    topic_optional: bool,
}

/// Most content bytes one document may hold. A revision holds any number of documents:
/// whole-corpus transfers go in pages or as changes against a base, so no request has to
/// carry them all.
pub(crate) const MAX_FILE_BYTES: usize = 1024 * 1024;

/// The complete file set a publication proposes: its snapshot, or its delta applied to the base.
fn proposed_files(
    base: &[(Uuid, String, String, ObjectRef)],
    files: Option<Vec<File>>,
    changed: Option<Vec<File>>,
    removed: Option<Vec<Uuid>>,
    has_base: bool,
) -> AppResult<Vec<File>> {
    match (files, changed, removed) {
        (Some(files), None, None) => Ok(files),
        (None, changed, removed) if changed.is_some() || removed.is_some() => {
            if !has_base {
                return Err(invalid(
                    "A delta needs a published base; publish the first revision as a complete snapshot.",
                ));
            }
            let changed = changed.unwrap_or_default();
            let removed: BTreeSet<Uuid> = removed.unwrap_or_default().into_iter().collect();
            if removed.iter().any(|id| !base.iter().any(|f| f.0 == *id))
                || changed.iter().any(|f| removed.contains(&f.id))
            {
                return Err(invalid(
                    "A delta may remove only files in its base, and may not change a file it removes.",
                ));
            }
            let mut all: Vec<File> = base
                .iter()
                .filter(|f| !removed.contains(&f.0) && !changed.iter().any(|c| c.id == f.0))
                .map(|f| File {
                    id: f.0,
                    path: f.1.clone(),
                    content: f.2.clone(),
                })
                .collect();
            all.extend(changed);
            Ok(all)
        }
        _ => Err(invalid(
            "Publish either files (a complete snapshot) or changed and removed (a delta).",
        )),
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Read {
    changes: Option<changes::Cursor>,
    visible: Option<Vec<Uuid>>,
    revision: Option<Uuid>,
    /// Present for a paged read (`read_page`); absent, the whole revision in one reply.
    page: Option<read_page::Page>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    project_id: Uuid,
    revision: Uuid,
    parent_revision: Option<Uuid>,
    files: Vec<ManifestFile>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestFile {
    id: Uuid,
    path: String,
    object: ObjectRef,
}
pub(crate) fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn invalid(message: &str) -> AppError {
    AppError::Invalid(message.into())
}

fn validate(files: &[File]) -> AppResult<()> {
    if files.is_empty() {
        return Err(invalid("A published revision holds at least one file."));
    }
    let mut paths = BTreeSet::new();
    let mut ids = BTreeSet::new();
    for file in files {
        if file.path.len() > 512
            || !file.path.ends_with(".md")
            || file.path.starts_with('/')
            || file.path.contains(['\\', '\0'])
            || file
                .path
                .split('/')
                .any(|p| p.is_empty() || p == "." || p == "..")
            || !paths.insert(&file.path)
            || !ids.insert(file.id)
        {
            return Err(invalid(
                "Knowledge IDs and relative Markdown paths must be unique and scoped.",
            ));
        }
        if matches!(file.path.rsplit('/').next(), Some("index.md" | "log.md")) {
            return Err(invalid(
                "Reserved OKF index.md and log.md paths are not concept documents; this endpoint publishes concepts only.",
            ));
        }
        if file.content.len() > MAX_FILE_BYTES {
            return Err(invalid(&format!(
                "The document {} is larger than 1 MiB. Split it into smaller documents.",
                file.path
            )));
        }
        // Preserve the original UTF-8 bytes, including unknown provenance/extension fields.
        let normalized = file.content.replace("\r\n", "\n");
        let rest = normalized
            .strip_prefix("---\n")
            .ok_or_else(|| invalid("OKF requires YAML frontmatter."))?;
        let (yaml, _) = rest
            .split_once("\n---\n")
            .ok_or_else(|| invalid("OKF frontmatter is not closed."))?;
        let metadata: serde_yaml::Value =
            serde_yaml::from_str(yaml).map_err(|_| invalid("Invalid OKF YAML frontmatter."))?;
        if !metadata.is_mapping()
            || metadata["type"]
                .as_str()
                .is_none_or(|t| t.trim().is_empty())
        {
            return Err(invalid("OKF concept frontmatter requires a nonempty type."));
        }
        // These are content claims only. They never assign acceptance or access rights.
    }
    lessons(files)?;
    terms(files)
}

/// A term (`type: term`) names one concept in the project's own words. It must be well
/// formed, cite its evidence, keep one term per capture, and never silently share a
/// name with another current term: a shared name needs an `ambiguous_with` link, or
/// one of the two must supersede the other.
fn terms(files: &[File]) -> AppResult<()> {
    let mut captures = BTreeSet::new();
    let mut current: Vec<(&File, okf::Concept, okf::TermSpec)> = Vec::new();
    for file in files {
        let Ok(concept) = okf::parse(&file.content) else {
            continue;
        };
        if !okf::is_term(&concept.kind) {
            continue;
        }
        let spec = okf::term(&file.content).map_err(invalid)?;
        if concept.sources.is_empty() {
            return Err(invalid(
                "A term needs supabuild.source: the evidence its names come from.",
            ));
        }
        if let Some(capture) = concept.capture_id.as_deref()
            && !captures.insert(capture.to_owned())
        {
            return Err(AppError::Conflict(format!(
                "Capture {capture} already has a term; revise that term instead of adding another."
            )));
        }
        if matches!(
            concept.status,
            None | Some(okf::Status::Accepted | okf::Status::Proposed)
        ) {
            current.push((file, concept, spec));
        }
    }
    let refers = |from: &(&File, okf::Concept, okf::TermSpec), to: &File, rels: &[&str]| {
        from.1.links.iter().any(|l| {
            rels.contains(&l.rel.as_str())
                && (okf::target_id(&l.target) == Some(to.id)
                    || okf::link_paths(&from.0.path, &l.target).any(|p| p == to.path))
        })
    };
    let mut named: std::collections::BTreeMap<vocabulary::Phrase, usize> = Default::default();
    for (i, term) in current.iter().enumerate() {
        for name in term.2.names() {
            let Some(phrase) = vocabulary::Phrase::of(name) else {
                continue;
            };
            match named.get(&phrase) {
                Some(&j) if j != i => {
                    let other = &current[j];
                    let declared = refers(term, other.0, &["ambiguous_with", "supersedes"])
                        || refers(other, term.0, &["ambiguous_with", "supersedes"]);
                    if !declared {
                        return Err(AppError::Conflict(format!(
                            "Terms \"{}\" and \"{}\" both answer to \"{name}\". Link them with ambiguous_with, supersede one, or rename.",
                            other.2.preferred, term.2.preferred
                        )));
                    }
                }
                _ => {
                    named.insert(phrase, i);
                }
            }
        }
    }
    Ok(())
}

/// A lesson is what earlier work learned, written so later work matching it knows it. It
/// applies without an accept, so it needs no provenance to be published; a capture ID, when
/// given, still yields at most one lesson so retries cannot duplicate it. Near-duplicates of
/// a lesson already published are refused by `lessons::duplicate_guard`.
fn lessons(files: &[File]) -> AppResult<()> {
    let mut captures = BTreeSet::new();
    for file in files {
        let Ok(concept) = okf::parse(&file.content) else {
            continue;
        };
        if !okf::is_lesson(&concept.kind) {
            continue;
        }
        if concept.title.trim().is_empty() {
            return Err(invalid(
                "A lesson needs a title: the symptom and the fix in a few words.",
            ));
        }
        if let Some(capture) = concept.capture_id.as_deref()
            && !captures.insert(capture.to_owned())
        {
            return Err(AppError::Conflict(format!(
                "Capture {capture} already has a lesson; revise that lesson instead of adding another."
            )));
        }
    }
    Ok(())
}

/// Agents author proposals only. Decided files (accepted, superseded, retired) keep their
/// exact bytes; lifecycle changes come from human acceptance (ADR 0007). A rejected proposal
/// may only be revised back into a proposal (decision 8a7ff55c, rule 4).
fn lifecycle_guard(base: &[(Uuid, String, String, ObjectRef)], files: &[File]) -> AppResult<()> {
    let status = |content: &str| okf::parse(content).ok().and_then(|c| c.status);
    for (id, path, content, _) in base {
        let was = status(content);
        let decided = was.is_some_and(|s| s != okf::Status::Proposed);
        let reopened = was == Some(okf::Status::Rejected)
            && files
                .iter()
                .any(|f| f.id == *id && status(&f.content) == Some(okf::Status::Proposed));
        if decided && !reopened && !files.iter().any(|f| f.id == *id && f.content == *content) {
            return Err(AppError::Conflict(format!(
                "{path} is a decided record: it can't be removed, and only a person's decision changes its status. To change its text, edit it: the edit becomes its pending version, which a person accepts. Author a proposal that supersedes it only for a genuinely different decision."
            )));
        }
    }
    for file in files {
        let unchanged = base.iter().any(|b| b.0 == file.id && b.2 == file.content);
        let claimed = okf::parse(&file.content).ok().and_then(|c| c.status);
        if !unchanged && claimed.is_some_and(|s| s != okf::Status::Proposed) {
            return Err(invalid(
                "Only human acceptance in Studio records accepted, rejected or superseded; publish the decision as proposed.",
            ));
        }
    }
    Ok(())
}

/// An agent's edit of an accepted document's file (Chief's checkpoint) is its pending version,
/// as `create knowledge/<id>/revisions` makes one (decision 8a7ff55c, rule 5b): the accepted
/// bytes stay and a proposal marked `revises` carries the edit, so an edit never ends in a
/// copy that supersedes the document. Its id comes from the operation and the document, so a
/// retry publishes the same pending version.
fn pending_edits(
    project: Uuid,
    operation: &str,
    base: &[(Uuid, String, String, ObjectRef)],
    files: Vec<File>,
) -> AppResult<Vec<File>> {
    let mut out = Vec::with_capacity(files.len());
    for file in files {
        let accepted = base.iter().find(|b| {
            b.0 == file.id
                && b.2 != file.content
                && okf::parse(&b.2).ok().and_then(|c| c.status) == Some(okf::Status::Accepted)
        });
        // A status other than proposed or accepted is a decision, which `lifecycle_guard` refuses.
        let claimed = okf::parse(&file.content).ok().and_then(|c| c.status);
        let (
            Some((id, path, content, _)),
            None | Some(okf::Status::Proposed | okf::Status::Accepted),
        ) = (accepted, claimed)
        else {
            out.push(file);
            continue;
        };
        let Ok((mut meta, body)) = okf::split(&file.content) else {
            out.push(file);
            continue;
        };
        let kept = File {
            id: *id,
            path: path.clone(),
            content: content.clone(),
        };
        // What only a decision writes is not an edit: the same text without it changes nothing.
        let bare = |text: &str| {
            okf::split(text).ok().map(|(mut meta, body)| {
                acceptance::strip_lifecycle(&mut meta, false);
                (meta, body)
            })
        };
        if bare(content) == bare(&file.content) {
            out.push(kept);
            continue;
        }
        amend::noted(content, &mut meta, None);
        out.push(kept);
        out.push(amend::pending_version(
            project,
            &format!("{operation}:{id}"),
            *id,
            path,
            meta,
            &body,
        )?);
    }
    Ok(out)
}

/// An agent's new or changed file is first repaired into the shape it meant
/// (`normalize::repair`). It never carries what only a decision writes: those keys
/// are dropped, so a proposal can't claim who decided it or through which channel. Its
/// `status` stays for `lifecycle_guard`, which lets only `proposed` through.
fn strip_decision(base: &[(Uuid, String, String, ObjectRef)], file: File) -> AppResult<File> {
    if base.iter().any(|b| b.0 == file.id && b.2 == file.content) {
        return Ok(file);
    }
    let mut file = normalize::file(File {
        content: normalize::storable(file.content),
        ..file
    });
    // `validate` still reports content whose frontmatter is not YAML.
    let Ok((mut metadata, body)) = okf::split(&file.content) else {
        return Ok(file);
    };
    if acceptance::strip_lifecycle(&mut metadata, true) {
        file.content = okf::compose(&metadata, &body).map_err(invalid)?;
    }
    Ok(file)
}

/// Called only after the owning external-agent boundary admits and guards the grant.
pub async fn execute(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    args: &Value,
) -> AppResult<Value> {
    let storage = Storage::configured()?;
    execute_with_storage(state, grant, operation, args, &storage).await
}

/// The current graph of a project as one person may read it; empty before the
/// first publication.
pub(crate) async fn current_graph(
    state: &AppState,
    actor: Uuid,
    project: Uuid,
) -> AppResult<std::sync::Arc<graph::Graph>> {
    let org: Uuid =
        sqlx::query_scalar("SELECT org_id FROM resources WHERE id=$1 AND kind='project'")
            .bind(project)
            .fetch_optional(&state.pool)
            .await?
            .ok_or(AppError::NotFound)?;
    let authority = Authority {
        actor_id: actor,
        org_id: org,
        project_id: project,
        grant: None,
        native: None,
    };
    if head(state, project).await?.is_none() {
        authorize(state, &authority, "read").await?;
        return Ok(std::sync::Arc::new(graph::Graph::build(
            Uuid::nil(),
            Vec::new(),
        )));
    }
    retrieval::graph_at(state, &authority, None, &Storage::configured()?).await
}

/// The complete current graph System reads for vocabulary learning: every file at
/// the head revision, with no person's view applied. Never returned to a caller.
pub(crate) async fn system_graph(
    state: &AppState,
    project: Uuid,
) -> AppResult<std::sync::Arc<graph::Graph>> {
    let Some(revision) = head(state, project).await? else {
        return Ok(std::sync::Arc::new(graph::Graph::build(
            Uuid::nil(),
            Vec::new(),
        )));
    };
    retrieval::published_graph(state, project, Some(revision), &Storage::configured()?).await
}

/// The documents among `ids` that every one of `members` may read in `project`, by the same
/// project and per-file checks a member's own read gets. For posting to an audience (a chat
/// channel) rather than to one person.
pub(crate) async fn readable_by_all(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    members: &[Uuid],
    ids: Vec<Uuid>,
) -> AppResult<BTreeSet<Uuid>> {
    let mut visible: BTreeSet<Uuid> = ids.into_iter().collect();
    for member in members {
        if visible.is_empty() {
            break;
        }
        let authority = Authority {
            actor_id: *member,
            org_id: org,
            project_id: project,
            grant: None,
            native: None,
        };
        match authorize(state, &authority, "read").await {
            Ok(()) => {}
            Err(AppError::Forbidden | AppError::NotFound) => return Ok(BTreeSet::new()),
            Err(error) => return Err(error),
        }
        visible = readable_files(state, &authority, visible.into_iter().collect()).await?;
    }
    Ok(visible)
}

/// Whether `actor_id` may approve (decide) `doc_id` in `project_id`: checks both
/// project-level `approve` and file-level `approve` (including governed document policies).
pub(crate) async fn can_approve(
    state: &AppState,
    actor_id: Uuid,
    org_id: Uuid,
    project_id: Uuid,
    doc_id: Uuid,
) -> AppResult<bool> {
    let authority = Authority {
        actor_id,
        org_id,
        project_id,
        grant: None,
        native: None,
    };
    amend::may_approve(state, &authority, doc_id).await
}

/// Trusted identity supplied by either the existing grant boundary or native context.
struct Authority<'a> {
    actor_id: Uuid,
    org_id: Uuid,
    project_id: Uuid,
    grant: Option<&'a Grant>,
    native: Option<&'a crate::intelligence::ExecutionContext>,
}
impl Authority<'_> {
    // Private activity metadata. The timeline removes connection IDs before rendering.
    fn connection(&self) -> Option<Uuid> {
        self.grant
            .map(|grant| grant.id)
            .or_else(|| self.native.and_then(|context| context.external_grant_id))
    }
}

impl<'a> From<&'a Grant> for Authority<'a> {
    fn from(grant: &'a Grant) -> Self {
        Self {
            actor_id: grant.actor_id,
            org_id: grant.org_id,
            project_id: grant.project_id,
            grant: Some(grant),
            native: None,
        }
    }
}
async fn authorize(state: &AppState, authority: &Authority<'_>, action: &str) -> AppResult<()> {
    if let Some(grant) = authority.grant {
        let current = agent_access::active_grant(state, grant.id, authority.project_id).await?;
        if current.actor_id != authority.actor_id
            || current.project_id != authority.project_id
            || current.org_id != authority.org_id
        {
            return Err(AppError::Forbidden);
        }
    }
    if let Some(context) = authority.native {
        if let Some(id) = context.external_grant_id {
            let grant = if action == "read"
                && let Some(conversation) = context.conversation_id
            {
                agent_access::active_grant_for_chat_link(
                    state,
                    id,
                    authority.project_id,
                    conversation,
                )
                .await?
            } else {
                agent_access::active_grant(state, id, authority.project_id).await?
            };
            if grant.actor_id != authority.actor_id
                || grant.project_id != authority.project_id
                || grant.org_id != authority.org_id
            {
                return Err(AppError::Forbidden);
            }
        }
        let audience: Vec<Uuid> = context
            .audience
            .iter()
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if audience.len() > 500 {
            return Err(AppError::Forbidden);
        }
        if !audience.is_empty() {
            let permitted: i64 = sqlx::query_scalar(
                "SELECT count(DISTINCT actor.id) \
                 FROM unnest($3::uuid[]) AS actor(id) \
                 CROSS JOIN LATERAL authz_permitted_resources($1, actor.id, ARRAY[$2]::uuid[], 'read') AS r(id)",
            )
            .bind(authority.org_id)
            .bind(authority.project_id)
            .bind(&audience)
            .fetch_one(&state.pool)
            .await?;
            if permitted != audience.len() as i64 {
                return Err(AppError::Forbidden);
            }
        }
    }
    state
        .authz
        .check(
            authority.actor_id,
            authority.org_id,
            authority.project_id,
            action,
        )
        .await
}

fn empty_read(operation: &str) -> AppResult<Value> {
    Ok(match operation {
        "knowledge.search" => json!({"revision":null,"results":[]}),
        "knowledge.list" => json!({"revision":null,"documents":[]}),
        "knowledge.lesson_index" => lesson_index::empty(),
        "knowledge.read" => json!({"revision":null,"files":[]}),
        "knowledge.accepted" => json!({"decisions":[]}),
        "vocabulary.glossary" | "vocabulary.terms" => json!({"revision":null,"terms":[]}),
        "vocabulary.coverage" => {
            json!({"revision":null,"coverage":vocabulary::Coverage::default(),"ratio":1.0})
        }
        "knowledge.context" => json!({"revision":null,"applicableDecisions":[],"method":[],
            "selection":{"complete":true,"unresolved":[]},"openProposals":[],"documents":[],"historical":[],"openQuestions":[],"relatedWork":[]}),
        _ => return Err(invalid("Select a project for filesystem knowledge.")),
    })
}

/// Linked files retain their document resource's live policy, including private ancestry.
async fn authorize_file(
    state: &AppState,
    authority: &Authority<'_>,
    id: Uuid,
    action: &str,
) -> AppResult<()> {
    if !governed_file(&state.pool, authority, id).await? {
        return Ok(());
    }
    state
        .authz
        .check(authority.actor_id, authority.org_id, id, action)
        .await?;
    if let Some(context) = authority.native {
        for member in &context.audience {
            state
                .authz
                .check(*member, authority.org_id, id, "read")
                .await?;
        }
    }
    Ok(())
}

/// [`authorize_file`] for a member's own authority, inside the transaction that then writes:
/// it takes no connection of its own.
async fn authorize_file_in(
    state: &AppState,
    conn: &mut sqlx::PgConnection,
    authority: &Authority<'_>,
    id: Uuid,
    action: &str,
) -> AppResult<()> {
    if !governed_file(&mut *conn, authority, id).await? {
        return Ok(());
    }
    state
        .authz
        .check_in_tx(conn, authority.actor_id, authority.org_id, id, action)
        .await
}

/// Whether file `id` has a document resource whose policy applies; refused when that resource
/// belongs elsewhere.
async fn governed_file(
    db: impl sqlx::PgExecutor<'_>,
    authority: &Authority<'_>,
    id: Uuid,
) -> AppResult<bool> {
    let resource = sqlx::query("SELECT org_id,project_id,kind,data FROM resources WHERE id=$1")
        .bind(id)
        .fetch_optional(db)
        .await?;
    let Some(resource) = resource else {
        return Ok(false);
    };
    if resource.get::<Uuid, _>("org_id") != authority.org_id
        || resource.get::<Option<Uuid>, _>("project_id") != Some(authority.project_id)
        || resource.get::<String, _>("kind") != "document"
        || resource.get::<Value, _>("data")["format"] != "okf"
    {
        return Err(AppError::Forbidden);
    }
    Ok(true)
}

async fn readable_files(
    state: &AppState,
    authority: &Authority<'_>,
    ids: Vec<Uuid>,
) -> AppResult<BTreeSet<Uuid>> {
    authorized_files(state, authority, ids, "read").await
}

/// Set-based equivalent of running [`authorize`] for the project followed by [`authorize_file`]
/// over `ids`: project-level `action` (including active grant and native audience checks) is
/// enforced unconditionally on every call — even when `ids` is empty or no file has a governed
/// resource row. Files with no row in `resources` inherit project access, and governed files
/// are checked in one resource read, one `filter_visible` call for the actor, and (for native
/// contexts) one set-based `authz_permitted_resources` query across the conversation audience.
async fn authorized_files(
    state: &AppState,
    authority: &Authority<'_>,
    ids: Vec<Uuid>,
    action: &str,
) -> AppResult<BTreeSet<Uuid>> {
    authorize(state, authority, action).await?;
    if ids.is_empty() {
        return Ok(BTreeSet::new());
    }
    let rows = sqlx::query("SELECT id,org_id,project_id,kind,data FROM resources WHERE id=ANY($1)")
        .bind(&ids)
        .fetch_all(&state.pool)
        .await?;
    let mut governed = BTreeSet::new();
    let mut candidates = Vec::new();
    for row in rows {
        let id: Uuid = row.get("id");
        governed.insert(id);
        if row.get::<Uuid, _>("org_id") == authority.org_id
            && row.get::<Option<Uuid>, _>("project_id") == Some(authority.project_id)
            && row.get::<String, _>("kind") == "document"
            && row.get::<Value, _>("data")["format"] == "okf"
        {
            candidates.push(id);
        }
    }
    let mut allowed: BTreeSet<Uuid> = ids
        .into_iter()
        .filter(|id| !governed.contains(id))
        .collect();
    if candidates.is_empty() {
        return Ok(allowed);
    }
    let mut actor_visible = Vec::with_capacity(candidates.len());
    for chunk in candidates.chunks(500) {
        let mut visible = state
            .authz
            .filter_visible(authority.actor_id, authority.org_id, chunk.to_vec(), action)
            .await?;
        actor_visible.append(&mut visible);
    }
    if actor_visible.is_empty() {
        return Ok(allowed);
    }
    if let Some(context) = authority.native {
        let audience: Vec<Uuid> = context
            .audience
            .iter()
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if !audience.is_empty() {
            let needed = audience.len() as i64;
            for chunk in actor_visible.chunks(500) {
                let shared: Vec<Uuid> = sqlx::query_scalar(
                    "WITH allowed AS (SELECT actor.id AS actor_id,r.id AS resource_id FROM unnest($3::uuid[]) AS actor(id) CROSS JOIN LATERAL authz_permitted_resources($1,actor.id,$2::uuid[],'read') AS r(id)) SELECT resource_id FROM allowed GROUP BY resource_id HAVING count(DISTINCT actor_id)=$4",
                )
                .bind(authority.org_id)
                .bind(chunk)
                .bind(&audience)
                .bind(needed)
                .fetch_all(&state.pool)
                .await?;
                allowed.extend(shared);
            }
            return Ok(allowed);
        }
    }
    allowed.extend(actor_visible);
    Ok(allowed)
}

async fn filter_snapshot(
    state: &AppState,
    authority: &Authority<'_>,
    snapshot: &mut Snapshot,
) -> AppResult<()> {
    let visible = readable_files(
        state,
        authority,
        snapshot.files.iter().map(|file| file.0).collect(),
    )
    .await?;
    snapshot.files.retain(|file| visible.contains(&file.0));
    Ok(())
}

async fn authorize_changes(
    state: &AppState,
    authority: &Authority<'_>,
    base: &[(Uuid, String, String, ObjectRef)],
    files: &[File],
) -> AppResult<()> {
    for (id, path, content, _) in base {
        if !files
            .iter()
            .any(|file| file.id == *id && file.path == *path && file.content == *content)
        {
            authorize_file(state, authority, *id, "edit").await?;
        }
    }
    for file in files {
        if !base.iter().any(|old| old.0 == file.id) {
            authorize_file(state, authority, file.id, "edit").await?;
        }
    }
    Ok(())
}

/// A delivery sandbox's lesson or proposal, published on its thread (`team_work::sandbox_writes`).
/// As `knowledge.create`, except that a lesson whose thread gives no topic is published without
/// one: the sandbox cannot name keys yet, and a topic proposal offers one later.
pub(crate) async fn create_for_delivery(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
    args: &Value,
) -> AppResult<Value> {
    let project = context.project_id.ok_or(AppError::Forbidden)?;
    let authority = Authority {
        actor_id: context.actor_id,
        org_id: context.organization_id,
        project_id: project,
        grant: None,
        native: Some(context),
    };
    let input: create::Create = serde_json::from_value(args.clone()).map_err(|_| {
        invalid("Provide operationId, a relative Markdown path and the document content.")
    })?;
    let storage = Storage::configured()?;
    create::create(
        state,
        &authority,
        input,
        &storage,
        create::Author::DeliverySandbox,
    )
    .await
}

/// Native Chief operations retain their verified conversation and audience authority.
pub async fn execute_native(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
    operation: &str,
    args: &Value,
) -> AppResult<Value> {
    let Some(project) = context.project_id else {
        // Organization conversations have no project corpus to search or preload.
        if !args["revision"].is_null() {
            return Err(invalid("Select a project for filesystem knowledge."));
        }
        let empty = empty_read(operation)?;
        if context.external_grant_id.is_some() {
            return Err(AppError::Forbidden);
        }
        let mut tx = state.pool.begin().await?;
        crate::intelligence::knowledge::guard_read(
            state,
            &mut tx,
            context,
            context.organization_id,
            true,
        )
        .await?;
        tx.commit().await?;
        return Ok(empty);
    };
    let authority = Authority {
        actor_id: context.actor_id,
        org_id: context.organization_id,
        project_id: project,
        grant: None,
        native: Some(context),
    };
    let storage = Storage::configured()?;
    if operation == "knowledge.decide" {
        return acceptance::decide_native(state, context, &authority, args).await;
    }
    if operation == "knowledge.draft" {
        return drafts::execute(state, context, args, &storage).await;
    }
    match execute_authorized(state, &authority, operation, args, &storage).await {
        Err(AppError::NotFound) if operation == "knowledge.read" && args["revision"].is_null() => {
            authorize(state, &authority, "read").await?;
            let head: Option<Uuid> = sqlx::query_scalar::<_, Option<Uuid>>(
                "SELECT revision FROM knowledge_file_heads WHERE project_id=$1",
            )
            .bind(project)
            .fetch_optional(&state.pool)
            .await?
            .flatten();
            if head.is_some() {
                return Err(AppError::NotFound);
            }
            Ok(json!({"revision":null,"files":[]}))
        }
        result => result,
    }
}

/// One knowledge hit returned by a single-project BM25 search inside `projects.search`.
#[derive(Clone, Debug)]
pub(crate) struct ProjectKnowledgeHit {
    pub(crate) id: Uuid,
    pub(crate) title: String,
    pub(crate) doc_type: String,
    pub(crate) standing: String,
    pub(crate) path: String,
    pub(crate) snippet: String,
    pub(crate) rationale: Option<String>,
    pub(crate) score: f64,
    pub(crate) rank: usize,
    pub(crate) revision: Uuid,
}

/// Runs a BM25 knowledge search on one project under a caller-verified per-project `state` and
/// `context`. Returns an empty list when the project has no published knowledge head.
pub(crate) async fn search_project_native_with_storage(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
    project_id: Uuid,
    query: &str,
    standing: Option<&str>,
    types: &[String],
    limit: usize,
    storage: &Storage,
) -> AppResult<Vec<ProjectKnowledgeHit>> {
    let authority = Authority {
        actor_id: context.actor_id,
        org_id: context.organization_id,
        project_id,
        grant: None,
        native: Some(context),
    };
    let graph = match retrieval::graph_at(state, &authority, None, storage).await {
        Ok(graph) => graph,
        Err(AppError::NotFound) if head(state, project_id).await?.is_none() => {
            return Ok(Vec::new());
        }
        Err(error) => return Err(error),
    };
    let hits = graph.search_current(query, standing, types, limit);
    let mut results = Vec::with_capacity(hits.len());
    for (rank, (id, score)) in hits.into_iter().enumerate() {
        let summary = graph.summary(id);
        results.push(ProjectKnowledgeHit {
            id,
            title: summary["title"].as_str().unwrap_or_default().to_owned(),
            doc_type: summary["type"].as_str().unwrap_or_default().to_owned(),
            standing: summary["standing"].as_str().unwrap_or_default().to_owned(),
            path: summary["path"].as_str().unwrap_or_default().to_owned(),
            snippet: graph.snippet(id, query),
            rationale: graph.rationale(id).map(str::to_owned),
            score: (score * 1000.0).round() / 1000.0,
            rank,
            revision: graph.revision,
        });
    }
    Ok(results)
}

/// Reads one knowledge document in `project_id` under a caller-verified per-project `state`
/// and `context`, reusing `knowledge.get` + provenance with an explicit [`Storage`]. `args` name
/// it by `id` or `path`.
pub(crate) async fn get_project_document_native_with_storage(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
    project_id: Uuid,
    args: &Value,
    storage: &Storage,
) -> AppResult<Value> {
    let authority = Authority {
        actor_id: context.actor_id,
        org_id: context.organization_id,
        project_id,
        grant: None,
        native: Some(context),
    };
    execute_authorized(state, &authority, "knowledge.get", args, storage).await
}

/// Native history reads use the same project, file and audience authority as
/// knowledge reads; a published file need not also be linked to a thread.
pub(crate) async fn native_history(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
    file: Uuid,
    revision: Option<Uuid>,
) -> AppResult<Value> {
    let args = json!({"id":file,"revision":revision});
    let found = execute_native(state, context, "knowledge.get", &args).await?;
    if let Some(revision) = revision {
        let content = found["document"]["content"]
            .as_str()
            .ok_or(AppError::NotFound)?;
        let body = okf::split(content)
            .map(|(_, body)| body)
            .unwrap_or_else(|_| content.to_owned());
        return Ok(
            json!({"id":revision,"revision":revision,"documentId":file,"body":body,"content":content}),
        );
    }
    let project = context.project_id.ok_or(AppError::Forbidden)?;
    let mut history = studio::history(state, project, file, &Storage::configured()?).await?;
    // Preserve the context endpoint's revision shape while reusing the owning
    // history implementation, including its bounded publication window.
    for entry in history.as_array_mut().ok_or(AppError::NotFound)? {
        entry["id"] = entry["revision"].clone();
        entry["createdAt"] = entry["at"].clone();
    }
    execute_native(state, context, "knowledge.get", &args).await?;
    Ok(history)
}

/// Explicit storage injection lets live tests use the same publication boundary.
pub async fn execute_with_storage(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    args: &Value,
    storage: &Storage,
) -> AppResult<Value> {
    execute_authorized(state, &Authority::from(grant), operation, args, storage).await
}
async fn execute_authorized(
    state: &AppState,
    grant: &Authority<'_>,
    operation: &str,
    args: &Value,
    storage: &Storage,
) -> AppResult<Value> {
    match operation {
        "knowledge.publish" => {
            // Require an explicit null for the initial revision; omission is not an accidental create.
            if args.get("expectedRevision").is_none() {
                return Err(invalid(
                    "Provide expectedRevision, null only for the initial publication.",
                ));
            }
            let input: Publish = serde_json::from_value(args.clone())
                .map_err(|_| invalid("Invalid knowledge publication."))?;
            publish(state, grant, input, storage).await
        }
        "knowledge.create" => {
            if args.get("threadId").is_some_and(|id| {
                !id.is_null()
                    && id
                        .as_str()
                        .and_then(|id| Uuid::parse_str(id).ok())
                        .is_none()
            }) {
                return Err(invalid("Give thread as a thread ID from read threads."));
            }
            let input: create::Create = serde_json::from_value(args.clone()).map_err(|_| {
                invalid("Provide operationId, a relative Markdown path and the document content.")
            })?;
            create::create(state, grant, input, storage, create::Author::Member).await
        }
        "knowledge.attach" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Attach {
                thread_id: Uuid,
                document_id: Uuid,
            }
            let input: Attach = serde_json::from_value(args.clone()).map_err(|_| {
                invalid("Give document as a document ID from read knowledge, and the thread's ID.")
            })?;
            thread::attach(state, grant, input.thread_id, input.document_id).await
        }
        "knowledge.lesson_topics" => {
            let input: lesson_topics::Propose = serde_json::from_value(args.clone())
                .map_err(|_| invalid("Provide operationId."))?;
            lesson_topics::propose(state, grant, input, storage).await
        }
        "knowledge.amend" => {
            let input: amend::Amend = serde_json::from_value(args.clone()).map_err(|_| {
                invalid("Provide operationId, the document id, the revision you read and the amendment.")
            })?;
            amend::amend(state, grant, input, storage).await
        }
        "knowledge.revise" => {
            let input: own::Revise = serde_json::from_value(args.clone()).map_err(|_| {
                invalid("Provide operationId, the document id, the revision you read and the new content.")
            })?;
            own::revise(state, grant, input, storage).await
        }
        "knowledge.accepted" => {
            authorize(state, grant, "read").await?;
            let accepted = acceptance::current(
                state,
                grant.actor_id,
                grant.org_id,
                grant.project_id,
                args["appliesTo"]
                    .as_str()
                    .or(args["applicability"].as_str()),
            )
            .await?;
            if let Some(expected) = args.get("referencesAt") {
                if expected != &json!(head(state, grant.project_id).await?) {
                    return Err(AppError::Conflict(
                        "Knowledge changed. Search again.".into(),
                    ));
                }
                let mut refs: Vec<Value> =
                    serde_json::from_value(accepted).map_err(anyhow::Error::from)?;
                let ids = refs
                    .iter()
                    .filter_map(|r| serde_json::from_value(r["fileId"].clone()).ok())
                    .collect();
                let visible = readable_files(state, grant, ids).await?;
                refs.retain(|r| {
                    serde_json::from_value::<Uuid>(r["fileId"].clone())
                        .is_ok_and(|id| visible.contains(&id))
                });
                let more = refs.len() > 20;
                refs.truncate(20);
                return Ok(json!({"references":refs,"more":more}));
            }
            let mut decisions = Vec::new();
            for reference in accepted.as_array().into_iter().flatten() {
                let revision = serde_json::from_value(reference["revision"].clone())
                    .map_err(anyhow::Error::from)?;
                let snapshot = read(state, grant, Some(revision), storage).await?;
                let file = snapshot["files"]
                    .as_array()
                    .and_then(|files| files.iter().find(|f| f["id"] == reference["fileId"]));
                let Some(file) = file else { continue };
                decisions.push(json!({"acceptance":reference,"file":file}));
            }
            authorize(state, grant, "read").await?;
            Ok(json!({"decisions":decisions}))
        }
        // Before the first publication there is no revision: an empty corpus, not an error.
        "knowledge.search" | "knowledge.list" | "knowledge.context" | "knowledge.lesson_index"
            if args["revision"].is_null() && head(state, grant.project_id).await?.is_none() =>
        {
            authorize(state, grant, "read").await?;
            let mut package = empty_read(operation)?;
            if operation == "knowledge.context" {
                package["verdictMode"] = json!(
                    crate::source::changes::project_verdict_mode(state, grant.project_id).await?
                );
            }
            Ok(package)
        }
        "knowledge.search"
        | "knowledge.list"
        | "knowledge.neighbors"
        | "knowledge.lesson_index" => {
            retrieval::execute(state, grant, operation, args, storage).await
        }
        "knowledge.get" => {
            let found = retrieval::execute(state, grant, operation, args, storage).await?;
            let found = retrieval::with_provenance(state, grant.project_id, found, storage).await?;
            let found = origin_threads::with_threads(state, grant, found).await?;
            with_discussion(state, grant.org_id, found).await
        }
        "knowledge.context" => {
            authorize(state, grant, "read").await?;
            let Some(request) = args["request"].as_str() else {
                return Err(invalid(
                    "Provide the feature request text, an optional revision and optional seed document IDs.",
                ));
            };
            if request.trim().is_empty() || request.len() > 8000 {
                return Err(invalid("Provide a feature request up to 8000 characters."));
            }
            let overlap_fut = Box::pin(crate::workspace::overlap::check(
                state,
                grant.actor_id,
                grant.org_id,
                grant.project_id,
                request,
                None,
            ));
            let (package, overlap) =
                tokio::join!(context::prepare(state, grant, args, storage), overlap_fut);
            let mut package = package?;
            // The overlap check (decision 144ffc24): other threads on the same idea, judged by
            // meaning, which Chief names before it opens a thread.
            package["overlap"] = overlap.json();
            package["verdictMode"] =
                json!(crate::source::changes::project_verdict_mode(state, grant.project_id).await?);
            Ok(package)
        }
        // Line search for a delivery sandbox's `knowledge search` (`team.knowledge.search`);
        // no client catalog offers it.
        "knowledge.grep" => {
            let revision: Option<Uuid> = serde_json::from_value(args["revision"].clone())
                .map_err(|_| invalid("Give revision as a revision ID."))?;
            let mut rest = args.clone();
            if let Some(fields) = rest.as_object_mut() {
                fields.remove("revision");
            }
            let input: grep::Grep = serde_json::from_value(rest).map_err(|_| {
                invalid("Give pattern and optional regex, ignoreCase, word, path and after.")
            })?;
            let graph = retrieval::graph_at(state, grant, revision, storage).await?;
            let mut result = grep::page(
                &input,
                graph.nodes.values().map(|node| {
                    let summary = graph.summary(node.id);
                    (
                        node.path.as_str(),
                        node.content.as_str(),
                        json!({"id": node.id, "title": summary["title"], "type": summary["type"]}),
                    )
                }),
            )
            .map_err(|message| invalid(&message))?;
            result["revision"] = json!(graph.revision);
            Ok(result)
        }
        "vocabulary.glossary"
        | "vocabulary.terms"
        | "vocabulary.term"
        | "vocabulary.coverage"
        | "vocabulary.status"
        | "vocabulary.changes" => {
            vocabulary::read::execute(state, grant, operation, args, storage).await
        }
        "knowledge.read" => {
            let input: Read = serde_json::from_value(args.clone())
                .map_err(|_| invalid("Invalid knowledge read."))?;
            if let Some(ids) = input.visible {
                if ids.len() > 200 {
                    return Err(invalid("Check at most 200 documents at once."));
                }
                let visible = readable_files(state, grant, ids).await?;
                let mut result = json!({"visible":visible});
                if let Some(revision) = input.revision {
                    let (_, base) =
                        manifest_at(state, grant.project_id, Some(revision), storage).await?;
                    for file in base.files.iter().filter(|file| visible.contains(&file.id)) {
                        result["base"][file.id.to_string()] =
                            json!([file.path, file.object.sha256()]);
                    }
                }
                return Ok(result);
            }
            if let Some(cursor) = input.changes {
                return changes::read(state, grant, storage, cursor, input.revision).await;
            }
            match input.page {
                Some(page) => read_page::read(state, grant, input.revision, page, storage).await,
                None => read(state, grant, input.revision, storage).await,
            }
        }
        _ => Err(invalid("Unknown knowledge operation.")),
    }
}

async fn publish(
    state: &AppState,
    grant: &Authority<'_>,
    input: Publish,
    storage: &Storage,
) -> AppResult<Value> {
    authorize(state, grant, "edit").await?;
    crate::integrations::operations::validate_operation(&input.operation_id)?;
    let fingerprint = digest(&serde_json::to_vec(&input).map_err(anyhow::Error::from)?);
    let mut tx = state.pool.begin().await?;
    sqlx::query("INSERT INTO knowledge_file_heads(project_id) VALUES($1) ON CONFLICT DO NOTHING")
        .bind(grant.project_id)
        .execute(&mut *tx)
        .await?;
    let head: Option<Uuid> = sqlx::query_scalar(
        "SELECT revision FROM knowledge_file_heads WHERE project_id=$1 FOR UPDATE",
    )
    .bind(grant.project_id)
    .fetch_one(&mut *tx)
    .await?;
    let prior = sqlx::query("SELECT revision,request_sha256,manifest_ref FROM knowledge_file_publications WHERE project_id=$1 AND actor_id=$2 AND operation_id=$3")
        .bind(grant.project_id).bind(grant.actor_id).bind(&input.operation_id).fetch_optional(&mut *tx).await?;
    if let Some(prior) = prior {
        if prior.get::<String, _>("request_sha256") != fingerprint {
            return Err(AppError::Conflict(
                "Studio already used this request with different content. Reload the page and try again.".into(),
            ));
        }
        let revision: Uuid = prior.get("revision");
        let manifest: Value = prior.get("manifest_ref");
        tx.commit().await?;
        // A replay returns what the first call returned, links included.
        let published = load_unchecked(state, grant.project_id, Some(revision), storage).await?;
        let parent = match published.parent_revision {
            Some(parent) => {
                load_unchecked(state, grant.project_id, Some(parent), storage)
                    .await?
                    .files
            }
            None => Vec::new(),
        };
        let files: Vec<File> = published
            .files
            .into_iter()
            .map(|(id, path, content, _)| File { id, path, content })
            .collect();
        return Ok(publication_receipt(
            state,
            grant.project_id,
            revision,
            manifest,
            &parent,
            &files,
        ));
    }
    if head != input.expected_revision {
        return Err(AppError::Conflict(
            "Published knowledge changed; read the current revision before editing.".into(),
        ));
    }
    let base = match head {
        Some(head) => {
            load_unchecked(state, grant.project_id, Some(head), storage)
                .await?
                .files
        }
        None => Vec::new(),
    };
    let proposed_set = proposed_files(
        &base,
        input.files,
        input.changed,
        input.removed,
        head.is_some(),
    )?
    .into_iter()
    .map(|file| strip_decision(&base, file))
    .collect::<AppResult<Vec<_>>>()?;
    let proposed_set = pending_edits(grant.project_id, &input.operation_id, &base, proposed_set)?;
    validate(&proposed_set)?;
    authorize_changes(state, grant, &base, &proposed_set).await?;
    lifecycle_guard(&base, &proposed_set)?;
    if !input.topic_optional {
        topics::guard(&base, &proposed_set)?;
    }
    lessons::duplicate_guard(&base, &proposed_set)?;
    decisions::duplicate_guard(&base, &proposed_set)?;
    // Retain the exact proposed bytes for the live-policy recheck after storage I/O.
    let proposed = proposed_set.clone();
    let titles: std::collections::HashMap<Uuid, String> = proposed_set
        .iter()
        .map(|f| {
            (
                f.id,
                okf::parse(&f.content).map(|c| c.title).unwrap_or_default(),
            )
        })
        .collect();
    let mut files = Vec::with_capacity(proposed_set.len());
    let mut dirty_ids = Vec::new();
    for file in proposed_set {
        // An unchanged file keeps its exact stored object version; only changed bytes upload.
        let unchanged = base
            .iter()
            .find(|b| b.0 == file.id && b.1 == file.path && b.2 == file.content)
            .map(|b| b.3.clone());
        let object = match unchanged {
            Some(object) => object,
            None => {
                dirty_ids.push(file.id);
                let key = format!("projects/{}/files/{}", grant.project_id, file.id);
                storage.put(&key, file.content.into_bytes()).await?
            }
        };
        files.push(ManifestFile {
            id: file.id,
            path: file.path,
            object,
        });
    }
    for old in &base {
        if !proposed.iter().any(|f| f.id == old.0) && !dirty_ids.contains(&old.0) {
            dirty_ids.push(old.0);
        }
    }
    let commit = Commit {
        project: grant.project_id,
        actor: grant.actor_id,
        operation: input.operation_id,
        fingerprint,
        head,
    };
    let (revision, reference) = write_manifest(storage, &commit, files.as_slice()).await?;
    // Upload success does not publish. Recheck live authority before changing the shared head.
    authorize(state, grant, "edit").await?;
    authorize_changes(state, grant, &base, &proposed).await?;
    commit_head(&mut tx, &commit, revision, &reference, &files, &titles).await?;
    record_revisions(
        state,
        &mut tx,
        grant,
        (head, revision),
        &base,
        &proposed,
        storage,
    )
    .await?;
    tx.commit().await?;
    let base_pairs: Vec<(Uuid, &str)> = base
        .iter()
        .map(|(id, _, content, _)| (*id, content.as_str()))
        .collect();
    let proposed_pairs: Vec<(Uuid, &str)> = proposed
        .iter()
        .map(|file| (file.id, file.content.as_str()))
        .collect();
    crate::chat::alignment::on_files_published(
        state,
        grant.org_id,
        grant.project_id,
        grant.actor_id,
        revision,
        &base_pairs,
        &proposed_pairs,
    )
    .await;
    for file_id in dirty_ids {
        crate::chat::unfurl::mark_dirty(&state.pool, "knowledge", file_id).await;
    }
    Ok(publication_receipt(
        state,
        grant.project_id,
        revision,
        serde_json::to_value(&reference).map_err(anyhow::Error::from)?,
        &base,
        &proposed,
    ))
}

/// A document as its readers discuss it: its comments, revisions and decisions
/// (`crate::thread_conversation`), and, while it is proposed, the named deciders it waits on.
async fn with_discussion(state: &AppState, org: Uuid, mut found: Value) -> AppResult<Value> {
    let Some(id) = found["document"]["id"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
    else {
        return Ok(found);
    };
    let mut conn = state.pool.acquire().await?;
    found["discussion"] = json!(
        crate::thread_conversation::subject_entries(
            &mut conn,
            org,
            crate::thread_conversation::Subject::Document(id),
        )
        .await?
    );
    if found["document"]["standing"] == "proposed" {
        let deciders: Vec<_> = decision_deciders(&found["document"]).collect();
        let thread = crate::thread_conversation::document_thread(&mut conn, id).await?;
        found["waitingOn"] = waiting_on(&mut conn, thread, &deciders, &found["discussion"]).await?;
    }
    Ok(found)
}

pub(crate) fn decision_deciders(document: &Value) -> impl Iterator<Item = Uuid> + '_ {
    document["deciders"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|id| id.as_str().and_then(|id| Uuid::parse_str(id).ok()))
}

/// Who a proposal waits on: its named deciders, and the people asked to review it (shared with
/// them, `crate::thread_conversation::operations::share_document`); with none of them, its
/// thread's owner and participants, the same people `team_work` asks (`Needs you`, Nudge).
/// Naming or asking routes the request; who may accept is unchanged.
pub(crate) async fn waiting_on(
    conn: &mut sqlx::PgConnection,
    thread: Option<Uuid>,
    deciders: &[Uuid],
    discussion: &Value,
) -> AppResult<Value> {
    let mut wanted: Vec<Uuid> = deciders.to_vec();
    wanted.extend(
        discussion
            .as_array()
            .into_iter()
            .flatten()
            .filter(|e| e["kind"] == "review_requested")
            .flat_map(|e| e["to"].as_array().cloned().unwrap_or_default())
            .filter_map(|m| {
                m["memberId"]
                    .as_str()
                    .and_then(|id| Uuid::parse_str(id).ok())
            }),
    );
    if wanted.is_empty()
        && let Some(thread) = thread
    {
        wanted = crate::team_work::attention::owner_and_participants(conn, thread).await?;
    }
    wanted.sort_unstable();
    wanted.dedup();
    let named: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT id,name FROM users WHERE id=ANY($1) ORDER BY name,id")
            .bind(&wanted)
            .fetch_all(&mut *conn)
            .await?;
    Ok(json!({
        "members": named.iter().map(|(id, name)| json!({"memberId": id, "name": name})).collect::<Vec<_>>(),
    }))
}

/// Each proposal this publication changed, on a thread, gets a revision entry there: v<n> →
/// v<n+1>, what changed against its previous version, and who revised it
/// (`crate::thread_conversation`). A publication carries the whole project, so only a file whose
/// own text changed is a revision (`revision_lines::replaced`).
async fn record_revisions(
    state: &AppState,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    grant: &Authority<'_>,
    (head, revision): (Option<Uuid>, Uuid),
    base: &[(Uuid, String, String, ObjectRef)],
    files: &[File],
    storage: &Storage,
) -> AppResult<()> {
    use crate::thread_conversation::{self as conversation, Subject};
    let status = |content: &str| okf::parse(content).ok().and_then(|c| c.status);
    let before: Vec<(Uuid, &str)> = base.iter().map(|b| (b.0, b.2.as_str())).collect();
    for file in files {
        // A new version of a proposal (a rejected one reopens), or a pending version of an
        // accepted document, which shows as a revision of that document.
        let revises = okf::parse(&file.content).ok().and_then(|c| {
            c.links
                .iter()
                .find(|l| l.rel == okf::REVISES)
                .and_then(|l| okf::target_id(&l.target))
        });
        let subject = revises.unwrap_or(file.id);
        let Some(previous) = revision_lines::replaced(&before, file.id, &file.content, subject)
        else {
            continue;
        };
        let Some(old) = base.iter().find(|b| b.0 == subject) else {
            continue;
        };
        let was = status(&old.2);
        let follows = match revises {
            Some(_) => was == Some(okf::Status::Accepted),
            None => matches!(was, Some(okf::Status::Proposed | okf::Status::Rejected)),
        };
        if !follows || status(&file.content) != Some(okf::Status::Proposed) {
            continue;
        }
        let shown = file.id;
        let note = okf::change_note(&file.content);
        let file = File {
            id: subject,
            path: old.1.clone(),
            content: file.content.clone(),
        };
        let Some(thread) = conversation::document_thread(tx, file.id).await? else {
            continue;
        };
        let earlier: i64 = sqlx::query_scalar("SELECT count(*) FROM thread_activity WHERE org_id=$1 AND kind='revision' AND subject_kind='document' AND subject_id=$2")
            .bind(grant.org_id)
            .bind(file.id.to_string())
            .fetch_one(&mut **tx)
            .await?;
        let concept = okf::parse(&file.content).map_err(invalid)?;
        let mut data = conversation::what_changed(previous.1, &file.content);
        data["deciders"] = json!(concept.deciders);
        if let Some(connection) = grant.connection() {
            data["connection"] = json!(connection);
        }
        data["from"] = json!(earlier + 1);
        data["to"] = json!(earlier + 2);
        data["title"] = json!(concept.title);
        data["revision"] = json!(revision);
        data["documentId"] = json!(shown);
        data["previousRevision"] = json!(head);
        data["previousDocumentId"] = json!(previous.0);
        if revises.is_some() {
            data["pending"] = json!(true);
        }
        // Whoever wrote the text this revision changes hears of it, unless they made it.
        let addressed: Vec<Uuid> = match head {
            Some(head) => own::writer(state, grant.project_id, file.id, head, storage)
                .await?
                .filter(|writer| *writer != grant.actor_id)
                .into_iter()
                .collect(),
            None => Vec::new(),
        };
        conversation::record(
            tx,
            conversation::Entry {
                org: grant.org_id,
                project: Some(grant.project_id),
                thread: Some(thread),
                actor: Some(grant.actor_id),
                kind: "revision",
                subject: Some(Subject::Document(file.id)),
                addressed,
                body: note.as_deref(),
                data,
                operation: conversation::revision_operation(revision, file.id),
            },
        )
        .await?;
    }
    Ok(())
}

/// A wording or title fix written into accepted guidance in place (`amend::in_place`) gets a
/// revision line on the document's thread, with its change note, like a proposal's revision:
/// it changed guidance people follow, and nothing else would tell the thread.
async fn record_amendment(
    state: &AppState,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    grant: &Authority<'_>,
    (head, revision): (Uuid, Uuid),
    id: Uuid,
    (before, after): (&str, &str),
    storage: &Storage,
) -> AppResult<()> {
    use crate::thread_conversation::{self as conversation, Subject};
    let Some(thread) = conversation::document_thread(tx, id).await? else {
        return Ok(());
    };
    let earlier: i64 = sqlx::query_scalar("SELECT count(*) FROM thread_activity WHERE org_id=$1 AND kind='revision' AND subject_kind='document' AND subject_id=$2")
        .bind(grant.org_id)
        .bind(id.to_string())
        .fetch_one(&mut **tx)
        .await?;
    let mut data = conversation::what_changed(before, after);
    data["from"] = json!(earlier + 1);
    data["to"] = json!(earlier + 2);
    data["title"] = json!(okf::parse(after).map(|c| c.title).unwrap_or_default());
    data["revision"] = json!(revision);
    data["documentId"] = json!(id);
    data["previousRevision"] = json!(head);
    data["previousDocumentId"] = json!(id);
    data["amended"] = json!(true);
    let note = okf::change_note(after);
    let addressed: Vec<Uuid> = own::writer(state, grant.project_id, id, head, storage)
        .await?
        .filter(|writer| *writer != grant.actor_id)
        .into_iter()
        .collect();
    conversation::record(
        tx,
        conversation::Entry {
            org: grant.org_id,
            project: Some(grant.project_id),
            thread: Some(thread),
            actor: Some(grant.actor_id),
            kind: "revision",
            subject: Some(Subject::Document(id)),
            addressed,
            body: note.as_deref(),
            data,
            operation: conversation::revision_operation(revision, id),
        },
    )
    .await?;
    Ok(())
}

/// The publication's revision and manifest, with where a person reviews it: the project's
/// Knowledge page and each added or changed document, so the agent that published can hand
/// over the exact link instead of looking for one.
fn publication_receipt(
    state: &AppState,
    project: Uuid,
    revision: Uuid,
    manifest: Value,
    base: &[(Uuid, String, String, ObjectRef)],
    files: &[File],
) -> Value {
    let origin = state.config.origin().trim_end_matches('/');
    json!({
        "revision":revision,
        "manifest":manifest,
        "studioUrl":crate::system_mcp::links::knowledge_page(origin, project),
        "changed":changed_links(origin, project, base, files),
    })
}

/// Where a person reviews each document this publication added or changed, so the agent
/// that published can hand over the exact link instead of looking for one.
fn changed_links(
    origin: &str,
    project: Uuid,
    base: &[(Uuid, String, String, ObjectRef)],
    files: &[File],
) -> Vec<Value> {
    files
        .iter()
        .filter(|file| !base.iter().any(|b| b.0 == file.id && b.2 == file.content))
        .map(|file| {
            let url = crate::system_mcp::links::document(origin, project, &file.id.to_string());
            json!({"id":file.id,"path":file.path,"studioUrl":url})
        })
        .collect()
}

/// Identity of one publication attempt against an exact base head.
struct Commit {
    project: Uuid,
    actor: Uuid,
    operation: String,
    fingerprint: String,
    head: Option<Uuid>,
}

async fn write_manifest(
    storage: &Storage,
    commit: &Commit,
    files: &[ManifestFile],
) -> AppResult<(Uuid, Value)> {
    let revision = Uuid::new_v4();
    let manifest = Manifest {
        schema_version: 1,
        project_id: commit.project,
        revision,
        parent_revision: commit.head,
        files: files
            .iter()
            .map(|f| ManifestFile {
                id: f.id,
                path: f.path.clone(),
                object: f.object.clone(),
            })
            .collect(),
    };
    let reference = storage
        .put(
            &format!("projects/{}/manifests/{revision}.json", commit.project),
            serde_json::to_vec(&manifest).map_err(anyhow::Error::from)?,
        )
        .await?;
    Ok((
        revision,
        serde_json::to_value(reference).map_err(anyhow::Error::from)?,
    ))
}

async fn commit_head(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    commit: &Commit,
    revision: Uuid,
    reference: &Value,
    files: &[ManifestFile],
    titles: &std::collections::HashMap<Uuid, String>,
) -> AppResult<()> {
    sqlx::query("INSERT INTO knowledge_file_publications(project_id,revision,parent_revision,actor_id,operation_id,request_sha256,manifest_ref) VALUES($1,$2,$3,$4,$5,$6,$7)")
        .bind(commit.project).bind(revision).bind(commit.head).bind(commit.actor).bind(&commit.operation)
        .bind(&commit.fingerprint).bind(reference).execute(&mut **tx).await?;
    sqlx::query("UPDATE knowledge_file_heads SET revision=$2 WHERE project_id=$1")
        .bind(commit.project)
        .bind(revision)
        .execute(&mut **tx)
        .await?;
    changes::index(tx, commit.project, revision, files).await?;
    artifacts::refresh(tx, commit.project, revision, files, titles).await
}

/// System-authored change applied to the current head under its lock: upserted
/// files replace by stable ID and every other file keeps its exact object version.
/// Callers have already enforced the human or service authority for the change.
#[cfg(test)]
pub(crate) async fn apply_system(
    state: &AppState,
    project: Uuid,
    actor: Uuid,
    operation: &str,
    upserts: Vec<(Uuid, String, String)>,
    storage: &Storage,
) -> AppResult<Uuid> {
    let mut tx = state.pool.begin().await?;
    let revision =
        apply_system_tx(&mut tx, project, actor, operation, None, upserts, storage).await?;
    tx.commit().await?;
    Ok(revision.0)
}

/// As `apply_system`, inside the caller's transaction so receipts commit with the
/// publication. `expected` refuses the change when the head moved since review.
/// Returns the revision and whether it replays an earlier identical operation.
///
/// The transaction stays open while files are read from and written to storage. A caller that
/// can say what it publishes before its transaction uses [`stage_system`] and
/// [`commit_staged_tx`] instead.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn apply_system_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    project: Uuid,
    actor: Uuid,
    operation: &str,
    expected: Option<Uuid>,
    upserts: Vec<(Uuid, String, String)>,
    storage: &Storage,
) -> AppResult<(Uuid, bool)> {
    crate::integrations::operations::validate_operation(operation)?;
    let fingerprint = upserts_fingerprint(&upserts)?;
    let (head, prior) = lock_head(tx, project, actor, operation, &fingerprint).await?;
    if let Some(prior) = prior {
        return Ok((prior, true));
    }
    if expected.is_some() && head != expected {
        return Err(AppError::Conflict(
            "Published knowledge changed; review the current revision first.".into(),
        ));
    }
    // The caller holds a connection: the manifest is found on it, never on a second one.
    let current = match head {
        Some(head) => {
            let reference = manifest_reference(&mut **tx, project, head)
                .await?
                .ok_or(AppError::NotFound)?;
            let manifest = read_manifest(storage, project, head, reference).await?;
            manifest_files(project, head, manifest, storage)
                .await?
                .files
        }
        None => Vec::new(),
    };
    let staged = stage_on(project, actor, operation, head, current, upserts, storage).await?;
    staged.commit(tx).await?;
    Ok((staged.revision, false))
}

fn upserts_fingerprint(upserts: &[(Uuid, String, String)]) -> AppResult<String> {
    Ok(digest(
        &serde_json::to_vec(upserts).map_err(anyhow::Error::from)?,
    ))
}

/// Locks the project's head until the transaction ends. Returns it, and the revision an earlier
/// identical operation published.
async fn lock_head(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    project: Uuid,
    actor: Uuid,
    operation: &str,
    fingerprint: &str,
) -> AppResult<(Option<Uuid>, Option<Uuid>)> {
    sqlx::query("INSERT INTO knowledge_file_heads(project_id) VALUES($1) ON CONFLICT DO NOTHING")
        .bind(project)
        .execute(&mut **tx)
        .await?;
    let head: Option<Uuid> = sqlx::query_scalar(
        "SELECT revision FROM knowledge_file_heads WHERE project_id=$1 FOR UPDATE",
    )
    .bind(project)
    .fetch_one(&mut **tx)
    .await?;
    let prior = sqlx::query("SELECT revision,request_sha256 FROM knowledge_file_publications WHERE project_id=$1 AND actor_id=$2 AND operation_id=$3")
        .bind(project).bind(actor).bind(operation).fetch_optional(&mut **tx).await?;
    if let Some(prior) = &prior
        && prior.get::<String, _>("request_sha256") != fingerprint
    {
        return Err(AppError::Conflict("Studio already used this request with different content. Reload the page and try again.".into()));
    }
    Ok((head, prior.map(|prior| prior.get("revision"))))
}

/// A system publication whose files and manifest are in storage, built on one exact head and
/// not yet the project's head. Dropped without a commit, it publishes nothing.
pub(crate) struct Staged {
    commit: Commit,
    revision: Uuid,
    reference: Value,
    files: Vec<ManifestFile>,
    titles: std::collections::HashMap<Uuid, String>,
}

impl Staged {
    /// Whether this is the publication of `upserts` on `head`.
    pub(crate) fn is_for(
        &self,
        head: Option<Uuid>,
        upserts: &[(Uuid, String, String)],
    ) -> AppResult<bool> {
        Ok(self.commit.head == head && self.commit.fingerprint == upserts_fingerprint(upserts)?)
    }

    async fn commit(&self, tx: &mut sqlx::Transaction<'_, sqlx::Postgres>) -> AppResult<()> {
        commit_head(
            tx,
            &self.commit,
            self.revision,
            &self.reference,
            &self.files,
            &self.titles,
        )
        .await
    }
}

/// Reads the project's files at `head` and writes `upserts` and the manifest that joins them to
/// storage. Storage can be slow: call it before a transaction, then [`commit_staged_tx`] inside
/// a short one.
pub(crate) async fn stage_system(
    state: &AppState,
    project: Uuid,
    actor: Uuid,
    operation: &str,
    head: Option<Uuid>,
    upserts: Vec<(Uuid, String, String)>,
    storage: &Storage,
) -> AppResult<Staged> {
    let current = match head {
        Some(head) => {
            load_unchecked(state, project, Some(head), storage)
                .await?
                .files
        }
        None => Vec::new(),
    };
    stage_on(project, actor, operation, head, current, upserts, storage).await
}

/// [`stage_system`] for a caller that already read the project's files at `head`.
async fn stage_on(
    project: Uuid,
    actor: Uuid,
    operation: &str,
    head: Option<Uuid>,
    current: Vec<(Uuid, String, String, ObjectRef)>,
    upserts: Vec<(Uuid, String, String)>,
    storage: &Storage,
) -> AppResult<Staged> {
    crate::integrations::operations::validate_operation(operation)?;
    let fingerprint = upserts_fingerprint(&upserts)?;
    let upserts: Vec<(Uuid, String, String)> = upserts
        .into_iter()
        .map(|(id, path, content)| (id, path, normalize::storable(content)))
        .collect();
    let mut all: Vec<File> = current
        .iter()
        .filter(|f| !upserts.iter().any(|u| u.0 == f.0))
        .map(|f| File {
            id: f.0,
            path: f.1.clone(),
            content: f.2.clone(),
        })
        .collect();
    all.extend(upserts.iter().map(|u| File {
        id: u.0,
        path: u.1.clone(),
        content: u.2.clone(),
    }));
    validate(&all)?;
    let titles = all
        .iter()
        .map(|f| {
            (
                f.id,
                okf::parse(&f.content).map(|c| c.title).unwrap_or_default(),
            )
        })
        .collect();
    let mut files = Vec::with_capacity(all.len());
    for (id, path, _, object) in current
        .into_iter()
        .filter(|f| !upserts.iter().any(|u| u.0 == f.0))
    {
        files.push(ManifestFile { id, path, object });
    }
    for (id, path, content) in upserts {
        let object = storage
            .put(
                &format!("projects/{project}/files/{id}"),
                content.into_bytes(),
            )
            .await?;
        files.push(ManifestFile { id, path, object });
    }
    let commit = Commit {
        project,
        actor,
        operation: operation.to_owned(),
        fingerprint,
        head,
    };
    let (revision, reference) = write_manifest(storage, &commit, &files).await?;
    Ok(Staged {
        commit,
        revision,
        reference,
        files,
        titles,
    })
}

/// Makes `staged` the project's head inside the caller's transaction, without touching storage.
/// Returns the revision and whether it replays an earlier identical operation, or `None` when
/// the head moved since it was staged: nothing is published, and the caller stages it again.
pub(crate) async fn commit_staged_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    staged: &Staged,
) -> AppResult<Option<(Uuid, bool)>> {
    let commit = &staged.commit;
    let (head, prior) = lock_head(
        tx,
        commit.project,
        commit.actor,
        &commit.operation,
        &commit.fingerprint,
    )
    .await?;
    if let Some(prior) = prior {
        return Ok(Some((prior, true)));
    }
    if head != commit.head {
        return Ok(None);
    }
    staged.commit(tx).await?;
    Ok(Some((staged.revision, false)))
}

/// How often a publication is loaded and staged again when the head keeps moving under it.
pub(crate) const STAGE_ATTEMPTS: usize = 4;

/// What a publication answers when the head moved under each of its [`STAGE_ATTEMPTS`].
pub(crate) fn head_kept_moving() -> AppError {
    AppError::Conflict("Published knowledge changed; review the current revision first.".into())
}

/// One exact published revision, typed for internal readers.
pub(crate) struct Snapshot {
    pub revision: Uuid,
    pub parent_revision: Option<Uuid>,
    pub files: Vec<(Uuid, String, String, ObjectRef)>,
}

async fn read(
    state: &AppState,
    grant: &Authority<'_>,
    revision: Option<Uuid>,
    storage: &Storage,
) -> AppResult<Value> {
    let snapshot = load(state, grant, revision, storage).await?;
    let files: Vec<Value> = snapshot
        .files
        .into_iter()
        .map(|(id, path, content, object)| json!({"id":id,"path":path,"content":content,"object":object}))
        .collect();
    Ok(
        json!({"revision":snapshot.revision,"parentRevision":snapshot.parent_revision,"files":files}),
    )
}

/// Current head revision for a project, if any knowledge has been published.
pub(crate) async fn head(state: &AppState, project: Uuid) -> AppResult<Option<Uuid>> {
    Ok(sqlx::query_scalar::<_, Option<Uuid>>(
        "SELECT revision FROM knowledge_file_heads WHERE project_id=$1",
    )
    .bind(project)
    .fetch_optional(&state.pool)
    .await?
    .flatten())
}

async fn load(
    state: &AppState,
    grant: &Authority<'_>,
    revision: Option<Uuid>,
    storage: &Storage,
) -> AppResult<Snapshot> {
    authorize(state, grant, "read").await?;
    let mut snapshot = load_unchecked(state, grant.project_id, revision, storage).await?;
    filter_snapshot(state, grant, &mut snapshot).await?;
    authorize(state, grant, "read").await?;
    Ok(snapshot)
}

/// Reads an exact revision for a caller that already enforced resource authority.
pub(crate) async fn load_unchecked(
    state: &AppState,
    project: Uuid,
    revision: Option<Uuid>,
    storage: &Storage,
) -> AppResult<Snapshot> {
    let (revision, manifest) = manifest_at(state, project, revision, storage).await?;
    manifest_files(project, revision, manifest, storage).await
}

/// The files a published manifest names, from the cached graph or from storage.
async fn manifest_files(
    project: Uuid,
    revision: Uuid,
    manifest: Manifest,
    storage: &Storage,
) -> AppResult<Snapshot> {
    if let Some(graph) = graph::cached_graph(project, revision, storage.identity())
        && graph.nodes.len() == manifest.files.len()
        && manifest.files.iter().all(|file| {
            graph
                .nodes
                .get(&file.id)
                .is_some_and(|node| node.path == file.path)
        })
    {
        let files = manifest
            .files
            .into_iter()
            .map(|file| {
                let content = graph.nodes[&file.id].content.clone();
                (file.id, file.path, content, file.object)
            })
            .collect();
        return Ok(Snapshot {
            revision,
            parent_revision: manifest.parent_revision,
            files,
        });
    }
    let files = futures::stream::iter(manifest.files)
        .map(|file| async move {
            let bytes = storage.read(&file.object).await?;
            let content = String::from_utf8(bytes).map_err(anyhow::Error::from)?;
            Ok::<_, AppError>((file.id, file.path, content, file.object))
        })
        .buffered(8)
        .try_collect()
        .await?;
    Ok(Snapshot {
        revision,
        parent_revision: manifest.parent_revision,
        files,
    })
}

/// File `file` (its path, content and object) as published at `revision`, reading the
/// revision's manifest and that one file: a caller that shows one document does not read the
/// project's other files. The caller already enforced resource authority.
pub(crate) async fn file_unchecked(
    state: &AppState,
    project: Uuid,
    revision: Uuid,
    file: Uuid,
    storage: &Storage,
) -> AppResult<Option<(String, String, ObjectRef)>> {
    let (_, manifest) = manifest_at(state, project, Some(revision), storage).await?;
    let Some(found) = manifest.files.into_iter().find(|f| f.id == file) else {
        return Ok(None);
    };
    let content =
        String::from_utf8(storage.read(&found.object).await?).map_err(anyhow::Error::from)?;
    Ok(Some((found.path, content, found.object)))
}

/// The manifest published at `revision` (the head by default), checked against its identity.
async fn manifest_at(
    state: &AppState,
    project: Uuid,
    revision: Option<Uuid>,
    storage: &Storage,
) -> AppResult<(Uuid, Manifest)> {
    let revision = match revision {
        Some(revision) => revision,
        None => sqlx::query_scalar::<_, Option<Uuid>>(
            "SELECT revision FROM knowledge_file_heads WHERE project_id=$1",
        )
        .bind(project)
        .fetch_optional(&state.pool)
        .await?
        .flatten()
        .ok_or(AppError::NotFound)?,
    };
    let reference = manifest_reference(&state.pool, project, revision)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok((
        revision,
        read_manifest(storage, project, revision, reference).await?,
    ))
}

async fn manifest_reference(
    db: impl sqlx::PgExecutor<'_>,
    project: Uuid,
    revision: Uuid,
) -> AppResult<Option<Value>> {
    Ok(sqlx::query_scalar(
        "SELECT manifest_ref FROM knowledge_file_publications WHERE project_id=$1 AND revision=$2",
    )
    .bind(project)
    .bind(revision)
    .fetch_optional(db)
    .await?)
}

async fn read_manifest(
    storage: &Storage,
    project: Uuid,
    revision: Uuid,
    reference: Value,
) -> AppResult<Manifest> {
    let reference: ObjectRef = serde_json::from_value(reference).map_err(anyhow::Error::from)?;
    let manifest: Manifest =
        serde_json::from_slice(&storage.read(&reference).await?).map_err(anyhow::Error::from)?;
    if manifest.project_id != project
        || manifest.revision != revision
        || manifest.schema_version != 1
    {
        return Err(AppError::Unavailable(
            "Published manifest identity mismatch.".into(),
        ));
    }
    Ok(manifest)
}

pub(crate) async fn published_readable_candidates(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    member: Uuid,
    ids: Vec<Uuid>,
) -> AppResult<Option<(Uuid, Vec<Uuid>)>> {
    let visible = readable_by_all(state, org, project, &[member], ids).await?;
    if visible.is_empty() {
        return Ok(Some((Uuid::nil(), Vec::new())));
    }
    let Some(revision) = head(state, project).await? else {
        return Ok(Some((Uuid::nil(), Vec::new())));
    };
    let reference = manifest_reference(&state.pool, project, revision).await?;
    let load = async {
        let reference = reference.ok_or(AppError::NotFound)?;
        read_manifest(&Storage::configured()?, project, revision, reference).await
    };
    match load.await {
        Ok(manifest) => {
            let present = manifest
                .files
                .into_iter()
                .map(|file| file.id)
                .filter(|id| visible.contains(id))
                .collect();
            Ok(Some((revision, present)))
        }
        Err(error) => {
            tracing::warn!(%project, %revision, %error, "review manifest could not be read");
            Ok(None)
        }
    }
}

/// Public filesystem API uses the same opaque grant and live authority as System MCP.
pub fn router() -> axum::Router<AppState> {
    studio::router().route(
        "/api/v1/knowledge/{operation}",
        axum::routing::post(http_operation),
    )
}
async fn http_operation(
    axum::extract::State(state): axum::extract::State<AppState>,
    axum::extract::Path(operation): axum::extract::Path<String>,
    headers: axum::http::HeaderMap,
    axum::Json(args): axum::Json<Value>,
) -> AppResult<axum::Json<Value>> {
    let token = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or(AppError::Unauthorized)?;
    let (grant, guard) = agent_access::authenticate_token(&state, token).await?;
    let state = AppState {
        authz: std::sync::Arc::new(state.authz.within_project(
            grant.org_id,
            grant.project_id,
            grant.id,
        )),
        ..state
    };
    let result = execute(&state, &grant, &format!("knowledge.{operation}"), &args).await;
    agent_access::audit_operation(
        &state,
        &grant,
        &format!("knowledge.{operation}"),
        &args,
        result.is_ok(),
    )
    .await?;
    guard.commit().await?;
    Ok(axum::Json(result?))
}
