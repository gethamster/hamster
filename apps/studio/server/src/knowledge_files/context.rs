//! Context preparation (ADR 0007): for a feature request, a bounded package of the
//! applicable accepted decisions, method, relevant documents, open questions and
//! related work, each cited by exact revision. Derived without model inference.
use super::graph::{self, Graph};
use super::okf::{self, Status};
use super::selection;
use super::*;
use std::collections::BTreeSet;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Prepare {
    request: String,
    revision: Option<Uuid>,
    /// Feature or scope documents the work starts from; their binding links apply.
    #[serde(default)]
    seeds: Vec<Uuid>,
    /// Phrases the request uses for business concepts; checked against the vocabulary.
    #[serde(default)]
    terms: Vec<String>,
}

const DOCUMENTS: usize = 6;
const PROPOSALS: usize = 8;
const WORK: usize = 6;
/// Characters of a required record's body shown beside its path. Required guidance is
/// text the agent must apply, so it comes inline: a model call to read a record costs far
/// more than its excerpt does in the calls that follow. Supporting material is the
/// opposite case and is a reference (`reference`).
///
/// Foundry, 11 November 2026: one package was 42 KB and was sent again with each of the
/// 20 model calls that followed. Its nine required records were all other deliveries'
/// scopes (16.5 KB), and five suggested documents came in full (8.5 KB).
const EXCERPT: usize = 1200;
/// Excerpt budget shared by all required records. Excerpts shorten to fit it; the
/// records themselves are never dropped (ADR 0010).
const REQUIRED_EXCERPTS: usize = 24_000;
/// Characters of one lesson to know shown in full at session start, and the budget the full
/// ones share (decision 7fa5b838). Runtime trigger hooks inject additional lessons on demand.
const LESSON_EXCERPT: usize = 1200;
const LESSON_EXCERPTS: usize = 2400;
/// How many of the best-matching lessons come with their text at session start; up to 5 more
/// come as a title and a one-line hook (`selection::MAX_SESSION_START_LESSONS`).
pub(crate) const FULL_LESSONS: usize = 2;
/// Longest one-line hook of a lesson listed by title.
const LESSON_HOOK: usize = 160;
/// Characters of an open question shown; the thread has the whole question.
const QUESTION: usize = 400;
const MAX_SEEDS: usize = 20;
const REQUEST_LIMIT: usize = 8000;
/// A hit is relevant when it scores near the best match and above a floor, so an
/// unrelated accepted decision is not swept in by a stray shared word.
const RELATIVE: f64 = 0.35;
const FLOOR: f64 = 1.5;

fn excerpt(graph: &Graph, id: Uuid, limit: usize) -> String {
    let node = &graph.nodes[&id];
    let body = node
        .concept
        .as_ref()
        .map_or(node.content.as_str(), |c| &c.body);
    let mut text: String = body.trim().chars().take(limit).collect();
    if body.trim().chars().count() > limit {
        text.push('…');
    }
    text
}

/// A required record: where it is, its rationale, the start of its body and the digest
/// of its content, which says whether guidance changed since a delivery was bound.
fn entry(graph: &Graph, id: Uuid, limit: usize) -> Value {
    let mut value = graph.summary(id);
    value["excerpt"] = json!(excerpt(graph, id, limit));
    value["rationale"] = json!(graph.rationale(id));
    value["contentSha256"] = json!(digest(graph.nodes[&id].content.as_bytes()));
    value
}

/// Supporting material is a reference: where the record is and why it is listed. It
/// is context, never guidance, so its text is read from its path only when wanted.
fn reference(graph: &Graph, id: Uuid, score: Option<f64>) -> Value {
    let mut value = graph.summary(id);
    if let Some(score) = score {
        value["score"] = json!((score * 1000.0).round() / 1000.0);
    }
    value
}

/// Whether a record the request matches by its words starts the closure of required
/// guidance. Decisions and methods never do by relevance alone, and a term only when the
/// request names it as a whole phrase. A scope does not either: it is the work order of
/// one delivery and is guidance for the work bound to it (an explicit seed), not for
/// another request that shares its words. Every delivery adds an accepted scope, so
/// scopes matched by relevance grew the package with each delivery.
fn seeds_by_relevance(kind: &str, standing: &str) -> bool {
    !kind.eq_ignore_ascii_case("decision")
        && !okf::is_scope(kind)
        && !okf::is_method_like(kind)
        && !okf::is_term(kind)
        && matches!(standing, "accepted" | "reference")
}

