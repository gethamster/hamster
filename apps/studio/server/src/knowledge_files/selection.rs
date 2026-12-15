//! Deterministic guidance selection for prepared context and delivery binding
//! (ADR 0010). Required guidance is established by explicit structure only: typed
//! constraint/dependency links from the work's seed documents, explicit
//! `applies_to` keys, and method scope. Lexical relevance only ranks supporting
//! material; it never truncates or replaces required guidance.
//!
//! Relation semantics:
//! - `constrained_by` and `depends_on` (seed → target) and `constrains`
//!   (target → seed) are binding: the target's accepted guidance applies to the work.
//! - `supersedes` is lifecycle: a superseded link target resolves to its single
//!   accepted replacement; a proposed replacement changes nothing until accepted.
//! - `references` (including plain Markdown links) and every other relation are
//!   supporting context, never policy.
//!
//! Methods and lessons bind by scope: an accepted method without `applies_to`
//! binds all work; a lesson always carries `applies_to` and binds only matching
//! work. Proposed, rejected, superseded and retired lessons never bind.
//!
//! Lessons apply without an accept: every lesson that matches the work (by an `applies_to`
//! key the work names itself, by a key the request spells out when the lesson's words match
//! too, or by its words) and is not rejected, retired or replaced by a
//! newer lesson is a lesson to know (`Selection::lessons`), best word match first. Lessons to know never bind and never leave a gap; the
//! delivery prompt, the coding session and context packages carry them with their text.
//!
//! Vocabulary terms are never required guidance themselves. An accepted term the
//! request names (by its preferred name, an alias or an avoided name) seeds the
//! closure, so the rules a person linked to it apply, and lends its names and keys to
//! `applies_to` matching with `matched: "alias"`. Proposed terms change nothing.
use super::graph::Graph;
use super::okf::{Status, is_lesson, is_method_like, is_scope, is_term};
use super::vocabulary::{Phrase, Via};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use uuid::Uuid;

/// Seed → target relations that impose the target on the work.
pub const BINDING: &[&str] = &["constrained_by", "depends_on"];
/// Target → seed relations with the same meaning, authored from the constraint side.
pub const INVERSE_BINDING: &[&str] = &["constrains"];
/// Constraint chains deeper than this are reported as incomplete, never cut silently.
pub const MAX_DEPTH: usize = 4;
/// Most required records one delegation places on disk in full. When more apply, the most
/// relevant ([`rank`]) are bound and the rest stay required by reference: the delivery is told
/// of each and reads it on demand. There is no cap on how much guidance applies, so a large
/// required set never refuses work.
pub const MAX_BOUND: usize = 64;
/// Most vocabulary terms one selection carries; more are counted, never silently cut.
pub const VOCABULARY_CAP: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gap {
    /// A binding link names a document that is missing or not readable by the caller.
    MissingOrUnreadable,
    /// A linked record is superseded or rejected and has no accepted replacement.
    NoEffectiveGuidance,
    /// A linked record has several accepted replacements; which applies is ambiguous.
    MultipleReplacements,
    /// The constraint chain continues past `MAX_DEPTH`.
    TraversalIncomplete,
}

impl Gap {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MissingOrUnreadable => "missing_or_unreadable",
            Self::NoEffectiveGuidance => "no_effective_guidance",
            Self::MultipleReplacements => "multiple_replacements",
            Self::TraversalIncomplete => "traversal_incomplete",
        }
    }
}

/// A seed document and why it was treated as the work's starting point.
pub struct Seed {
    pub id: Uuid,
    pub why: Value,
}

