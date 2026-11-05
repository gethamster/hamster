//! Writing terms: rendering a term's OKF file, applying verified changes through
//! System acceptance with a feed entry, and the person's Undo, Not a term and Correct,
//! each of which leaves a suppression so the same wording is not learned again.
//!
//! A term keeps its stable ID across changes: each change is a new published revision
//! with a System vocabulary receipt, and the feed records the revision it replaced so
//! Undo can restore it exactly.
use crate::{
    AppState,
    error::{AppError, AppResult},
    evidence_support as support,
    knowledge_files::{
        self,
        acceptance::{Channel, SYSTEM_VOCABULARY, system_accept_tx},
        okf::{self, Avoid, Origin, Status, TermSpec},
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use serde_yaml::{Mapping, Value as Yaml};
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

/// A term's names and meaning as a proposal or correction states them.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Draft {
    pub preferred: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub avoid: Vec<AvoidName>,
    pub definition: String,
    #[serde(default)]
    pub identity: Option<String>,
    #[serde(default)]
    pub states: Vec<String>,
    #[serde(default)]
    pub represents: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AvoidName {
    pub name: String,
    #[serde(default)]
    pub reason: String,
}

impl Draft {
    pub fn spec(&self, origin: Origin) -> TermSpec {
        TermSpec {
            origin,
            preferred: self.preferred.trim().to_owned(),
            aliases: dedupe(&self.aliases),
            avoid: self
                .avoid
                .iter()
                .map(|a| Avoid {
                    name: a.name.trim().to_owned(),
                    reason: a.reason.trim().to_owned(),
                })
                .collect(),
            definition: self.definition.trim().to_owned(),
            identity: self
                .identity
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            states: dedupe(&self.states),
            represents: dedupe(&self.represents),
        }
    }
    pub fn of(spec: &TermSpec) -> Self {
        Self {
            preferred: spec.preferred.clone(),
            aliases: spec.aliases.clone(),
            avoid: spec
                .avoid
                .iter()
                .map(|a| AvoidName {
                    name: a.name.clone(),
                    reason: a.reason.clone(),
                })
                .collect(),
            definition: spec.definition.clone(),
            identity: spec.identity.clone(),
            states: spec.states.clone(),
            represents: spec.represents.clone(),
        }
    }
    /// Every name the draft introduces: preferred, aliases and avoided names.
    pub fn names(&self) -> Vec<String> {
        std::iter::once(self.preferred.clone())
            .chain(self.aliases.iter().cloned())
            .chain(self.avoid.iter().map(|a| a.name.clone()))
            .collect()
    }
}

fn dedupe(items: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in items.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if !out.iter().any(|o| o.eq_ignore_ascii_case(item)) {
            out.push(item.to_owned());
        }
    }
    out
}

fn y(text: impl Into<String>) -> Yaml {
    Yaml::String(text.into())
}

fn list(items: &[String]) -> Yaml {
    Yaml::Sequence(items.iter().cloned().map(Yaml::String).collect())
}

/// The OKF file for a term. A revision starts from the previous file so links,
/// applicability and unknown fields a person wrote are kept.
pub struct Render<'a> {
    pub id: Uuid,
    pub previous: Option<&'a str>,
    pub spec: &'a TermSpec,
    pub status: Status,
    pub sources: &'a [String],
    pub note: &'a str,
    pub capture_id: Option<&'a str>,
}