/// A lesson's one-line hook: the first line of its body that is not a heading, shortened.
fn hook(graph: &Graph, id: Uuid) -> String {
    let node = &graph.nodes[&id];
    let body = node
        .concept
        .as_ref()
        .map_or(node.content.as_str(), |c| &c.body);
    let line = body
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .unwrap_or_default()
        .replace("**", "");
    let mut text: String = line.chars().take(LESSON_HOOK).collect();
    if line.chars().count() > LESSON_HOOK {
        text.push('…');
    }
    text
}

/// Lessons to know, best match first: the first [`FULL_LESSONS`] with their text, each
/// shortened to share `LESSON_EXCERPTS`, and the rest with a one-line hook as their excerpt
/// and `full: false`, so the work reads one when it fits. An older agent shows the hook as
/// the lesson's text.
pub(crate) fn lessons(graph: &Graph, selected: &[(Uuid, Value)]) -> Vec<Value> {
    let full = selected.len().min(FULL_LESSONS);
    let per_item = (LESSON_EXCERPTS / full.max(1)).clamp(300, LESSON_EXCERPT);
    selected
        .iter()
        .enumerate()
        .map(|(at, (id, why))| {
            let mut value = entry(graph, *id, per_item);
            if at >= FULL_LESSONS {
                value["excerpt"] = json!(hook(graph, *id));
                value["full"] = json!(false);
            }
            value["fileId"] = json!(id);
            value["why"] = json!([why]);
            if let Some(recorded) = graph.nodes[id]
                .concept
                .as_ref()
                .and_then(|c| c.recorded.as_deref())
            {
                value["recorded"] = json!(recorded);
            }
            value
        })
        .collect()
}

fn kind(graph: &Graph, id: Uuid) -> String {
    graph.nodes[&id]
        .concept
        .as_ref()
        .map(|c| c.kind.to_ascii_lowercase())
        .unwrap_or_default()
}

/// Lexical relevance of free text (a thread title/brief) to the request.
fn overlap(request: &BTreeSet<String>, text: &str) -> usize {
    graph::tokens(text)
        .into_iter()
        .collect::<BTreeSet<_>>()
        .intersection(request)
        .count()
}

/// Ranked supporting items plus how many matching items were left out.
fn ranked<'a>(
    items: impl Iterator<Item = &'a (Uuid, f64)>,
    limit: usize,
    mut render: impl FnMut(Uuid, f64) -> Value,
) -> (Vec<Value>, usize) {
    let all: Vec<_> = items.collect();
    let omitted = all.len().saturating_sub(limit);
    (
        all.into_iter()
            .take(limit)
            .map(|(id, s)| render(*id, *s))
            .collect(),
        omitted,
    )
}

fn reasoned(graph: &Graph, items: &[(Uuid, Value)]) -> Vec<Value> {
    items
        .iter()
        .map(|(id, why)| {
            let mut value = graph.summary(*id);
            value["why"] = why.clone();
            value
        })
        .collect()
}

/// What one selection found for a request: its seeds, the selection, the relevant records
/// and the request's words.
pub(crate) struct Guided {
    pub seeds: Vec<selection::Seed>,
    pub selected: selection::Selection,
    pub relevant: Vec<(Uuid, f64)>,
    pub request_terms: BTreeSet<String>,
}

/// The guidance a request must follow at `graph`'s revision, from explicit seeds plus the
/// work documents and terms the request names. Pure: no database, so a thread read can
/// compute it on every read from the cached graph.
pub(crate) fn select_guidance(graph: &Graph, explicit: &[Uuid], request: &str) -> Guided {
    let hits = graph.search(request, None, &[], 50);
    let top = hits.first().map_or(0.0, |h| h.1);
    let relevant: Vec<(Uuid, f64)> = hits
        .iter()
        .copied()
        .filter(|(_, score)| *score >= FLOOR && *score >= top * RELATIVE)
        .collect();
    let request_terms: BTreeSet<String> = graph::tokens(request).into_iter().collect();
    // Explicit seeds first; then relevant work documents (features, notes) the request
    // matches. See `seeds_by_relevance` for what never seeds by relevance alone.
    let mut seeds: Vec<selection::Seed> = explicit
        .iter()
        .filter(|id| graph.nodes.contains_key(id))
        .map(|id| selection::Seed {
            id: *id,
            why: json!({"kind":"explicit"}),
        })
        .collect();
    for (id, score) in &relevant {
        if seeds_by_relevance(&kind(graph, *id), graph.standing(*id))
            && !seeds.iter().any(|s| s.id == *id)
        {
            seeds.push(selection::Seed {
                id: *id,
                why: json!({"kind":"relevant","score":(score * 1000.0).round() / 1000.0}),
            });
        }
    }
    // Accepted terms the request names start the closure too, so the rules a person
    // linked to a term apply whichever of its names the request uses.
    for (term, phrase, via) in selection::named_terms(graph, request) {
        if !seeds.iter().any(|s| s.id == term) {
            seeds.push(selection::Seed {
                id: term,
                why: json!({"kind":"term","phrase":phrase,"matched":via}),
            });
        }
    }
    let selected = selection::select_for(graph, &seeds, &request_terms, &relevant, request);
    Guided {
        seeds,
        selected,
        relevant,
        request_terms,
    }
}