#[derive(Default)]
pub struct Selection {
    /// Accepted non-method guidance, in selection order, each with its reasons.
    pub required: Vec<(Uuid, Vec<Value>)>,
    /// Accepted methods that apply, each with its reasons.
    pub methods: Vec<(Uuid, Vec<Value>)>,
    /// Accepted methods scoped elsewhere, with their scope.
    pub excluded_methods: Vec<(Uuid, Value)>,
    /// Reference documents reached through binding links (expanded, not policy).
    pub dependencies: Vec<(Uuid, Value)>,
    /// Proposed documents a binding link names: visible, not guidance.
    pub pending_constraints: Vec<(Uuid, Value)>,
    /// Proposed records matching the work scope: context only, never binding.
    pub scoped_proposals: Vec<(Uuid, Value)>,
    /// Gaps that prevent a complete binding.
    pub unresolved: Vec<Value>,
    /// Accepted vocabulary terms that apply, with reasons. Supporting context, never a gap.
    pub vocabulary: Vec<(Uuid, Vec<Value>)>,
    /// Applicable terms beyond `VOCABULARY_CAP`.
    pub vocabulary_truncated: usize,
    /// Lessons to know: matching lessons that are not bound as methods, best match and
    /// newest first, each with why it matched. Context the work must know, never a gap.
    pub lessons: Vec<(Uuid, Value)>,
    /// Matching lessons left out. Always 0: every lesson that clears the relevance bar is
    /// served, and only its size is bounded (`context::lessons` gives all but the strongest
    /// few as one line each). Kept for readers of `omitted.lessons`.
    pub lessons_truncated: usize,
}

impl Selection {
    pub fn complete(&self) -> bool {
        self.unresolved.is_empty()
    }
}

fn kind(graph: &Graph, id: Uuid) -> String {
    graph.nodes[&id]
        .concept
        .as_ref()
        .map(|c| c.kind.to_ascii_lowercase())
        .unwrap_or_default()
}

fn applies_to(graph: &Graph, id: Uuid) -> Vec<String> {
    graph.nodes[&id]
        .concept
        .as_ref()
        .map(|c| c.applies_to.clone())
        .unwrap_or_default()
}

pub fn normalize(key: &str) -> String {
    key.trim().to_lowercase()
}

/// What the work is about, for `applies_to` matching.
#[derive(Default)]
pub struct WorkKeys {
    /// Normalized keys of the seeds the work names itself (its scope, the knowledge on its
    /// thread, the terms its request names), not of documents seeded only because the
    /// request's words matched them: such notes carry broad keys, and every decision, method
    /// or lesson sharing one would apply to work it has nothing to do with.
    pub seed_keys: BTreeSet<String>,
    /// Stemmed tokens of the request text.
    pub request_terms: BTreeSet<String>,
    /// Phrases an accepted term the request names lends to matching: its names and
    /// its own `applies_to` keys, each with the term and the request phrase.
    pub alias_keys: BTreeMap<Phrase, (Uuid, String)>,
}

/// The explicit applicability match for a record's keys, if any: a key shared with
/// the work's seed documents, a key whose every token appears in the request, or a
/// key that is another name (or a key) of a term the request names.
fn key_match(keys: &[String], work: &WorkKeys) -> Option<Value> {
    keys.iter().find_map(|key| {
        if work.seed_keys.contains(&normalize(key)) {
            return Some(json!({"kind":"appliesTo","key":key,"matched":"seed"}));
        }
        let tokens = super::graph::tokens(key);
        if !tokens.is_empty() && tokens.iter().all(|t| work.request_terms.contains(t)) {
            return Some(json!({"kind":"appliesTo","key":key,"matched":"request"}));
        }
        let (term, phrase) = work.alias_keys.get(&Phrase::of(key)?)?;
        Some(json!({"kind":"appliesTo","key":key,"matched":"alias","term":term,"phrase":phrase}))
    })
}

/// Whether a seed is there only because the request's words matched it.
pub fn seeded_by_words(seed: &Seed) -> bool {
    seed.why["kind"] == "relevant"
}

