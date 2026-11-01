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
use super::graph::Graph;
use super::okf::{Status, is_method_like};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use uuid::Uuid;

/// Seed → target relations that impose the target on the work.
pub const BINDING: &[&str] = &["constrained_by", "depends_on"];
/// Target → seed relations with the same meaning, authored from the constraint side.
pub const INVERSE_BINDING: &[&str] = &["constrains"];
/// Constraint chains deeper than this are reported as incomplete, never cut silently.
pub const MAX_DEPTH: usize = 4;
/// Above this many required records the work is too broad to bind; it must be split
/// or re-scoped before delegation. Every record is still listed.
pub const MAX_REQUIRED: usize = 64;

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
    /// More than `MAX_REQUIRED` records are required.
    RequiredOverflow,
}

impl Gap {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MissingOrUnreadable => "missing_or_unreadable",
            Self::NoEffectiveGuidance => "no_effective_guidance",
            Self::MultipleReplacements => "multiple_replacements",
            Self::TraversalIncomplete => "traversal_incomplete",
            Self::RequiredOverflow => "required_overflow",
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
    /// Gaps that prevent a complete binding.
    pub unresolved: Vec<Value>,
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

/// The explicit applicability match for a record's keys, if any: a key shared with
/// the work's seed documents, or a key whose every token appears in the request.
fn key_match(
    keys: &[String],
    work_keys: &BTreeSet<String>,
    request_terms: &BTreeSet<String>,
) -> Option<Value> {
    keys.iter().find_map(|key| {
        if work_keys.contains(&normalize(key)) {
            return Some(json!({"kind":"appliesTo","key":key,"matched":"seed"}));
        }
        let tokens = super::graph::tokens(key);
        (!tokens.is_empty() && tokens.iter().all(|t| request_terms.contains(t)))
            .then(|| json!({"kind":"appliesTo","key":key,"matched":"request"}))
    })
}

/// Accepted records that replace `id` through `supersedes`, following superseded
/// intermediates. Bounded by `MAX_DEPTH`.
fn effective_replacements(graph: &Graph, id: Uuid) -> Vec<Uuid> {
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

struct Builder {
    required: BTreeMap<Uuid, Vec<Value>>,
    required_order: Vec<Uuid>,
    methods: BTreeMap<Uuid, Vec<Value>>,
    method_order: Vec<Uuid>,
}

impl Builder {
    fn require(&mut self, graph: &Graph, id: Uuid, reason: Value) {
        let (map, order) = if is_method_like(&kind(graph, id)) {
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

/// Selects required guidance for work starting at `seeds`.
pub fn select(
    graph: &Graph,
    seeds: &[Seed],
    request_terms: &BTreeSet<String>,
    relevant: &[(Uuid, f64)],
) -> Selection {
    let mut out = Selection::default();
    let mut b = Builder {
        required: BTreeMap::new(),
        required_order: Vec::new(),
        methods: BTreeMap::new(),
        method_order: Vec::new(),
    };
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
    // 2. Explicit applicability from the seeds' keys or keys the request names.
    let work_keys: BTreeSet<String> = seeds
        .iter()
        .flat_map(|s| applies_to(graph, s.id))
        .map(|k| normalize(&k))
        .collect();
    let relevance: BTreeMap<Uuid, f64> = relevant.iter().copied().collect();
    for node in graph.nodes.values() {
        if graph.status(node.id) != Some(Status::Accepted) || seed_ids.contains(&node.id) {
            continue;
        }
        let keys = applies_to(graph, node.id);
        let kind = kind(graph, node.id);
        let is_method = is_method_like(&kind);
        if let Some(reason) = key_match(&keys, &work_keys, request_terms) {
            b.require(graph, node.id, reason);
        } else if kind == "method" && keys.is_empty() {
            b.require(graph, node.id, json!({"kind":"general","detail":"Accepted method without applies_to scope applies to all project work."}));
        } else if !is_method
            && keys.is_empty()
            && let Some(score) = relevance.get(&node.id)
        {
            // Unscoped accepted guidance the request matches is bound conservatively
            // rather than dropped; the reason says it is relevance, not structure.
            b.require(graph, node.id, json!({"kind":"unscopedRelevant","score":(score * 1000.0).round() / 1000.0,
                "detail":"Accepted guidance without applies_to scope that matches the request text."}));
        } else if is_method && !b.methods.contains_key(&node.id) {
            out.excluded_methods
                .push((node.id, json!({"kind":"scopedElsewhere","appliesTo":keys})));
        }
    }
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
    let count = out.required.len() + out.methods.len();
    if count > MAX_REQUIRED {
        out.unresolved.push(json!({"gap":Gap::RequiredOverflow.as_str(),"required":count,"limit":MAX_REQUIRED,
            "detail":"The work requires more guidance than one delegation can bind; split or narrow the scope."}));
    }
    out
}