pub(super) async fn prepare(
    state: &AppState,
    authority: &Authority<'_>,
    args: &Value,
    storage: &Storage,
) -> AppResult<Value> {
    let input: Prepare = serde_json::from_value(args.clone()).map_err(|_| {
        invalid("Provide the feature request text, an optional revision and optional seed document IDs.")
    })?;
    if input.request.trim().is_empty() || input.request.len() > REQUEST_LIMIT {
        return Err(invalid("Provide a feature request up to 8000 characters."));
    }
    if input.seeds.len() > MAX_SEEDS {
        return Err(invalid("Provide at most 20 seed documents."));
    }
    let graph = retrieval::graph_at(state, authority, input.revision, storage).await?;
    if input.seeds.iter().any(|id| !graph.nodes.contains_key(id)) {
        return Err(AppError::NotFound);
    }
    let Guided {
        seeds,
        selected,
        relevant,
        request_terms,
    } = select_guidance(&graph, &input.seeds, &input.request);
    let required_count = (selected.required.len() + selected.methods.len()).max(1);
    let per_item = (REQUIRED_EXCERPTS / required_count).clamp(160, EXCERPT);
    let render = |(id, reasons): &(Uuid, Vec<Value>)| {
        let mut value = entry(&graph, *id, per_item);
        value["why"] = json!(reasons);
        value
    };
    let decisions: Vec<Value> = selected
        .required
        .iter()
        .map(|item| {
            let mut value = render(item);
            // A replacement under discussion does not change accepted guidance.
            value["pendingReplacements"] = json!(
                graph
                    .incoming(item.0)
                    .filter(|e| (e.rel == "supersedes" || e.rel == okf::REVISES)
                        && graph.status(e.from) == Some(Status::Proposed))
                    .map(|e| graph.summary(e.from))
                    .collect::<Vec<_>>()
            );
            value
        })
        .collect();
    let method: Vec<Value> = selected.methods.iter().map(render).collect();
    let lessons = lessons(&graph, &selected.lessons);
    let required: BTreeSet<Uuid> = selected
        .required
        .iter()
        .chain(&selected.methods)
        .map(|r| r.0)
        .collect();
    // Explicit scope and binding relationships remain relevant even when lexical
    // ranking favors another document. Proposals are context, never guidance.
    let mut proposals = Vec::new();
    let mut proposal_ids = BTreeSet::new();
    for (id, why) in selected
        .scoped_proposals
        .iter()
        .chain(&selected.pending_constraints)
    {
        if proposal_ids.insert(*id) {
            let mut value = reference(&graph, *id, None);
            value["why"] = json!([why]);
            proposals.push(value);
        }
    }
    for (id, score) in &relevant {
        if graph.status(*id) == Some(Status::Proposed) && proposal_ids.insert(*id) {
            proposals.push(reference(&graph, *id, Some(*score)));
        }
    }
    let omitted_proposals = proposals.len().saturating_sub(PROPOSALS);
    proposals.truncate(PROPOSALS);
    // Relevant accepted records that are not required are suggestions, labelled so.
    // Another delivery's scope is neither: it is counted, and found by search when wanted.
    let other_scopes = relevant
        .iter()
        .filter(|(id, _)| {
            !required.contains(id)
                && okf::is_scope(&kind(&graph, *id))
                && matches!(graph.standing(*id), "reference" | "accepted")
        })
        .count();
    let (documents, omitted_documents) = ranked(
        relevant.iter().filter(|(id, _)| {
            let kind = kind(&graph, *id);
            !required.contains(id)
                && !okf::is_scope(&kind)
                && !okf::is_method_like(&kind)
                && matches!(graph.standing(*id), "reference" | "accepted")
        }),
        DOCUMENTS,
        |id, s| reference(&graph, id, Some(s)),
    );
    let (historical, omitted_historical) = ranked(
        relevant
            .iter()
            .filter(|(id, _)| graph.standing(*id) == "historical"),
        DOCUMENTS,
        |id, s| reference(&graph, id, Some(s)),
    );
    let mut selection_report = json!({
        "complete": selected.complete(),
        "unresolved": selected.unresolved,
        "seeds": seeds.iter().map(|s| { let mut v = graph.summary(s.id); v["why"] = s.why.clone(); v }).collect::<Vec<_>>(),
        "dependencies": reasoned(&graph, &selected.dependencies),
        "pendingConstraints": reasoned(&graph, &selected.pending_constraints),
        "excludedMethods": reasoned(&graph, &selected.excluded_methods),
        "requiredCount": selected.required.len() + selected.methods.len(),
        "excerptChars": per_item,
        "omitted": {"openProposals": omitted_proposals, "documents": omitted_documents, "historical": omitted_historical, "otherScopes": other_scopes, "lessons": selected.lessons_truncated},
        "relations": {
            "binding": selection::BINDING,
            "inverseBinding": selection::INVERSE_BINDING,
            "lifecycle": ["supersedes"],
            "supporting": "references and every other relation are context, never policy",
        },
    });
    let has_vocabulary = !graph.vocabulary().is_empty();
    if has_vocabulary {
        selection_report["relations"]["vocabulary"] = json!(
            "A term names a concept in the project's words. Its relations (kind_of, part_of, same_as_in another project) and has or ambiguous_with links describe terms and are context, never policy; a term's constrained_by and depends_on links bind like any seed's."
        );
        selection_report["vocabularyTruncated"] = json!(selected.vocabulary_truncated);
    }
    let questions = sqlx::query("SELECT q.id,q.question,q.thread_id,t.title FROM team_questions q JOIN team_work w ON w.thread_id=q.thread_id JOIN workspace_threads t ON t.id=q.thread_id WHERE w.project_id=$1 AND q.answer IS NULL ORDER BY q.id LIMIT 50")
        .bind(authority.project_id)
        .fetch_all(&state.pool)
        .await?;
    let mut matched_questions = Vec::new();
    let mut candidate_threads = BTreeSet::new();
    for row in questions {
        let question: String = row.get("question");
        let title: String = row.get("title");
        if overlap(&request_terms, &format!("{question} {title}")) > 0 {
            let thread: Uuid = row.get("thread_id");
            candidate_threads.insert(thread);
            matched_questions.push((row.get::<Uuid, _>("id"), thread, title, question));
        }
    }
    let work = sqlx::query(&format!("SELECT t.id,t.title,t.brief,w.state,w.scope_binding FROM team_work w JOIN workspace_threads t ON t.id=w.thread_id WHERE w.project_id=$1 AND w.state NOT IN {} ORDER BY w.updated_at DESC LIMIT 100", crate::team_work::ENDED))
        .bind(authority.project_id)
        .fetch_all(&state.pool)
        .await?;
    let mut matched_work = Vec::new();
    for row in work {
        let title: String = row.get("title");
        let brief: String = row.get("brief");
        let score = overlap(&request_terms, &format!("{title} {brief}"));
        if score >= 2 {
            let thread: Uuid = row.get("id");
            candidate_threads.insert(thread);
            matched_work.push((
                score,
                thread,
                title,
                row.get::<String, _>("state"),
                row.get::<Option<Value>, _>("scope_binding"),
            ));
        }
    }
    let visible: BTreeSet<Uuid> = if candidate_threads.is_empty() {
        BTreeSet::new()
    } else {
        state
            .authz
            .filter_visible(
                authority.actor_id,
                authority.org_id,
                candidate_threads.into_iter().collect(),
                "read",
            )
            .await?
            .into_iter()
            .collect()
    };
    let mut open_questions = Vec::new();
    for (id, thread, title, question) in matched_questions {
        if !visible.contains(&thread) {
            continue;
        }
        let shown: String = question.chars().take(QUESTION).collect();
        open_questions.push(json!({
            "id": id,
            "threadId": thread,
            "thread": title,
            "truncated": shown.len() < question.len(),
            "question": shown,
        }));
    }
    let mut related: Vec<(usize, Value)> = Vec::new();
    for (score, thread, title, work_state, scope_binding) in matched_work {
        if !visible.contains(&thread) {
            continue;
        }
        related.push((
            score,
            json!({
                "threadId": thread,
                "title": title,
                "state": work_state,
                "scopeBinding": scope_binding,
            }),
        ));
    }
    related.sort_by_key(|r| std::cmp::Reverse(r.0));
    let related: Vec<Value> = related.into_iter().take(WORK).map(|r| r.1).collect();
    let mut package = json!({
        "revision": graph.revision,
        "request": input.request,
        "applicableDecisions": decisions,
        "method": method,
        "lessons": lessons,
        "selection": selection_report,
        "openProposals": proposals,
        "documents": documents,
        "historical": historical,
        "openQuestions": open_questions,
        "relatedWork": related,
        "guidance": "applicableDecisions and method are the complete required guidance at this revision; each says why it applies. When selection.complete is false, resolve selection.unresolved before delegating. Accepted decisions are effective guidance at this revision. If the request conflicts with one, explain it with its path and revision before delegating; a pending replacement changes nothing until a human accepts it. Proposals, documents and historical records are context, not guidance, and are listed by path without their text. Every record gives its path: read it in full only when its excerpt or title is not enough. lessons are what earlier work learned that matches this request, best match first: they apply without an accept and do not bind like decisions, but know each one and apply it where it fits; one with full false comes with a one-line excerpt, so read it when it fits.",
    });
    if !input.terms.is_empty() {
        if input.terms.len() > 64 {
            return Err(invalid("Provide at most 64 terms."));
        }
        // Deterministic coverage: which of the request's own words the vocabulary
        // resolves, which are avoided names, which are ambiguous and which are new.
        package["coverage"] = super::vocabulary::read::coverage(&graph, &input.terms);
    }
    if has_vocabulary {
        package["vocabulary"] = json!(
            selected
                .vocabulary
                .iter()
                .map(|(id, why)| {
                    let mut value = graph.summary(*id);
                    value["why"] = json!(why);
                    value["contentSha256"] = json!(digest(graph.nodes[id].content.as_bytes()));
                    value
                })
                .collect::<Vec<_>>()
        );
        package["guidance"] = json!(format!(
            "{} vocabulary lists the project's own names for what this request is about: use each term's preferred name and never an avoided one.",
            package["guidance"].as_str().unwrap_or_default()
        ));
    }
    let bytes = package.to_string().len();
    package["bytes"] = json!(bytes);
    Ok(package)
}