/// Accepted records that replace `id` through `supersedes`, following superseded
/// intermediates. Bounded by `MAX_DEPTH`.
fn effective_replacements(graph: &Graph, id: Uuid) -> Vec<Uuid> {
    if let Some(current) = graph.successor(id)
        && graph.status(current) == Some(Status::Accepted)
    {
        return vec![current];
    }
    let mut found = Vec::new();
    let mut seen = BTreeSet::from([id]);
    let mut frontier = vec![id];
    for _ in 0..MAX_DEPTH {
        let mut next = Vec::new();
        for at in frontier {
            for edge in graph.incoming(at).filter(|e| e.rel == "supersedes") {
                if !seen.insert(edge.from) {
                    continue;
                }
                match graph.status(edge.from) {
                    Some(Status::Accepted) => found.push(edge.from),
                    Some(Status::Superseded) => next.push(edge.from),
                    _ => {}
                }
            }
        }
        frontier = next;
    }
    found
}

fn step(from: Uuid, rel: &str, to: Uuid) -> Value {
    json!({"from":from,"rel":rel,"to":to})
}

/// Binding edges leaving `at`: (relation, next document, written direction).
fn binding_edges(graph: &Graph, at: Uuid) -> Vec<(String, Uuid)> {
    let forward = graph
        .outgoing(at)
        .filter(|e| BINDING.contains(&e.rel.as_str()))
        .map(|e| (e.rel.clone(), e.to));
    let inverse = graph
        .incoming(at)
        .filter(|e| INVERSE_BINDING.contains(&e.rel.as_str()))
        .map(|e| (format!("{}(inverse)", e.rel), e.from));
    forward.chain(inverse).collect()
}

#[derive(Default)]
struct Builder {
    required: BTreeMap<Uuid, Vec<Value>>,
    required_order: Vec<Uuid>,
    methods: BTreeMap<Uuid, Vec<Value>>,
    method_order: Vec<Uuid>,
    terms: BTreeMap<Uuid, Vec<Value>>,
    term_order: Vec<Uuid>,
}

impl Builder {
    fn require(&mut self, graph: &Graph, id: Uuid, reason: Value) {
        let kind = kind(graph, id);
        let (map, order) = if is_term(&kind) {
            (&mut self.terms, &mut self.term_order)
        } else if is_method_like(&kind) {
            (&mut self.methods, &mut self.method_order)
        } else {
            (&mut self.required, &mut self.required_order)
        };
        let reasons = map.entry(id).or_insert_with(|| {
            order.push(id);
            Vec::new()
        });
        if reasons.len() < 4 && !reasons.contains(&reason) {
            reasons.push(reason);
        }
    }
}

/// Accepted terms the text names as whole phrases: (term, phrase as written, how).
pub fn named_terms(graph: &Graph, text: &str) -> Vec<(Uuid, String, Via)> {
    let vocabulary = graph.vocabulary();
    let mut found: Vec<(Uuid, String, Via)> = Vec::new();
    for hit in vocabulary.scan(text) {
        let accepted: Vec<(Uuid, Via)> = hit
            .terms
            .iter()
            .copied()
            .filter(|(id, _)| vocabulary.entries.get(id).is_some_and(|e| e.accepted()))
            .collect();
        // A phrase naming several terms is ambiguous: it seeds nothing.
        if let [(id, via)] = accepted.as_slice()
            && !found.iter().any(|f| f.0 == *id)
        {
            found.push((*id, hit.phrase.as_str().to_owned(), *via));
        }
    }
    found
}

/// Selects required guidance for work starting at `seeds`, without request text.
#[cfg(test)]
pub fn select(
    graph: &Graph,
    seeds: &[Seed],
    request_terms: &BTreeSet<String>,
    relevant: &[(Uuid, f64)],
) -> Selection {
    select_for(graph, seeds, request_terms, relevant, "")
}

