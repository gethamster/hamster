//! Knowledge graph, backlinks and lexical search derived from one exact published
//! revision. It is a rebuildable cache: nothing here is persisted or authoritative.
use super::okf::{self, Concept, Status};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};
use uuid::Uuid;

pub struct Node {
    pub id: Uuid,
    pub path: String,
    pub content: String,
    pub concept: Option<Concept>,
    pub(super) object: Option<super::ObjectRef>,
    terms: HashMap<String, f64>,
    length: f64,
}

#[derive(Clone)]
pub struct Edge {
    pub from: Uuid,
    pub to: Uuid,
    pub rel: String,
    pub cardinality: Option<okf::Cardinality>,
}

/// The words a note about an unused filter names at most.
const NAMED_WORDS: usize = 20;

fn unused<'a>(
    item: &str,
    kind: &str,
    asked: &[String],
    used: impl Iterator<Item = &'a str>,
    same: fn(&str, &str) -> bool,
) -> Option<String> {
    let used: BTreeSet<&str> = used.collect();
    let known = |word: &String| used.iter().any(|name| same(name, word));
    if asked.is_empty() || asked.iter().any(known) {
        return None;
    }
    let mut note = format!("No {item} here has the {kind} {}.", asked.join(" or "));
    if !used.is_empty() {
        let names: Vec<&str> = used.iter().copied().take(NAMED_WORDS).collect();
        note.push_str(&format!(" In use: {}.", names.join(", ")));
    }
    Some(note)
}

#[derive(Default)]
pub struct Walk {
    pub neighbors: Vec<Value>,
    /// More matching documents existed than the result limit allowed.
    pub limit_reached: bool,
    /// Matching links continue beyond the depth bound.
    pub depth_reached: bool,
}

impl Walk {
    pub fn complete(&self) -> bool {
        !self.limit_reached && !self.depth_reached
    }
}

pub struct Graph {
    pub revision: Uuid,
    pub nodes: BTreeMap<Uuid, Arc<Node>>,
    pub edges: Vec<Edge>,
    /// Targets that resolve to no document at this revision, reported, never guessed.
    pub dangling: Vec<(Uuid, String, String)>,
    by_path: HashMap<String, Uuid>,
    document_frequency: HashMap<String, usize>,
    average_length: f64,
    vocabulary: OnceLock<super::vocabulary::TermIndex>,
    lesson_index: OnceLock<super::lesson_index::LessonIndex>,
}

const STOP: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "for", "from", "in", "is", "it", "of", "on",
    "or", "that", "the", "this", "to", "we", "with", "should", "must", "will", "can", "our",
];

pub fn tokens(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.len() > 1)
        .map(str::to_lowercase)
        .filter(|t| !STOP.contains(&t.as_str()))
        .map(|t| stem(&t))
        .collect()
}

/// A deliberately small suffix stripper so "reviewers" finds "reviewer".
fn stem(word: &str) -> String {
    for suffix in ["ing", "ers", "ies", "es", "ed", "s"] {
        if word.len() > suffix.len() + 3
            && let Some(root) = word.strip_suffix(suffix)
        {
            return if suffix == "ies" {
                format!("{root}y")
            } else {
                root.to_owned()
            };
        }
    }
    word.to_owned()
}

/// An ATX heading line: one to six `#` and then a space, a tab or nothing.
fn is_heading(line: &str) -> bool {
    let line = line.trim_start();
    let rest = line.trim_start_matches('#');
    (1..=6).contains(&(line.len() - rest.len()))
        && (rest.is_empty() || rest.starts_with([' ', '\t']))
}

/// The line without a leading `- `, `* `, `+ `, `1. ` or `1) ` list marker.
fn without_list_marker(line: &str) -> &str {
    let line = line.trim_start();
    let digits = line.len() - line.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let rest = if digits > 0 {
        line[digits..].strip_prefix(['.', ')'])
    } else {
        line.strip_prefix(['-', '*', '+'])
    };
    rest.filter(|r| r.starts_with([' ', '\t']))
        .map_or(line, str::trim_start)
}