fn pin(graph: &Graph, id: Uuid) -> Value {
    let node = &graph.nodes[&id];
    let mut value = graph.summary(id);
    value["fileId"] = json!(id);
    value["contentSha256"] = json!(digest(node.content.as_bytes()));
    value
}

/// Explains every gap in a refused binding, so the delegation waits visibly.
fn incomplete(selection: &Value) -> AppError {
    let gaps: Vec<String> = selection["unresolved"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|gap| {
            let at = gap["target"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| gap["document"]["path"].as_str().map(str::to_owned))
                .unwrap_or_default();
            format!(
                "{} {at}: {}",
                gap["gap"].as_str().unwrap_or("gap"),
                gap["detail"].as_str().unwrap_or("")
            )
        })
        .collect();
    AppError::Conflict(format!(
        "Required guidance for this scope is incomplete; resolve it before delegating. {}",
        gaps.join("; ")
    ))
}

/// Delivery binding for delegated work: the accepted scope plus every required
/// accepted decision and applicable method, all at one exact revision, each with
/// its reasons. Refuses when the required set cannot be established completely.
pub(crate) async fn bind(
    state: &AppState,
    grant: &Grant,
    scope: Uuid,
    request: &str,
) -> AppResult<Value> {
    let authority = Authority::from(grant);
    let storage = Storage::configured()?;
    let graph = retrieval::graph_at(state, &authority, None, &storage).await?;
    let node = graph.nodes.get(&scope).ok_or(AppError::NotFound)?;
    if graph.status(scope) != Some(Status::Accepted) {
        return Err(AppError::Conflict(
            "This scope is not accepted, and delegating could not accept it: only its author, holding approve on this project, accepts it by delegating. No thread was started. Tell the member which scope awaits acceptance and that someone with approve must accept it in Studio; do not start other threads in its place."
                .into(),
        ));
    }
    let scope_text = node
        .concept
        .as_ref()
        .map_or(node.content.clone(), |c| format!("{} {}", c.title, c.body));
    // The text only ranks supporting material; the seeded scope fixes the
    // required guidance, so a long scope is cut to the request limit.
    let mut text = format!("{request}\n{scope_text}");
    if text.len() > REQUEST_LIMIT {
        let mut end = REQUEST_LIMIT;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    let package = prepare(
        state,
        &authority,
        &json!({"request":text,"revision":graph.revision,"seeds":[scope]}),
        &storage,
    )
    .await?;
    if package["selection"]["complete"] != json!(true) {
        return Err(incomplete(&package["selection"]));
    }
    let selection = &package["selection"];
    let (decisions, method, read_on_demand) = bound_and_on_demand(&graph, &package, scope, &text);
    let mut binding = json!({
        "revision": graph.revision,
        "scope": pin(&graph, scope),
        "decisions": decisions,
        "method": method,
        // Required guidance past what one delegation binds: the delivery is told of each and
        // reads it on demand (INDEX.md lists it first, `system-agent knowledge` reads it).
        "readOnDemand": read_on_demand,
        // Lessons to know carry their text: the coding session gets it in its task.
        "lessons": package["lessons"],
        "selection": {
            "complete": true,
            "requiredCount": selection["requiredCount"],
            "dependencies": selection["dependencies"],
            "pendingConstraints": selection["pendingConstraints"],
            "excludedMethods": selection["excludedMethods"],
        },
    });
    if let Ok((project, obligations)) = super::request_scope::contract_summary(&node.content) {
        binding["verdictProject"] = json!({"project":project,"obligations":obligations});
    }
    // Accepted terms pin by content hash like decisions, so delivery speaks the
    // vocabulary of the exact revision it was bound at.
    if let Some(terms) = package["vocabulary"].as_array() {
        binding["vocabulary"] = json!(
            terms
                .iter()
                .filter_map(|d| {
                    let id: Uuid = d["id"].as_str()?.parse().ok()?;
                    let mut value = pin(&graph, id);
                    value["why"] = d["why"].clone();
                    Some(value)
                })
                .collect::<Vec<_>>()
        );
    }
    Ok(binding)
}

/// Splits a package's required guidance (decisions and methods, the scope aside) into what the
/// delegation binds and what it reads on demand: the [`selection::MAX_BOUND`] most relevant
/// ([`selection::rank`]) are bound, the rest stay required by reference. Each pin carries its
/// `rank`, so a task that must shrink to fit drops the least relevant first.
fn bound_and_on_demand(
    graph: &Graph,
    package: &Value,
    scope: Uuid,
    request: &str,
) -> (Vec<Value>, Vec<Value>, Vec<Value>) {
    let required: Vec<(bool, Uuid, &Value)> = [("method", true), ("applicableDecisions", false)]
        .into_iter()
        .flat_map(|(key, is_method)| {
            package[key]
                .as_array()
                .into_iter()
                .flatten()
                .map(move |d| (is_method, d))
        })
        .filter_map(|(is_method, d)| {
            let id: Uuid = d["id"].as_str()?.parse().ok()?;
            (id != scope).then_some((is_method, id, d))
        })
        .collect();
    let reasons: Vec<(Uuid, &[Value])> = required
        .iter()
        .map(|(_, id, d)| (*id, d["why"].as_array().map_or(&[][..], Vec::as_slice)))
        .collect();
    let scores: std::collections::BTreeMap<Uuid, f64> = graph
        .search(request, None, &[], usize::MAX)
        .into_iter()
        .collect();
    let (mut decisions, mut method, mut on_demand) = (Vec::new(), Vec::new(), Vec::new());
    for (rank, id) in selection::rank(&reasons, &scores).into_iter().enumerate() {
        let Some((is_method, _, d)) = required.iter().find(|r| r.1 == id) else {
            continue;
        };
        let mut value = pin(graph, id);
        value["why"] = d["why"].clone();
        value["rank"] = json!(rank);
        if rank >= selection::MAX_BOUND {
            value["kind"] = json!(if *is_method { "method" } else { "decision" });
            on_demand.push(value);
        } else if *is_method {
            method.push(value);
        } else {
            decisions.push(value);
        }
    }
    (decisions, method, on_demand)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scope_or_a_decision_does_not_seed_guidance_because_its_words_match() {
        // Work documents the request is about seed the closure of required guidance.
        assert!(seeds_by_relevance("feature", "accepted"));
        assert!(seeds_by_relevance("note", "reference"));
        // Another delivery's scope shares words with a request; it is not guidance for it.
        assert!(!seeds_by_relevance("scope", "accepted"));
        assert!(!seeds_by_relevance("Scope", "accepted"));
        assert!(!seeds_by_relevance("decision", "accepted"));
        assert!(!seeds_by_relevance("method", "accepted"));
        assert!(!seeds_by_relevance("lesson", "accepted"));
        assert!(!seeds_by_relevance("term", "accepted"));
        // A proposed or historical document never does.
        assert!(!seeds_by_relevance("feature", "proposed"));
        assert!(!seeds_by_relevance("feature", "historical"));
    }

    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
    async fn postgres_wave1c_context_and_overlap_two_viewer_private_thread_isolation()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("wave1c_context_overlap", |pool| async move {
            let _identity = crate::identity_fixture::Fixture::start().await?;
            let state = crate::workspace::join_smoke::state(pool.clone()).await?;
            let (alice, bob, project) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
            let mut tx = pool.begin().await?;
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Alice'),($2,'Bob')")
                .bind(alice)
                .bind(bob)
                .execute(&mut *tx)
                .await?;
            let org = state.authz.bootstrap_org_in_tx(&mut tx, alice).await?;
            sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
                .bind(org)
                .bind(bob)
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$2,'user',$3,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Contributor'")
                .bind(Uuid::new_v4())
                .bind(org)
                .bind(bob)
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Core','core')")
                .bind(project)
                .bind(org)
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
                .bind(project)
                .bind(org)
                .bind(alice)
                .execute(&mut *tx)
                .await?;

            let alice_grant_id = Uuid::new_v4();
            let bob_grant_id = Uuid::new_v4();
            for (gid, uid) in [(alice_grant_id, alice), (bob_grant_id, bob)] {
                sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'test','Test',$5,now()+interval '1 day')")
                    .bind(gid)
                    .bind(uid)
                    .bind(org)
                    .bind(project)
                    .bind(gid.to_string())
                    .execute(&mut *tx)
                    .await?;
            }
            let grant_id = alice_grant_id;

            // Create one public thread and one private thread owned by Alice, both matching keywords.
            let public_thread = Uuid::new_v4();
            let private_thread = Uuid::new_v4();
            for (tid, private, title) in [
                (public_thread, false, "Billing invoice webhook retry queue"),
                (private_thread, true, "Billing invoice secret private audit"),
            ] {
                let conv_id = Uuid::new_v4();
                sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'conversation',$4)")
                    .bind(conv_id)
                    .bind(org)
                    .bind(project)
                    .bind(alice)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,application_id) VALUES($1,$2,$3,$4,$5,'system-agent')")
                    .bind(conv_id)
                    .bind(org)
                    .bind(project)
                    .bind(alice)
                    .bind(format!("wave1c-ctx-conv-{tid}"))
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,private,creator_id) VALUES($1,$2,$3,$3,'thread',$4,$5)")
                    .bind(tid)
                    .bind(org)
                    .bind(project)
                    .bind(private)
                    .bind(alice)
                    .execute(&mut *tx)
                    .await?;
                state.authz.grant_owner_in_tx(&mut tx, org, tid, alice).await?;
                sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,$2,$2)")
                    .bind(tid)
                    .bind(title)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("INSERT INTO workspace_thread_members(thread_id,user_id,role) VALUES($1,$2,'owner')")
                    .bind(tid)
                    .bind(alice)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state,updated_at) VALUES($1,$2,$3,$4,$5,$6,$7,'sha','running',now())")
                    .bind(tid)
                    .bind(org)
                    .bind(project)
                    .bind(conv_id)
                    .bind(alice)
                    .bind(grant_id)
                    .bind(format!("start-{tid}"))
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("INSERT INTO team_questions(id,thread_id,operation_id,question,respondent_id,wait_for_answer) VALUES($1,$2,$3,$4,$5,true)")
                    .bind(Uuid::new_v4())
                    .bind(tid)
                    .bind(format!("q-{tid}"))
                    .bind(format!("Should {title} use idempotency keys?"))
                    .bind(alice)
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;

            // Seed one published knowledge revision in memory so context::prepare runs.
            let storage = Storage::in_memory("wave1c-context");
            let doc_id = Uuid::new_v4();
            let rev_id = Uuid::new_v4();
            let doc_body = "---\ntype: document\ntitle: Billing overview\n---\nBilling invoice notes.\n";
            let doc_ref = storage.seed_in_memory("docs/billing.md", doc_body.as_bytes().to_vec());
            let manifest = json!({
                "schema_version": 1,
                "project_id": project,
                "revision": rev_id,
                "parent_revision": null,
                "files": [{"id": doc_id, "path": "docs/billing.md", "object": doc_ref}]
            });
            let manifest_ref = storage.seed_in_memory("manifest.json", serde_json::to_vec(&manifest)?);
            sqlx::query("INSERT INTO knowledge_file_publications(project_id,revision,actor_id,operation_id,request_sha256,manifest_ref,created_at) VALUES($1,$2,$3,'seed-1','sha',$4,now())")
                .bind(project)
                .bind(rev_id)
                .bind(alice)
                .bind(json!(manifest_ref))
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO knowledge_file_heads(project_id,revision) VALUES($1,$2)")
                .bind(project)
                .bind(rev_id)
                .execute(&pool)
                .await?;

            let alice_grant = crate::agent_access::Grant {
                id: alice_grant_id,
                actor_id: alice,
                org_id: org,
                project_id: project,
                client_id: "test".into(),
            };
            let bob_grant = crate::agent_access::Grant {
                id: bob_grant_id,
                actor_id: bob,
                org_id: org,
                project_id: project,
                client_id: "test".into(),
            };
            let alice_auth = Authority::from(&alice_grant);
            let bob_auth = Authority::from(&bob_grant);
            let req = json!({"request": "Billing invoice webhook retry audit"});

            // Alice sees both threads; Bob sees ONLY the public thread!
            let alice_pkg = prepare(&state, &alice_auth, &req, &storage).await?;
            let alice_q_threads: Vec<&str> = alice_pkg["openQuestions"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|q| q["threadId"].as_str())
                .collect();
            let alice_w_threads: Vec<&str> = alice_pkg["relatedWork"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|w| w["threadId"].as_str())
                .collect();
            assert!(alice_q_threads.contains(&public_thread.to_string().as_str()));
            assert!(alice_q_threads.contains(&private_thread.to_string().as_str()));
            assert!(alice_w_threads.contains(&public_thread.to_string().as_str()));
            assert!(alice_w_threads.contains(&private_thread.to_string().as_str()));

            let bob_pkg = prepare(&state, &bob_auth, &req, &storage).await?;
            let bob_q_threads: Vec<&str> = bob_pkg["openQuestions"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|q| q["threadId"].as_str())
                .collect();
            let bob_w_threads: Vec<&str> = bob_pkg["relatedWork"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|w| w["threadId"].as_str())
                .collect();
            assert!(bob_q_threads.contains(&public_thread.to_string().as_str()));
            assert!(!bob_q_threads.contains(&private_thread.to_string().as_str()));
            assert!(bob_w_threads.contains(&public_thread.to_string().as_str()));
            assert!(!bob_w_threads.contains(&private_thread.to_string().as_str()));

            // Batched overlap::check never leaks Alice's private thread to Bob.
            let bob_overlap = crate::workspace::overlap::check(
                &state,
                bob,
                org,
                project,
                "Billing invoice secret private audit",
                None,
            )
            .await
            .json();
            assert!(
                !bob_overlap.to_string().contains(&private_thread.to_string()),
                "private thread leaked in overlap: {bob_overlap}"
            );

            // knowledge.context validates request before launching context::prepare / overlap.
            let empty_err = super::super::execute_with_storage(
                &state,
                &alice_grant,
                "knowledge.context",
                &json!({"request": "   "}),
                &storage,
            )
            .await;
            assert!(matches!(empty_err, Err(AppError::Invalid(_))), "{empty_err:?}");
            let huge = "a".repeat(8001);
            let huge_err = super::super::execute_with_storage(
                &state,
                &alice_grant,
                "knowledge.context",
                &json!({"request": huge}),
                &storage,
            )
            .await;
            assert!(matches!(huge_err, Err(AppError::Invalid(_))), "{huge_err:?}");
            Ok(())
        })
        .await
    }
}