pub fn render(input: Render<'_>) -> AppResult<String> {
    let invalid = |m: &str| AppError::Invalid(m.into());
    let (mut meta, _) = match input.previous {
        Some(previous) => okf::split(previous).map_err(invalid)?,
        None => (Mapping::new(), String::new()),
    };
    meta.insert(y("id"), y(input.id.to_string()));
    meta.insert(y("type"), y(okf::TERM_KIND));
    meta.insert(y("title"), y(input.spec.preferred.clone()));
    let key = y(okf::EXTENSION);
    let mut ext = meta
        .get(&key)
        .and_then(Yaml::as_mapping)
        .cloned()
        .unwrap_or_default();
    let now = chrono::Utc::now().to_rfc3339();
    ext.insert(y("status"), y(input.status.as_str()));
    let mut sources: Vec<String> = input.sources.to_vec();
    if let Some(Yaml::Sequence(previous)) = ext.get(y("source")) {
        for s in previous.iter().filter_map(Yaml::as_str) {
            if !sources.iter().any(|x| x == s) {
                sources.push(s.to_owned());
            }
        }
    }
    sources.truncate(40);
    ext.insert(y("source"), list(&sources));
    if let Some(capture) = input.capture_id {
        ext.insert(y("capture_id"), y(capture));
    }
    if input.status == Status::Retired {
        ext.insert(y("retired_by"), y("system:vocabulary"));
        ext.insert(y("retired_at"), y(now.clone()));
    } else {
        ext.insert(y("decided_by"), y("system:vocabulary"));
        ext.insert(y("decided_at"), y(now.clone()));
        ext.insert(y("decided_via"), y(Channel::System.as_str()));
    }
    ext.insert(y("decision_note"), y(input.note));
    let spec = input.spec;
    let mut term = Mapping::new();
    term.insert(y("origin"), y(spec.origin.as_str()));
    term.insert(y("preferred"), y(spec.preferred.clone()));
    term.insert(y("aliases"), list(&spec.aliases));
    term.insert(
        y("avoid"),
        Yaml::Sequence(
            spec.avoid
                .iter()
                .map(|a| {
                    let mut entry = Mapping::new();
                    entry.insert(y("name"), y(a.name.clone()));
                    entry.insert(y("reason"), y(a.reason.clone()));
                    Yaml::Mapping(entry)
                })
                .collect(),
        ),
    );
    term.insert(y("definition"), y(spec.definition.clone()));
    if let Some(identity) = &spec.identity {
        term.insert(y("identity"), y(identity.clone()));
    }
    term.insert(y("states"), list(&spec.states));
    term.insert(y("represents"), list(&spec.represents));
    ext.insert(y("term"), Yaml::Mapping(term));
    meta.insert(key, Yaml::Mapping(ext));
    let body = format!("# {}\n\n{}\n", spec.preferred, spec.definition);
    okf::compose(&meta, &body).map_err(invalid)
}

/// A file path for a new term: `vocabulary/<slug>.md`, unique among `taken`.
pub fn path_for(preferred: &str, taken: &[String]) -> String {
    let slug: String = support::normalize(preferred)
        .split(' ')
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let slug = if slug.is_empty() {
        "term".to_owned()
    } else {
        slug.chars().take(60).collect()
    };
    let mut path = format!("vocabulary/{slug}.md");
    let mut n = 2;
    while taken.iter().any(|t| t == &path) {
        path = format!("vocabulary/{slug}-{n}.md");
        n += 1;
    }
    path
}

/// One applied change, as the feed records it.
pub struct Applied {
    pub term: Uuid,
    pub operation: &'static str,
    pub origin: Origin,
    pub summary: Value,
    pub evidence_refs: Vec<String>,
}

/// Records applied changes in the feed, in the applying transaction.
#[allow(clippy::too_many_arguments)]
pub async fn record(
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    project: Uuid,
    run: Option<Uuid>,
    actor: Uuid,
    before: Option<Uuid>,
    revision: Uuid,
    changes: &[Applied],
) -> AppResult<Vec<Uuid>> {
    let mut ids = Vec::new();
    for change in changes {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO vocabulary_changes(id,org_id,project_id,run_id,term_id,operation,origin,summary,evidence_refs,before_revision,revision,actor_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)")
            .bind(id).bind(org).bind(project).bind(run).bind(change.term).bind(change.operation)
            .bind(change.origin.as_str()).bind(&change.summary).bind(&change.evidence_refs)
            .bind(before).bind(revision).bind(actor).execute(&mut **tx).await?;
        ids.push(id);
    }
    Ok(ids)
}