impl Node {
    pub(super) fn index(
        id: Uuid,
        path: String,
        content: String,
        object: Option<super::ObjectRef>,
    ) -> Self {
        // An older kit lesson note reads as a lesson (`okf::effective_kind`).
        let concept = okf::parse(&content).ok().map(|mut c| {
            c.kind = okf::effective_kind(&path, &c.kind);
            c
        });
        let mut terms: HashMap<String, f64> = HashMap::new();
        let mut length = 0.0;
        let mut add = |text: &str, weight: f64| {
            for t in tokens(text) {
                *terms.entry(t).or_default() += weight;
                length += 1.0;
            }
        };
        add(&path.replace(['/', '-', '_'], " "), 1.0);
        if let Some(c) = &concept {
            add(&c.title, 3.0);
            add(&c.kind, 1.0);
            add(&c.applies_to.join(" "), 3.0);
            add(c.rationale.as_deref().unwrap_or(""), 1.0);
            add(&c.body, 1.0);
            // A term is found by any name it answers to as readily as by its title.
            if let Some(term) = &c.term {
                for name in term
                    .aliases
                    .iter()
                    .chain(term.avoid.iter().map(|a| &a.name))
                {
                    add(name, 3.0);
                }
                add(&term.definition, 1.0);
            }
        } else {
            add(&content, 1.0);
        }
        Self {
            id,
            path,
            content,
            concept,
            object,
            terms,
            length,
        }
    }
}

impl Graph {
    pub fn build(revision: Uuid, files: Vec<(Uuid, String, String)>) -> Self {
        Self::from_nodes(
            revision,
            files
                .into_iter()
                .map(|(id, path, content)| Arc::new(Node::index(id, path, content, None))),
        )
    }

    /// Links and ranking statistics describe this entire revision even when some
    /// immutable documents were already indexed for its parent.
    pub(super) fn from_nodes(revision: Uuid, indexed: impl IntoIterator<Item = Arc<Node>>) -> Self {
        let mut nodes = BTreeMap::new();
        let mut by_path = HashMap::new();
        let mut document_frequency: HashMap<String, usize> = HashMap::new();
        let mut total = 0.0;
        for node in indexed {
            let id = node.id;
            for t in node.terms.keys() {
                *document_frequency.entry(t.clone()).or_default() += 1;
            }
            by_path.insert(node.path.clone(), id);
            total += node.length;
            nodes.insert(id, node);
        }
        let mut edges = Vec::new();
        let mut dangling = Vec::new();
        for node in nodes.values() {
            resolve_node_links(node, &nodes, &by_path, &mut edges, &mut dangling);
        }
        let average_length = if nodes.is_empty() {
            1.0
        } else {
            (total / nodes.len() as f64).max(1.0)
        };
        Self {
            revision,
            nodes,
            edges,
            dangling,
            by_path,
            document_frequency,
            average_length,
            vocabulary: OnceLock::new(),
            lesson_index: OnceLock::new(),
        }
    }