/// Selects required guidance for work starting at `seeds`, reading the request text
/// for the vocabulary terms it names.
pub fn select_for(
    graph: &Graph,
    seeds: &[Seed],
    request_terms: &BTreeSet<String>,
    relevant: &[(Uuid, f64)],
    request: &str,
) -> Selection {
    let mut out = Selection::default();
    let mut b = Builder::default();
    let seed_ids: BTreeSet<Uuid> = seeds.iter().map(|s| s.id).collect();
    // 1. Constraint/dependency closure from the seeds.
    let mut seen: BTreeSet<Uuid> = seed_ids.clone();
    let mut queue: VecDeque<(Uuid, Vec<Value>, Uuid)> =
        seeds.iter().map(|s| (s.id, Vec::new(), s.id)).collect();
    for seed in seeds {
        if graph.status(seed.id) == Some(Status::Accepted) {
            b.require(graph, seed.id, json!({"kind":"seed","seed":seed.why}));
        }
    }
    let named = named_terms(graph, request);
    let mut work = WorkKeys {
        request_terms: request_terms.clone(),
        ..WorkKeys::default()
    };
    for (term, phrase, via) in &named {
        b.require(
            graph,
            *term,
            json!({"kind":"named","phrase":phrase,"matched":via}),
        );
        let entry = &graph.vocabulary().entries[term];
        let keys = entry
            .spec
            .names()
            .map(str::to_owned)
            .chain(applies_to(graph, *term));
        for key in keys {
            if let Some(key) = Phrase::of(&key) {
                work.alias_keys
                    .entry(key)
                    .or_insert((*term, phrase.clone()));
            }
        }
    }
    // A named term starts the closure like a seed, so its binding links apply.
    for (term, _, _) in &named {
        if seen.insert(*term) {
            queue.push_back((*term, Vec::new(), *term));
        }
    }
    while let Some((at, chain, seed)) = queue.pop_front() {
        for (rel, target) in graph
            .dangling
            .iter()
            .filter(|d| d.0 == at && BINDING.contains(&d.1.as_str()))
            .map(|d| (d.1.clone(), d.2.clone()))
        {
            out.unresolved.push(json!({"gap":Gap::MissingOrUnreadable.as_str(),"from":at,"rel":rel,"target":target,"seed":seed,
                "detail":"A binding link names a document that is missing or not readable at this revision."}));
        }
        let edges = binding_edges(graph, at);
        if chain.len() >= MAX_DEPTH {
            if edges.iter().any(|(_, next)| !seen.contains(next)) {
                out.unresolved.push(json!({"gap":Gap::TraversalIncomplete.as_str(),"at":at,"seed":seed,"depth":chain.len(),
                    "detail":"The constraint chain continues beyond the traversal depth."}));
            }
            continue;
        }
        for (rel, next) in edges {
            if !seen.insert(next) {
                continue;
            }
            let mut path = chain.clone();
            path.push(step(at, &rel, next));
            let reason = json!({"kind":"link","seed":seed,"path":path});
            match graph.status(next) {
                Some(Status::Accepted) => {
                    b.require(graph, next, reason);
                    queue.push_back((next, path, seed));
                }
                Some(Status::Proposed) => out.pending_constraints.push((next, reason)),
                Some(Status::Superseded | Status::Rejected | Status::Retired) => {
                    match effective_replacements(graph, next).as_slice() {
                        [only] => {
                            b.require(
                                graph,
                                *only,
                                json!({"kind":"replacement","replaces":next,"via":reason}),
                            );
                            if seen.insert(*only) {
                                queue.push_back((*only, path, seed));
                            }
                        }
                        [] => out.unresolved.push(json!({"gap":Gap::NoEffectiveGuidance.as_str(),"document":graph.summary(next),"via":reason,
                            "detail":"A linked record is no longer effective and has no accepted replacement."})),
                        many => out.unresolved.push(json!({"gap":Gap::MultipleReplacements.as_str(),"document":graph.summary(next),"via":reason,
                            "replacements":many.iter().map(|id| graph.summary(*id)).collect::<Vec<_>>(),
                            "detail":"A linked record has several accepted replacements."})),
                    }
                }
                None => {
                    out.dependencies.push((next, reason));
                    queue.push_back((next, path, seed));
                }
            }
        }
    }
    // 2. Explicit applicability from the keys of the seeds the work names itself, or keys
    // the request names. A seed found only by the request's words lends no keys.
    work.seed_keys = seeds
        .iter()
        .filter(|s| !seeded_by_words(s))
        .flat_map(|s| applies_to(graph, s.id))
        .map(|k| normalize(&k))
        .collect();
    let relevance: BTreeMap<Uuid, f64> = relevant.iter().copied().collect();
    for node in graph.nodes.values() {
        if graph.status(node.id) == Some(Status::Proposed)
            && let Some(reason) = key_match(&applies_to(graph, node.id), &work)
        {
            out.scoped_proposals.push((node.id, reason));
        }
        if graph.status(node.id) != Some(Status::Accepted) || seed_ids.contains(&node.id) {
            continue;
        }
        let keys = applies_to(graph, node.id);
        let kind = kind(graph, node.id);
        if is_term(&kind) {
            // A term applies when the request or a seed names it; its keys alone do not.
            continue;
        }
        let is_method = is_method_like(&kind);
        if let Some(reason) = key_match(&keys, &work) {
            b.require(graph, node.id, reason);
        } else if kind == "method" && keys.is_empty() {
            b.require(graph, node.id, json!({"kind":"general","detail":"Accepted method without applies_to scope applies to all project work."}));
        } else if !is_method
            && !is_scope(&kind)
            && keys.is_empty()
            && let Some(score) = relevance.get(&node.id)
        {
            // Unscoped accepted guidance the request matches is bound conservatively
            // rather than dropped; the reason says it is relevance, not structure. A
            // scope is not such guidance: it is the work order of one delivery and
            // binds only the work it seeds. Every delivery adds one, so scopes bound
            // by shared words grew the required set with each delivery.
            b.require(graph, node.id, json!({"kind":"unscopedRelevant","score":(score * 1000.0).round() / 1000.0,
                "detail":"Accepted guidance without applies_to scope that matches the request text."}));
        } else if is_method && !b.methods.contains_key(&node.id) {
            out.excluded_methods
                .push((node.id, json!({"kind":"scopedElsewhere","appliesTo":keys})));
        }
    }
    let lesson_scores = lesson_relevance(graph, request, &relevance);
    let (lessons, lessons_truncated) = lessons_to_know(graph, &work, &lesson_scores, &b.methods);
    out.lessons = lessons;
    out.lessons_truncated = lessons_truncated;
    out.required = b
        .required_order
        .iter()
        .map(|id| (*id, b.required[id].clone()))
        .collect();
    out.methods = b
        .method_order
        .iter()
        .map(|id| (*id, b.methods[id].clone()))
        .collect();
    out.excluded_methods
        .retain(|(id, _)| !b.methods.contains_key(id));
    out.vocabulary_truncated = b.term_order.len().saturating_sub(VOCABULARY_CAP);
    out.vocabulary = b
        .term_order
        .iter()
        .take(VOCABULARY_CAP)
        .map(|id| (*id, b.terms[id].clone()))
        .collect();
    out
}