/// Applies rendered term files as System-accepted, against the exact head they were
/// verified at, and records the feed.
#[allow(clippy::too_many_arguments)]
pub async fn apply(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    project: Uuid,
    run: Option<Uuid>,
    actor: Uuid,
    head: Option<Uuid>,
    operation: &str,
    note: &str,
    files: Vec<(Uuid, String, String)>,
    changes: &[Applied],
) -> AppResult<Uuid> {
    let revision = system_accept_tx(state, tx, project, operation, head, files, note).await?;
    record(tx, org, project, run, actor, head, revision, changes).await?;
    Ok(revision)
}

/// A suppression: this wording, these evidence references, never learned again here.
pub async fn suppress(
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    project: Uuid,
    term: Option<Uuid>,
    reason: &str,
    wording: &str,
    evidence_refs: &[String],
    actor: Uuid,
) -> AppResult<()> {
    sqlx::query("INSERT INTO vocabulary_suppressions(id,org_id,project_id,term_id,reason,digest,word_hashes,evidence_refs,actor_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
        .bind(Uuid::new_v4()).bind(org).bind(project).bind(term).bind(reason)
        .bind(support::digest(wording)).bind(support::word_hashes(project, wording))
        .bind(evidence_refs).bind(actor).execute(&mut **tx).await?;
    Ok(())
}

/// The wording a suppression is keyed on for one name.
pub fn wording(name: &str) -> String {
    support::normalize(name)
}

/// One stored suppression.
#[derive(Clone, Debug)]
pub struct Suppression {
    pub digest: String,
    pub word_hashes: Vec<String>,
    pub evidence_refs: Vec<String>,
}

pub async fn suppressions(
    tx: &mut Transaction<'_, Postgres>,
    project: Uuid,
) -> AppResult<Vec<Suppression>> {
    Ok(sqlx::query("SELECT digest,word_hashes,evidence_refs FROM vocabulary_suppressions WHERE project_id=$1 ORDER BY created_at")
        .bind(project)
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .map(|r| Suppression {
            digest: r.get("digest"),
            word_hashes: r.get("word_hashes"),
            evidence_refs: r.get("evidence_refs"),
        })
        .collect())
}

/// The term's file at a revision, if it existed there.
async fn file_at(
    state: &AppState,
    project: Uuid,
    revision: Uuid,
    term: Uuid,
) -> AppResult<Option<(String, String)>> {
    let snapshot = knowledge_files::load_unchecked(
        state,
        project,
        Some(revision),
        &knowledge_files::Storage::configured()?,
    )
    .await?;
    Ok(snapshot
        .files
        .into_iter()
        .find(|f| f.0 == term)
        .map(|f| (f.1, f.2)))
}

/// Undo one feed entry: restore the term as it was before, or retire a term the change
/// created, and suppress the change's wording and evidence. A merge changed two terms in
/// one revision, so undoing either side restores both.
pub async fn undo(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    actor: Uuid,
    change: Uuid,
) -> AppResult<Value> {
    let mut tx = state.pool.begin().await?;
    let row = sqlx::query("SELECT operation,revision,undone_at FROM vocabulary_changes WHERE id=$1 AND project_id=$2 FOR UPDATE")
        .bind(change).bind(project).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    if row
        .get::<Option<chrono::DateTime<chrono::Utc>>, _>("undone_at")
        .is_some()
    {
        return Err(AppError::Conflict("This change was already undone.".into()));
    }
    let operation: String = row.get("operation");
    let revision: Option<Uuid> = row.get("revision");
    let rows = sqlx::query("SELECT id,term_id,summary,evidence_refs,before_revision FROM vocabulary_changes WHERE project_id=$1 AND undone_at IS NULL AND (id=$2 OR ($3 AND operation='merge' AND revision=$4)) ORDER BY id FOR UPDATE")
        .bind(project).bind(change).bind(operation == "merge").bind(revision)
        .fetch_all(&mut *tx).await?;
    let head = knowledge_files::head(state, project)
        .await?
        .ok_or(AppError::NotFound)?;
    let note = "Undone by a person from the Vocabulary changed feed.";
    let mut files = Vec::new();
    let mut applied = Vec::new();
    for row in &rows {
        let id: Uuid = row.get("id");
        let term: Uuid = row.get("term_id");
        let summary: Value = row.get("summary");
        let evidence: Vec<String> = row.get("evidence_refs");
        let (path, content) =
            restoration(state, project, head, term, row.get("before_revision"), note).await?;
        suppress(
            &mut tx,
            org,
            project,
            Some(term),
            "undo",
            &wording(&undone_wording(&summary)),
            &evidence,
            actor,
        )
        .await?;
        files.push((term, path, content));
        applied.push(Applied {
            term,
            operation: "undo",
            origin: Origin::Human,
            summary: json!({"undid":id,"operation":operation,"names":summary["names"]}),
            evidence_refs: Vec::new(),
        });
    }
    let revision = apply(
        state,
        &mut tx,
        org,
        project,
        None,
        actor,
        Some(head),
        &format!("vocabulary-undo:{change}"),
        note,
        files,
        &applied,
    )
    .await?;
    let ids: Vec<Uuid> = rows.iter().map(|r| r.get("id")).collect();
    sqlx::query("UPDATE vocabulary_changes SET undone_at=now(),undone_by=$2 WHERE id=ANY($1)")
        .bind(&ids)
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(json!({"undone":ids,"term":applied.first().map(|a| a.term),"revision":revision}))
}

/// The names a change introduced, or its preferred name when it introduced none.
fn undone_wording(summary: &Value) -> String {
    let names = summary["names"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(" ");
    if names.is_empty() {
        summary["preferred"].as_str().unwrap_or("").to_owned()
    } else {
        names
    }
}

/// A term's file as it was before a change, re-recorded under System acceptance, or the
/// current file retired when the change created the term.
async fn restoration(
    state: &AppState,
    project: Uuid,
    head: Uuid,
    term: Uuid,
    before: Option<Uuid>,
    note: &str,
) -> AppResult<(String, String)> {
    let current = file_at(state, project, head, term)
        .await?
        .ok_or(AppError::NotFound)?;
    let earlier = match before {
        Some(before) => file_at(state, project, before, term).await?,
        None => None,
    };
    let Some((_, previous)) = earlier else {
        // The change created the term: retire it, keeping its bytes as history.
        let concept = okf::parse(&current.1).map_err(|m| AppError::Invalid(m.into()))?;
        let spec = concept
            .term
            .ok_or_else(|| AppError::Invalid("Not a term.".into()))?;
        let content = render(Render {
            id: term,
            previous: Some(&current.1),
            spec: &spec,
            status: Status::Retired,
            sources: &[],
            note,
            capture_id: None,
        })?;
        return Ok((current.0, content));
    };
    let concept = okf::parse(&previous).map_err(|m| AppError::Invalid(m.into()))?;
    let content = match (concept.status, concept.term) {
        (Some(Status::Accepted | Status::Retired), _) => previous,
        (_, Some(spec)) => render(Render {
            id: term,
            previous: Some(&previous),
            spec: &spec,
            status: Status::Accepted,
            sources: &[],
            note,
            capture_id: None,
        })?,
        _ => {
            return Err(AppError::Invalid(
                "The earlier version is not a term.".into(),
            ));
        }
    };
    Ok((current.0, content))
}

/// "Not a term": retire it and never learn its names again from the same evidence.
pub async fn not_a_term(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    actor: Uuid,
    term: Uuid,
) -> AppResult<Value> {
    let mut tx = state.pool.begin().await?;
    let head = knowledge_files::head(state, project)
        .await?
        .ok_or(AppError::NotFound)?;
    let (path, content) = file_at(state, project, head, term)
        .await?
        .ok_or(AppError::NotFound)?;
    let concept = okf::parse(&content).map_err(|m| AppError::Invalid(m.into()))?;
    let spec = concept
        .term
        .ok_or_else(|| AppError::Invalid("Not a term.".into()))?;
    let note = "A person marked this as not a term.";
    let retired = render(Render {
        id: term,
        previous: Some(&content),
        spec: &spec,
        status: Status::Retired,
        sources: &[],
        note,
        capture_id: None,
    })?;
    let names: Vec<String> = spec.names().map(str::to_owned).collect();
    suppress(
        &mut tx,
        org,
        project,
        Some(term),
        "not_a_term",
        &wording(&names.join(" ")),
        &concept.sources,
        actor,
    )
    .await?;
    let applied = Applied {
        term,
        operation: "not_a_term",
        origin: Origin::Human,
        summary: json!({"preferred":spec.preferred,"names":names}),
        evidence_refs: Vec::new(),
    };
    let revision = apply(
        state,
        &mut tx,
        org,
        project,
        None,
        actor,
        Some(head),
        &format!("vocabulary-not-a-term:{term}:{head}"),
        note,
        vec![(term, path, retired)],
        std::slice::from_ref(&applied),
    )
    .await?;
    tx.commit().await?;
    Ok(json!({"term":term,"retired":true,"revision":revision}))
}

/// A person's correction, applied as human-made: it replaces the term's wording (or
/// creates the term), and the wording it replaces is suppressed.
#[allow(clippy::too_many_arguments)]
pub async fn correct(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    actor: Uuid,
    term: Option<Uuid>,
    draft: &Draft,
    source: &str,
    operation: &str,
) -> AppResult<Value> {
    let spec = draft.spec(Origin::Human);
    if term.is_none() {
        check_bounds(&spec)?;
    }
    let mut tx = state.pool.begin().await?;
    let head = knowledge_files::head(state, project).await?;
    let graph = knowledge_files::system_graph(state, project).await?;
    let (id, path, previous) = match term {
        Some(id) => {
            let node = graph.nodes.get(&id).ok_or(AppError::NotFound)?;
            if node
                .concept
                .as_ref()
                .and_then(|c| c.term.as_ref())
                .is_none()
            {
                return Err(AppError::Invalid("Not a term.".into()));
            }
            (id, node.path.clone(), Some(node.content.clone()))
        }
        None => {
            let taken: Vec<String> = graph.nodes.values().map(|n| n.path.clone()).collect();
            (Uuid::new_v4(), path_for(&spec.preferred, &taken), None)
        }
    };
    let replaced = previous
        .as_deref()
        .and_then(|p| okf::parse(p).ok())
        .and_then(|c| c.term);
    // A correction changes what the person said and keeps the rest of the term:
    // its other names, anchors, states and identity.
    let spec = match &replaced {
        Some(old) => merged(old, spec),
        None => spec,
    };
    check_bounds(&spec)?;
    if let Some(old) = &replaced {
        // Names the person dropped stay unlearnable from the same evidence.
        let dropped: Vec<String> = old
            .names()
            .filter(|n| !spec.names().any(|m| m.eq_ignore_ascii_case(n)))
            .map(str::to_owned)
            .collect();
        if !dropped.is_empty() {
            suppress(
                &mut tx,
                org,
                project,
                Some(id),
                "correct",
                &wording(&dropped.join(" ")),
                &[],
                actor,
            )
            .await?;
        }
    }
    let note = "Corrected by a person.";
    let content = render(Render {
        id,
        previous: previous.as_deref(),
        spec: &spec,
        status: Status::Accepted,
        sources: &[source.to_owned()],
        note,
        capture_id: Some(&format!(
            "correction-{}",
            // One message may correct several terms: one capture per term.
            support::digest(&format!("{source}#{id}"))
                .get(..16)
                .unwrap_or("")
        )),
    })?;
    let applied = Applied {
        term: id,
        operation: "correct",
        origin: Origin::Human,
        summary: json!({"preferred":spec.preferred,"names":draft.names(),"before":replaced.as_ref().map(|t| &t.preferred)}),
        evidence_refs: vec![source.to_owned()],
    };
    let revision = apply(
        state,
        &mut tx,
        org,
        project,
        None,
        actor,
        head,
        operation,
        note,
        vec![(id, path, content)],
        std::slice::from_ref(&applied),
    )
    .await?;
    tx.commit().await?;
    Ok(json!({"term":id,"revision":revision,"origin":"human","preferred":spec.preferred}))
}

/// A correction applied onto the term it corrects. Names the person now avoids leave
/// the aliases; a renamed preferred name stays an alias unless it is avoided.
pub fn merged(old: &TermSpec, correction: TermSpec) -> TermSpec {
    let same = |a: &str, b: &str| a.trim().eq_ignore_ascii_case(b.trim());
    let mut avoid = old.avoid.clone();
    for entry in correction.avoid {
        avoid.retain(|a| !same(&a.name, &entry.name));
        avoid.push(entry);
    }
    avoid.retain(|a| !same(&a.name, &correction.preferred));
    let mut aliases: Vec<String> = Vec::new();
    let candidates = old
        .aliases
        .iter()
        .cloned()
        .chain(std::iter::once(old.preferred.clone()))
        .chain(correction.aliases);
    for alias in candidates {
        if !same(&alias, &correction.preferred)
            && !avoid.iter().any(|a| same(&a.name, &alias))
            && !aliases.iter().any(|x| same(x, &alias))
        {
            aliases.push(alias);
        }
    }
    let mut represents = old.represents.clone();
    for anchor in correction.represents {
        if !represents.contains(&anchor) {
            represents.push(anchor);
        }
    }
    TermSpec {
        origin: correction.origin,
        preferred: correction.preferred,
        aliases,
        avoid,
        definition: if correction.definition.is_empty() {
            old.definition.clone()
        } else {
            correction.definition
        },
        identity: correction.identity.or_else(|| old.identity.clone()),
        states: if correction.states.is_empty() {
            old.states.clone()
        } else {
            correction.states
        },
        represents,
    }
}

/// The shape limits every written term obeys.
pub fn check_bounds(spec: &TermSpec) -> AppResult<()> {
    let names = spec
        .names()
        .chain(spec.avoid.iter().map(|a| a.name.as_str()));
    if spec.preferred.is_empty()
        || spec.definition.is_empty()
        || spec.aliases.len() > okf::MAX_ALIASES
        || names
            .into_iter()
            .any(|n| n.chars().count() > okf::MAX_NAME || n.contains(['\n', '\0']))
        || spec.definition.chars().count() > okf::MAX_DEFINITION
        || spec.represents.len() > 20
        || spec.states.len() > 20
    {
        return Err(AppError::Invalid(
            "A term needs a preferred name and a definition, at most 10 aliases, names of at most 64 characters and a definition of at most 600.".into(),
        ));
    }
    Ok(())
}

/// The System vocabulary principal, for callers that need it.
pub fn system_actor() -> Uuid {
    SYSTEM_VOCABULARY
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(preferred: &str, aliases: &[&str], avoid: &[&str], represents: &[&str]) -> TermSpec {
        TermSpec {
            origin: Origin::Learned,
            preferred: preferred.into(),
            aliases: aliases.iter().map(|a| (*a).to_owned()).collect(),
            avoid: avoid
                .iter()
                .map(|a| Avoid {
                    name: (*a).into(),
                    reason: String::new(),
                })
                .collect(),
            definition: "The agreed thing we build.".into(),
            identity: None,
            states: vec!["draft".into()],
            represents: represents.iter().map(|a| (*a).to_owned()).collect(),
        }
    }

    #[test]
    fn a_correction_keeps_what_it_does_not_change() {
        let old = spec("Brief", &["spec"], &[], &["table:briefs"]);
        let mut correction = spec("Pitch", &[], &["Brief"], &[]);
        correction.definition = String::new();
        correction.states = Vec::new();
        correction.origin = Origin::Human;
        let merged = merged(&old, correction);
        assert_eq!(merged.preferred, "Pitch");
        assert_eq!(
            merged.aliases,
            vec!["spec".to_owned()],
            "the avoided old name is not an alias"
        );
        assert_eq!(merged.avoid[0].name, "Brief");
        assert_eq!(merged.represents, vec!["table:briefs".to_owned()]);
        assert_eq!(merged.definition, "The agreed thing we build.");
        assert_eq!(merged.states, vec!["draft".to_owned()]);
        assert_eq!(merged.origin, Origin::Human);
        let renamed = merged_rename();
        assert!(
            renamed.aliases.contains(&"Brief".to_owned()),
            "a plain rename keeps the old name"
        );
    }

    fn merged_rename() -> TermSpec {
        merged(&spec("Brief", &[], &[], &[]), spec("Pitch", &[], &[], &[]))
    }
}