    /// Derives an exact visibility-filtered subgraph from an already-built immutable graph
    /// without re-parsing OKF frontmatter or re-tokenizing document text. The resulting
    /// nodes, edges, dangling targets, BM25 statistics and lazy vocabulary index match
    /// `Graph::build` over only the `visible` documents.
    pub fn filtered(&self, visible: &BTreeSet<Uuid>) -> Self {
        let mut nodes = BTreeMap::new();
        let mut total = 0.0;
        let mut excluded: Vec<&Arc<Node>> = Vec::new();
        for (id, node) in &self.nodes {
            if visible.contains(id) {
                total += node.length;
                nodes.insert(*id, Arc::clone(node));
            } else {
                excluded.push(node);
            }
        }
        let by_path: HashMap<String, Uuid> = self
            .by_path
            .iter()
            .filter(|(_, id)| visible.contains(id))
            .map(|(path, id)| (path.clone(), *id))
            .collect();
        let document_frequency = if excluded.len() < nodes.len() {
            let mut df = self.document_frequency.clone();
            for node in &excluded {
                for term in node.terms.keys() {
                    if let Some(count) = df.get_mut(term) {
                        if *count <= 1 {
                            df.remove(term);
                        } else {
                            *count -= 1;
                        }
                    }
                }
            }
            df
        } else {
            let mut df: HashMap<String, usize> = HashMap::new();
            for node in nodes.values() {
                for term in node.terms.keys() {
                    *df.entry(term.clone()).or_default() += 1;
                }
            }
            df
        };
        // Any visible node that linked to an excluded document must re-resolve its links so
        // restricted targets either fall back to a visible target or become unresolved, matching
        // `Graph::build` without leaking restricted documents.
        let affected: BTreeSet<Uuid> = self
            .edges
            .iter()
            .filter(|e| visible.contains(&e.from) && !visible.contains(&e.to))
            .map(|e| e.from)
            .collect();
        let (edges, dangling) = if affected.is_empty() {
            (
                self.edges
                    .iter()
                    .filter(|e| visible.contains(&e.from) && visible.contains(&e.to))
                    .cloned()
                    .collect(),
                self.dangling
                    .iter()
                    .filter(|d| visible.contains(&d.0))
                    .cloned()
                    .collect(),
            )
        } else {
            let mut edges = Vec::with_capacity(self.edges.len());
            let mut dangling = Vec::with_capacity(self.dangling.len());
            let mut edge_idx = 0;
            let mut dangling_idx = 0;
            for node in nodes.values() {
                while edge_idx < self.edges.len() && self.edges[edge_idx].from < node.id {
                    edge_idx += 1;
                }
                while dangling_idx < self.dangling.len() && self.dangling[dangling_idx].0 < node.id
                {
                    dangling_idx += 1;
                }
                if affected.contains(&node.id) {
                    resolve_node_links(node, &nodes, &by_path, &mut edges, &mut dangling);
                    while edge_idx < self.edges.len() && self.edges[edge_idx].from == node.id {
                        edge_idx += 1;
                    }
                    while dangling_idx < self.dangling.len()
                        && self.dangling[dangling_idx].0 == node.id
                    {
                        dangling_idx += 1;
                    }
                } else {
                    while edge_idx < self.edges.len() && self.edges[edge_idx].from == node.id {
                        edges.push(self.edges[edge_idx].clone());
                        edge_idx += 1;
                    }
                    while dangling_idx < self.dangling.len()
                        && self.dangling[dangling_idx].0 == node.id
                    {
                        dangling.push(self.dangling[dangling_idx].clone());
                        dangling_idx += 1;
                    }
                }
            }
            (edges, dangling)
        };
        let average_length = if nodes.is_empty() {
            1.0
        } else {
            (total / nodes.len() as f64).max(1.0)
        };
        Self {
            revision: self.revision,
            nodes,
            edges,
            dangling,
            by_path,
            document_frequency,
            average_length,
            vocabulary: OnceLock::new(),
            lesson_index: OnceLock::new(),
        }
    }

    /// The revision's term index, built on first use.
    pub fn vocabulary(&self) -> &super::vocabulary::TermIndex {
        self.vocabulary
            .get_or_init(|| super::vocabulary::TermIndex::build(self))
    }

    /// The revision's compact lesson trigger index, built once per revision on first use.
    pub fn lesson_index(&self) -> &super::lesson_index::LessonIndex {
        self.lesson_index
            .get_or_init(|| super::lesson_index::LessonIndex::build(self))
    }

    pub fn status(&self, id: Uuid) -> Option<Status> {
        self.nodes.get(&id).and_then(|n| n.concept.as_ref()?.status)
    }

    /// Ordinary searches omit archived records before ranking. History remains explicitly searchable.
    pub fn search_current(
        &self,
        query: &str,
        standing: Option<&str>,
        types: &[String],
        limit: usize,
    ) -> Vec<(Uuid, f64)> {
        self.search(query, Some(standing.unwrap_or("current")), types, limit)
    }