/// How closely a reason ties a record to the work, closest first: structure (a seed, a
/// binding link, a key the work's own documents or named terms carry, a method for all work),
/// then a topic key the request merely spells out, then the request's words alone.
fn tie(reason: &Value) -> u8 {
    match reason["kind"].as_str() {
        Some("appliesTo") if reason["matched"] == "request" => 1,
        Some("unscopedRelevant") => 2,
        _ => 0,
    }
}

/// Required records (`(id, reasons)`, decisions and methods together) most relevant first:
/// by their closest reason ([`tie`]), then by how well their words match the request
/// (`scores`), then in selection order. Delivery binds a prefix of this order.
pub fn rank(required: &[(Uuid, &[Value])], scores: &BTreeMap<Uuid, f64>) -> Vec<Uuid> {
    let mut order: Vec<(u8, f64, usize, Uuid)> = required
        .iter()
        .enumerate()
        .map(|(at, (id, reasons))| {
            let tie = reasons.iter().map(tie).min().unwrap_or(0);
            (tie, scores.get(id).copied().unwrap_or(0.0), at, *id)
        })
        .collect();
    order.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| b.1.total_cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    order.into_iter().map(|o| o.3).collect()
}

/// Whether a lesson still applies: not rejected, retired or superseded, and no newer lesson
/// that itself applies names it under `supersedes`. A lesson needs no accept to replace an
/// older one, as it needs none to apply.
pub fn lesson_effective(graph: &Graph, id: Uuid) -> bool {
    lesson_effective_at(graph, id, 0)
}