    /// BM25 over title, applicability, type, rationale and body, over documents of one of
    /// `types` (any type when empty, ignoring case) before ranking and the limit.
    pub fn search(
        &self,
        query: &str,
        standing: Option<&str>,
        types: &[String],
        limit: usize,
    ) -> Vec<(Uuid, f64)> {
        let query: BTreeSet<String> = tokens(query).into_iter().collect();
        let n = self.nodes.len() as f64;
        let mut scored: Vec<(Uuid, f64)> = self
            .nodes
            .values()
            .filter(|node| match standing {
                Some("current") => self.standing(node.id) != "historical",
                Some(s) => self.standing(node.id) == s,
                None => true,
            })
            .filter(|node| {
                types.is_empty()
                    || node
                        .concept
                        .as_ref()
                        .is_some_and(|c| types.iter().any(|t| t.eq_ignore_ascii_case(&c.kind)))
            })
            .filter_map(|node| {
                let score: f64 = query
                    .iter()
                    .filter_map(|t| {
                        let tf = *node.terms.get(t)?;
                        let df = *self.document_frequency.get(t)? as f64;
                        let idf = ((n - df + 0.5) / (df + 0.5) + 1.0).ln();
                        let norm = 1.2 * (0.25 + 0.75 * node.length / self.average_length);
                        Some(idf * tf * 2.2 / (tf + norm))
                    })
                    .sum();
                (score > 0.0).then_some((node.id, score))
            })
            .collect();
        scored.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        scored.truncate(limit);
        scored
    }

    /// Whether a listing keeps this document: one of `types` (any when empty, ignoring case)
    /// at `standing` (any when `None`), or, with `proposed`, any proposed document whatever its
    /// type, since proposals use the team's own types.
    pub fn lists(
        &self,
        id: Uuid,
        types: &[String],
        standing: Option<&str>,
        proposed: bool,
    ) -> bool {
        let typed = types.is_empty()
            || self
                .nodes
                .get(&id)
                .and_then(|n| n.concept.as_ref())
                .is_some_and(|c| types.iter().any(|t| t.eq_ignore_ascii_case(&c.kind)));
        let standing_matches = standing.is_none_or(|s| self.standing(id) == s);
        (typed && standing_matches) || (proposed && self.standing(id) == "proposed")
    }

    /// Whether this document's path starts with `prefix` (every document when `None`).
    pub fn under(&self, id: Uuid, prefix: Option<&str>) -> bool {
        prefix.is_none_or(|p| self.nodes.get(&id).is_some_and(|n| n.path.starts_with(p)))
    }

    pub fn standing(&self, id: Uuid) -> &'static str {
        okf::standing(self.status(id))
    }

    /// Resolve the recorded successor only within the reader's graph at this revision.
    pub fn successor(&self, mut id: Uuid) -> Option<Uuid> {
        let mut seen = BTreeSet::new();
        while self.status(id) == Some(Status::Superseded) {
            if !seen.insert(id) {
                return None;
            }
            let (metadata, _) = okf::split(&self.nodes.get(&id)?.content).ok()?;
            id = metadata
                .get(okf::EXTENSION)?
                .get("superseded_by")?
                .as_str()?
                .parse()
                .ok()?;
        }
        (self.nodes.contains_key(&id)
            && !seen.is_empty()
            && matches!(self.standing(id), "accepted" | "reference"))
        .then_some(id)
    }

    pub fn outgoing(&self, id: Uuid) -> impl Iterator<Item = &Edge> {
        self.edges.iter().filter(move |e| e.from == id)
    }

    pub fn incoming(&self, id: Uuid) -> impl Iterator<Item = &Edge> {
        self.edges.iter().filter(move |e| e.to == id)
    }

    /// Says so when no document has any of these `types`: an empty list alone reads as "none
    /// match", when the word is not one this project uses.
    pub fn unused_types(&self, types: &[String]) -> Option<String> {
        let kinds = self.nodes.values().filter_map(|n| n.concept.as_ref());
        let kinds = kinds.map(|c| c.kind.as_str());
        // Types are compared ignoring case (`lists`), relations as written (`traverse`).
        unused("document", "type", types, kinds, |a, b| {
            a.eq_ignore_ascii_case(b)
        })
    }

    /// The same for the relations of links.
    pub fn unused_relations(&self, rels: &[String]) -> Option<String> {
        let used = self.edges.iter().map(|e| e.rel.as_str());
        unused("link", "relation", rels, used, |a, b| a == b)
    }

    /// Bounded breadth-first traversal; returns (node, depth, via edge) in visit
    /// order and whether the walk reached every matching document. A walk cut short
    /// by the result limit or the depth bound says so; it is never an exhaustive
    /// closure unless `complete` is true.
    pub fn traverse(
        &self,
        start: Uuid,
        depth: usize,
        rels: &[String],
        direction: &str,
        limit: usize,
    ) -> Walk {
        let mut seen = BTreeSet::from([start]);
        let mut queue = VecDeque::from([(start, 0)]);
        let mut walk = Walk::default();
        let next = |at: Uuid| {
            let forward = matches!(direction, "out" | "both")
                .then(|| self.outgoing(at).map(|e| (e, e.to, "out")))
                .into_iter()
                .flatten();
            let backward = matches!(direction, "in" | "both")
                .then(|| self.incoming(at).map(|e| (e, e.from, "in")))
                .into_iter()
                .flatten();
            forward
                .chain(backward)
                .filter(|(edge, _, _)| rels.is_empty() || rels.contains(&edge.rel))
        };
        while let Some((at, d)) = queue.pop_front() {
            if d >= depth {
                if next(at).any(|(_, n, _)| !seen.contains(&n)) {
                    walk.depth_reached = true;
                }
                continue;
            }
            for (edge, to, way) in next(at) {
                if !seen.insert(to) {
                    continue;
                }
                if walk.neighbors.len() >= limit {
                    walk.limit_reached = true;
                    return walk;
                }
                walk.neighbors.push(json!({"depth":d + 1,"from":at,"rel":edge.rel,"direction":way,"document":self.summary(to)}));
                queue.push_back((to, d + 1));
            }
        }
        walk
    }

    pub fn summary(&self, id: Uuid) -> Value {
        let Some(node) = self.nodes.get(&id) else {
            return Value::Null;
        };
        let c = node.concept.as_ref();
        let mut summary = json!({
            "id": id,
            "path": node.path,
            "revision": self.revision,
            "type": c.map(|c| c.kind.as_str()),
            "title": c.map(|c| c.title.as_str()),
            "status": c.and_then(|c| c.status).map(Status::as_str),
            "standing": self.standing(id),
            "appliesTo": c.map(|c| c.applies_to.clone()).unwrap_or_default(),
            "deciders": c.map(|c| c.deciders.clone()).unwrap_or_default(),
        });
        if let Some(term) = c.and_then(|c| c.term.as_ref()) {
            summary["term"] = term_json(term);
            summary["term"]["relations"] = self.relations(term);
        }
        if let Some(warning) = self.link_warning(id) {
            summary["linkWarning"] = json!(warning);
        }
        summary
    }

    /// The links of a proposal that open no document this reader can see, as one sentence to
    /// show beside Accept. It never stops the decision.
    pub fn link_warning(&self, id: Uuid) -> Option<String> {
        if self.standing(id) != "proposed" {
            return None;
        }
        let targets: BTreeSet<&str> = self
            .dangling
            .iter()
            // Nobody looked at an address outside Hamster, so it is not called broken.
            .filter(|d| d.0 == id && !d.2.contains("://"))
            .map(|d| d.2.as_str())
            .collect();
        let count = targets.len();
        let shown: Vec<&str> = targets.into_iter().take(3).collect();
        let more = count - shown.len();
        let says = match count {
            0 => return None,
            1 => "1 link in this document does not open".to_owned(),
            _ => format!("{count} links in this document do not open"),
        };
        let more = if more == 0 {
            String::new()
        } else {
            format!(" and {more} more")
        };
        Some(format!("{says}: {}{more}.", shown.join(", ")))
    }

    /// A term's relations as readers see them: each other term of this project by its
    /// preferred name, skipping any that is no longer current; a term of another project by
    /// its ids only. Never binding.
    pub fn relations(&self, term: &okf::TermSpec) -> Value {
        let index = self.vocabulary();
        Value::Array(
            term.relations
                .iter()
                .filter_map(|r| match r.project {
                    None => index.entries.get(&r.term).map(|e| {
                        json!({"rel":r.rel.as_str(),"says":r.rel.phrase(),"termId":r.term,"preferred":e.spec.preferred})
                    }),
                    Some(project) => Some(
                        json!({"rel":r.rel.as_str(),"says":r.rel.phrase(),"termId":r.term,"project":project}),
                    ),
                })
                .collect(),
        )
    }

    /// A document's own rationale: why it holds, as written in its front matter.
    pub fn rationale(&self, id: Uuid) -> Option<&str> {
        self.nodes
            .get(&id)
            .and_then(|n| n.concept.as_ref())
            .and_then(|c| c.rationale.as_deref())
    }

    /// The line shown under a document's title: its first line of prose, or with a query the
    /// first prose line that matches it. A heading only names a section or repeats the title,
    /// so a query that matches only a heading gives the prose under that heading. A leading
    /// list marker is dropped.
    pub fn snippet(&self, id: Uuid, query: &str) -> String {
        let Some(node) = self.nodes.get(&id) else {
            return String::new();
        };
        let body = node
            .concept
            .as_ref()
            .map_or(node.content.as_str(), |c| c.body.as_str());
        let lines: Vec<&str> = body.lines().collect();
        let prose = |line: &str| !line.trim().is_empty() && !is_heading(line);
        let wanted: BTreeSet<String> = tokens(query).into_iter().collect();
        let matches = |line: &str| tokens(line).iter().any(|t| wanted.contains(t));
        let line = lines
            .iter()
            .copied()
            .find(|l| prose(l) && matches(l))
            .or_else(|| {
                let heading = lines.iter().position(|l| matches(l))?;
                lines[heading..].iter().copied().find(|l| prose(l))
            })
            .or_else(|| lines.iter().copied().find(|l| prose(l)))
            .unwrap_or("");
        without_list_marker(line).chars().take(240).collect()
    }

    pub fn links(&self, id: Uuid) -> Value {
        json!({
            "outgoing": self.outgoing(id).map(|e| json!({"rel":e.rel,"cardinality":e.cardinality.map(okf::Cardinality::as_str),"document":self.summary(e.to)})).collect::<Vec<_>>(),
            "backlinks": self.incoming(id).map(|e| json!({"rel":e.rel,"document":self.summary(e.from)})).collect::<Vec<_>>(),
            "unresolved": self.dangling.iter().filter(|d| d.0 == id).map(|d| json!({"rel":d.1,"target":d.2})).collect::<Vec<_>>(),
        })
    }
}