fn lesson_effective_at(graph: &Graph, id: Uuid, depth: usize) -> bool {
    if matches!(
        graph.status(id),
        Some(Status::Rejected | Status::Superseded | Status::Retired)
    ) {
        return false;
    }
    // A pending version of another lesson (a topic proposal, `lesson_topics`) waits for a
    // person; until then the lesson it revises is the one served.
    if graph.status(id) == Some(Status::Proposed)
        && graph.outgoing(id).any(|e| e.rel == super::okf::REVISES)
    {
        return false;
    }
    depth >= MAX_DEPTH
        || !graph.incoming(id).any(|e| {
            e.rel == "supersedes"
                && e.from != id
                && is_lesson(&kind(graph, e.from))
                && lesson_effective_at(graph, e.from, depth + 1)
        })
}

/// A lesson's word match must stand out among the lessons: at least this many times the
/// score of the lesson at the 90th percentile of all of them for the same request.
pub const LESSON_STANDOUT: f64 = 1.5;
/// The fewest lessons the percentile is taken over; a smaller corpus counts the rest as 0.
const LESSON_FIELD: usize = 50;
/// A word match below this never chooses a lesson (as `context::FLOOR` for other records).
const LESSON_FLOOR: f64 = 1.5;

/// The lessons whose own words match the request, with their scores. Lessons are ranked
/// among lessons, not among every document: a long request (a scope's whole text) matches its
/// scope and decisions far better than any lesson, and a corpus-wide ranking left no lesson
/// over the bar. A lesson counts when its score stands out from the lessons as a whole
/// ([`LESSON_STANDOUT`] times the 90th-percentile lesson, unmatched lessons scoring 0, and a
/// field of at least [`LESSON_FIELD`] so a handful of lessons is not measured against itself): on
/// Foundry's corpus that picked the SQLite lock lesson for the gateway lock threads and the
/// scrolling-pane lessons for a tabs layout thread, and nothing for requests every lesson
/// matched about as weakly. There is no count cap. Without request text (`select`), the
/// corpus-wide `relevance` stands in.
fn lesson_relevance(
    graph: &Graph,
    request: &str,
    relevance: &BTreeMap<Uuid, f64>,
) -> BTreeMap<Uuid, f64> {
    if request.trim().is_empty() {
        return relevance.clone();
    }
    let lessons: BTreeSet<Uuid> = graph
        .nodes
        .keys()
        .copied()
        .filter(|id| is_lesson(&kind(graph, *id)) && lesson_effective(graph, *id))
        .collect();
    let hits: BTreeMap<Uuid, f64> = graph
        .search(request, None, &[], usize::MAX)
        .into_iter()
        .filter(|(id, _)| lessons.contains(id))
        .collect();
    let mut scores: Vec<f64> = lessons
        .iter()
        .map(|id| hits.get(id).copied().unwrap_or(0.0))
        .collect();
    scores.resize(scores.len().max(LESSON_FIELD), 0.0);
    scores.sort_by(f64::total_cmp);
    let Some(p90) = scores.get(scores.len() * 9 / 10) else {
        return BTreeMap::new();
    };
    let bar = (LESSON_STANDOUT * p90).max(LESSON_FLOOR);
    hits.into_iter()
        .filter(|(_, score)| *score >= bar)
        .collect()
}

fn recorded(graph: &Graph, id: Uuid) -> Option<&str> {
    graph.nodes[&id].concept.as_ref()?.recorded.as_deref()
}

/// A topic key carried by at least this many effective lessons is broad (`delivery`, `threads`,
/// `studio`, `local-sessions`). A seed document carrying a broad key does not pull every lesson
/// on that key unless the lesson's own words match the work too (decision 7fa5b838).
pub const BROAD_KEY_LESSONS: usize = 5;
/// Most lessons served up front at session start (2 full + 5 one-liners); runtime hooks inject
/// additional lessons on concrete error and path triggers from `lesson-index.json`.
pub const MAX_SESSION_START_LESSONS: usize = 7;

/// Lessons to know for the work at session start, best first, capped at
/// [`MAX_SESSION_START_LESSONS`], plus how many additional matching lessons were left for
/// runtime trigger lookup (`lessons_truncated`).
/// A lesson matches by a narrow `applies_to` key the work names itself (a key of its scope,
/// thread knowledge, or named term), by a broad key only when the lesson's own words match too,
/// or by the request's words (`relevance`). Key matches come before word matches; within each,
/// the stronger word match first, then the newest `recorded`.
fn lessons_to_know(
    graph: &Graph,
    work: &WorkKeys,
    relevance: &BTreeMap<Uuid, f64>,
    bound: &BTreeMap<Uuid, Vec<Value>>,
) -> (Vec<(Uuid, Value)>, usize) {
    let mut key_counts: BTreeMap<String, usize> = BTreeMap::new();
    for id in graph.nodes.keys() {
        if is_lesson(&kind(graph, *id)) && lesson_effective(graph, *id) {
            let unique: BTreeSet<String> = applies_to(graph, *id)
                .into_iter()
                .map(|k| normalize(&k))
                .collect();
            for key in unique {
                *key_counts.entry(key).or_default() += 1;
            }
        }
    }
    let is_broad = |reason: &Value| {
        reason["key"]
            .as_str()
            .is_some_and(|k| key_counts.get(&normalize(k)).copied().unwrap_or(0) >= BROAD_KEY_LESSONS)
    };
    let mut found: Vec<(u8, Option<&str>, f64, Uuid, Value)> = graph
        .nodes
        .keys()
        .copied()
        .filter(|id| is_lesson(&kind(graph, *id)) && !bound.contains_key(id))
        .filter(|id| lesson_effective(graph, *id))
        .filter_map(|id| {
            let score = relevance.get(&id).copied();
            if let Some(reason) = key_match(&applies_to(graph, id), work)
                // A key the request merely spells out (`threads`, `studio`) or a broad seed key
                // carried by many lessons chooses a lesson only when its own words match too.
                && ((reason["matched"] != "request"
                    && !(reason["matched"] == "seed" && is_broad(&reason)))
                    || score.is_some())
            {
                return Some((0, recorded(graph, id), score.unwrap_or(0.0), id, reason));
            }
            let score = score?;
            Some((
                1,
                recorded(graph, id),
                score,
                id,
                json!({"kind":"relevant","score":(score * 1000.0).round() / 1000.0}),
            ))
        })
        .collect();
    found.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| b.2.total_cmp(&a.2))
            .then_with(|| b.1.is_some().cmp(&a.1.is_some()))
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.3.cmp(&b.3))
    });
    let truncated = found.len().saturating_sub(MAX_SESSION_START_LESSONS);
    (
        found
            .into_iter()
            .take(MAX_SESSION_START_LESSONS)
            .map(|(_, _, _, id, why)| (id, why))
            .collect(),
        truncated,
    )
}