/// A term's names and meaning as readers see them.
pub fn term_json(term: &okf::TermSpec) -> Value {
    json!({
        "origin": term.origin.as_str(),
        "preferred": term.preferred,
        "aliases": term.aliases,
        "avoid": term.avoid.iter().map(|a| json!({"name":a.name,"reason":a.reason})).collect::<Vec<_>>(),
        "definition": term.definition,
        "identity": term.identity,
        "states": term.states,
        "represents": term.represents,
        "relations": term.relations,
        "instruction": term.instruction,
    })
}

fn resolve_node_links(
    node: &Node,
    nodes: &BTreeMap<Uuid, Arc<Node>>,
    by_path: &HashMap<String, Uuid>,
    edges: &mut Vec<Edge>,
    dangling: &mut Vec<(Uuid, String, String)>,
) {
    for link in node.concept.iter().flat_map(|c| &c.links) {
        let to = okf::target_id(&link.target)
            .filter(|id| nodes.contains_key(id))
            .or_else(|| {
                okf::link_paths(&node.path, &link.target).find_map(|p| by_path.get(&p).copied())
            });
        match to {
            // One relation to one document is one edge: a body link to a document the
            // front matter already `references` adds nothing, and the first link (with
            // its cardinality) stands. A body link to a document named under another
            // relation is still its own `references` edge.
            Some(to)
                if to == node.id
                    || edges
                        .iter()
                        .rev()
                        .take_while(|e: &&Edge| e.from == node.id)
                        .any(|e: &Edge| e.to == to && e.rel == link.rel) => {}
            Some(to) => edges.push(Edge {
                from: node.id,
                to,
                rel: link.rel.clone(),
                cardinality: link.cardinality,
            }),
            None => dangling.push((node.id, link.rel.clone(), link.target.clone())),
        }
    }
}

type Cache = Mutex<VecDeque<((Uuid, Uuid, String), Arc<Graph>)>>;
static CACHE: OnceLock<Cache> = OnceLock::new();
const CACHE_CAPACITY: usize = 256;

type InFlightKey = (Uuid, Uuid, String);
type InFlight = Mutex<HashMap<InFlightKey, std::sync::Weak<tokio::sync::OnceCell<Arc<Graph>>>>>;
static IN_FLIGHT: OnceLock<InFlight> = OnceLock::new();

struct InFlightCleanup {
    key: InFlightKey,
    weak: std::sync::Weak<tokio::sync::OnceCell<Arc<Graph>>>,
}

impl Drop for InFlightCleanup {
    fn drop(&mut self) {
        if let Ok(mut map) = IN_FLIGHT.get_or_init(Default::default).lock()
            && map
                .get(&self.key)
                .is_some_and(|existing| existing.ptr_eq(&self.weak) && existing.strong_count() == 0)
        {
            map.remove(&self.key);
        }
    }
}

type FilteredCache = Mutex<VecDeque<((Uuid, Uuid, String, Vec<Uuid>), Arc<Graph>)>>;
static FILTERED_CACHE: OnceLock<FilteredCache> = OnceLock::new();
const FILTERED_CACHE_CAPACITY: usize = 32;

/// Immutable graphs belong to an exact project revision in one object store.
pub fn cached_graph(project: Uuid, revision: Uuid, storage: &str) -> Option<Arc<Graph>> {
    CACHE
        .get_or_init(Default::default)
        .lock()
        .ok()
        .and_then(|mut cache| {
            let pos = cache
                .iter()
                .position(|((p, r, s), _)| *p == project && *r == revision && s == storage)?;
            let entry = cache.remove(pos)?;
            let graph = entry.1.clone();
            cache.push_front(entry);
            Some(graph)
        })
}

/// Retains up to [`CACHE_CAPACITY`] immutable revisions. Caller-specific permissions are never cached.
#[cfg(test)]
pub fn cached(
    project: Uuid,
    revision: Uuid,
    storage: &str,
    build: impl FnOnce() -> Graph,
) -> Arc<Graph> {
    if let Some(hit) = cached_graph(project, revision, storage) {
        return hit;
    }
    let graph = Arc::new(build());
    if let Ok(mut cache) = CACHE.get_or_init(Default::default).lock() {
        if let Some(pos) = cache
            .iter()
            .position(|((p, r, s), _)| *p == project && *r == revision && s == storage)
        {
            cache.remove(pos);
        }
        cache.push_front(((project, revision, storage.to_owned()), graph.clone()));
        cache.truncate(CACHE_CAPACITY);
    }
    graph
}

/// Returns a cached immutable graph or deduplicates concurrent cold builds per
/// `(project, revision, storage)` so parallel cross-project searches do not build the same
/// revision twice.
pub async fn get_or_build<F, Fut>(
    project: Uuid,
    revision: Uuid,
    storage: &str,
    build: F,
) -> crate::error::AppResult<Arc<Graph>>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = crate::error::AppResult<Graph>>,
{
    if let Some(hit) = cached_graph(project, revision, storage) {
        return Ok(hit);
    }
    let key = (project, revision, storage.to_owned());
    // Declare `_cleanup` before `cell` so `cell` drops first on normal return, cancellation, or
    // panic, allowing `InFlightCleanup::drop` to observe `strong_count() == 0` and evict `key`.
    let _cleanup;
    let cell = {
        let mut map = IN_FLIGHT
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let cell = if let Some(existing) = map.get(&key).and_then(std::sync::Weak::upgrade) {
            existing
        } else {
            let created = Arc::new(tokio::sync::OnceCell::new());
            map.insert(key.clone(), Arc::downgrade(&created));
            created
        };
        _cleanup = InFlightCleanup {
            key: key.clone(),
            weak: Arc::downgrade(&cell),
        };
        cell
    };
    cell.get_or_try_init(|| async {
        if let Some(hit) = cached_graph(project, revision, storage) {
            return Ok(hit);
        }
        let graph = Arc::new(build().await?);
        if let Ok(mut cache) = CACHE.get_or_init(Default::default).lock() {
            if let Some(pos) = cache
                .iter()
                .position(|((p, r, s), _)| *p == project && *r == revision && s == storage)
            {
                cache.remove(pos);
            }
            cache.push_front((key.clone(), graph.clone()));
            cache.truncate(CACHE_CAPACITY);
        }
        Ok(graph)
    })
    .await
    .cloned()
}

/// Derives or reuses an immutable filtered subgraph for an exact `(project, revision, storage,
/// excluded_ids)` tuple. Live per-request authorization always runs before calling this;
/// permissions are never cached, only the pure subgraph for the already-authorized visible set.
pub fn cached_filtered(
    project: Uuid,
    revision: Uuid,
    storage: &str,
    full: &Graph,
    visible: &BTreeSet<Uuid>,
) -> Arc<Graph> {
    let excluded: Vec<Uuid> = full
        .nodes
        .keys()
        .filter(|id| !visible.contains(id))
        .copied()
        .collect();
    let cache = FILTERED_CACHE.get_or_init(Default::default);
    if let Some(hit) = cache.lock().ok().and_then(|mut cache| {
        let pos = cache.iter().position(|((p, r, s, ex), _)| {
            *p == project && *r == revision && s == storage && *ex == excluded
        })?;
        let entry = cache.remove(pos)?;
        let graph = entry.1.clone();
        cache.push_front(entry);
        Some(graph)
    }) {
        return hit;
    }
    let graph = Arc::new(full.filtered(visible));
    if let Ok(mut cache) = cache.lock() {
        cache.push_front((
            (project, revision, storage.to_owned(), excluded),
            graph.clone(),
        ));
        cache.truncate(FILTERED_CACHE_CAPACITY);
    }
    graph
}

#[cfg(test)]
mod cache_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn get_or_build_deduplicates_concurrent_cold_builds() {
        let project = Uuid::new_v4();
        let revision = Uuid::new_v4();
        let storage = format!("single-flight-test-{project}");
        let builds = Arc::new(AtomicUsize::new(0));

        let mut handles = Vec::new();
        for _ in 0..8 {
            let storage = storage.clone();
            let builds = builds.clone();
            handles.push(tokio::spawn(async move {
                get_or_build(project, revision, &storage, || async move {
                    builds.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                    Ok(Graph::build(revision, Vec::new()))
                })
                .await
            }));
        }

        let mut first = None;
        for handle in handles {
            let graph = handle.await.unwrap().unwrap();
            if let Some(ref existing) = first {
                assert!(Arc::ptr_eq(existing, &graph));
            } else {
                first = Some(graph);
            }
        }
        assert_eq!(builds.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn get_or_build_cleans_in_flight_on_timeout_cancellation() {
        let project = Uuid::new_v4();
        let revision = Uuid::new_v4();
        let storage = format!("cancel-test-{project}");
        let key = (project, revision, storage.clone());

        let timed_out = tokio::time::timeout(
            std::time::Duration::from_millis(20),
            get_or_build(project, revision, &storage, || async move {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                Ok(Graph::build(revision, Vec::new()))
            }),
        )
        .await;
        assert!(timed_out.is_err(), "slow build must time out");

        let leaked = {
            let map = IN_FLIGHT
                .get_or_init(Default::default)
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            map.contains_key(&key)
        };
        assert!(!leaked, "IN_FLIGHT must evict cancelled key via Drop guard");

        // A subsequent build for the same key succeeds and also leaves IN_FLIGHT clean.
        let built = get_or_build(project, revision, &storage, || async move {
            Ok(Graph::build(revision, Vec::new()))
        })
        .await
        .expect("retry after timeout succeeds");
        assert_eq!(built.revision, revision);
        let remaining = {
            let map = IN_FLIGHT
                .get_or_init(Default::default)
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            map.contains_key(&key)
        };
        assert!(!remaining);
    }
}
