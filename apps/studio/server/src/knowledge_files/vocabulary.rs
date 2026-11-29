//! The project's vocabulary as an index over term documents: which phrases name which
//! term, found as whole phrases in free text, and how much of a request it covers.
//! Derived from one exact published revision like the graph; never stored.
use super::graph::{Graph, tokens};
use super::okf::{Status, TermSpec};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// A normalized phrase: stemmed lowercase tokens joined by one space, so "Release
/// Cohorts" and "release-cohort" are the same phrase.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct Phrase(String);

impl Phrase {
    pub fn of(text: &str) -> Option<Self> {
        let joined = tokens(text).join(" ");
        (!joined.is_empty()).then_some(Self(joined))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
    fn len(&self) -> usize {
        self.0.split(' ').count()
    }
}

/// How a phrase names a term.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Via {
    Preferred,
    Alias,
    Avoided,
}

/// One term a phrase names, and how.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Matched {
    pub phrase: String,
    pub term: Uuid,
    pub preferred: String,
    pub via: Via,
}

/// One whole-phrase occurrence in scanned text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub phrase: Phrase,
    pub terms: Vec<(Uuid, Via)>,
}

/// Deterministic answer to "does our vocabulary cover these phrases?".
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Coverage {
    /// Phrases that name exactly one accepted term by its preferred name or an alias.
    pub matched: Vec<Matched>,
    /// Phrases that are an avoided name of an accepted term: use its preferred name.
    pub avoided: Vec<Matched>,
    /// Phrases that name more than one accepted term: ask what is meant.
    pub ambiguous: Vec<(String, Vec<Uuid>)>,
    /// Phrases named only by proposed terms: context, never binding.
    pub proposed: Vec<Matched>,
    /// Phrases no term names.
    pub uncovered: Vec<String>,
}

impl Coverage {
    /// Share of the phrases an accepted term resolves without ambiguity.
    pub fn ratio(&self) -> f64 {
        let resolved = self.matched.len() + self.avoided.len();
        let total = resolved + self.ambiguous.len() + self.proposed.len() + self.uncovered.len();
        if total == 0 {
            1.0
        } else {
            resolved as f64 / total as f64
        }
    }
}

/// One term as the index holds it.
#[derive(Clone, Debug)]
pub struct Entry {
    pub id: Uuid,
    pub path: String,
    pub status: Option<Status>,
    pub spec: TermSpec,
}

impl Entry {
    pub fn accepted(&self) -> bool {
        self.status == Some(Status::Accepted)
    }
}

#[derive(Default)]
pub struct TermIndex {
    pub entries: BTreeMap<Uuid, Entry>,
    by_phrase: BTreeMap<Phrase, Vec<(Uuid, Via)>>,
    /// Longest phrase in tokens; bounds the window `scan` tries.
    max_len: usize,
}

impl TermIndex {
    /// Accepted and proposed terms of one revision; historical terms name nothing.
    pub fn build(graph: &Graph) -> Self {
        let mut index = Self::default();
        for node in graph.nodes.values() {
            let Some(concept) = &node.concept else {
                continue;
            };
            let Some(spec) = &concept.term else { continue };
            if !matches!(
                concept.status,
                None | Some(Status::Accepted | Status::Proposed)
            ) {
                continue;
            }
            index.insert(Entry {
                id: node.id,
                path: node.path.clone(),
                status: concept.status,
                spec: spec.clone(),
            });
        }
        index
    }

    fn insert(&mut self, entry: Entry) {
        let named = std::iter::once((entry.spec.preferred.as_str(), Via::Preferred))
            .chain(entry.spec.aliases.iter().map(|a| (a.as_str(), Via::Alias)))
            .chain(
                entry
                    .spec
                    .avoid
                    .iter()
                    .map(|a| (a.name.as_str(), Via::Avoided)),
            );
        for (name, via) in named {
            let Some(phrase) = Phrase::of(name) else {
                continue;
            };
            self.max_len = self.max_len.max(phrase.len());
            let slot = self.by_phrase.entry(phrase).or_default();
            if !slot.iter().any(|(id, _)| *id == entry.id) {
                slot.push((entry.id, via));
            }
        }
        self.entries.insert(entry.id, entry);
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn lookup(&self, phrase: &Phrase) -> &[(Uuid, Via)] {
        self.by_phrase.get(phrase).map_or(&[], Vec::as_slice)
    }

    /// Whole-phrase occurrences in free text, longest first and non-overlapping.
    pub fn scan(&self, text: &str) -> Vec<Hit> {
        let words = tokens(text);
        let mut hits = Vec::new();
        let mut at = 0;
        while at < words.len() {
            let longest = (1..=self.max_len.min(words.len() - at))
                .rev()
                .find_map(|len| {
                    let phrase = Phrase(words[at..at + len].join(" "));
                    self.by_phrase
                        .get(&phrase)
                        .map(|terms| (len, phrase, terms.clone()))
                });
            match longest {
                Some((len, phrase, terms)) => {
                    hits.push(Hit { phrase, terms });
                    at += len;
                }
                None => at += 1,
            }
        }
        hits
    }

    /// Distinct terms named anywhere in the text, by accepted terms only unless asked.
    pub fn terms_in(&self, text: &str, include_proposed: bool) -> BTreeSet<Uuid> {
        self.scan(text)
            .into_iter()
            .flat_map(|hit| hit.terms)
            .map(|(id, _)| id)
            .filter(|id| {
                self.entries
                    .get(id)
                    .is_some_and(|e| include_proposed || e.accepted())
            })
            .collect()
    }

    /// Coverage of the phrases a request uses.
    pub fn resolve(&self, phrases: &[String]) -> Coverage {
        let mut coverage = Coverage::default();
        let mut seen = BTreeSet::new();
        for raw in phrases {
            let Some(phrase) = Phrase::of(raw) else {
                continue;
            };
            if !seen.insert(phrase.clone()) {
                continue;
            }
            let named = self.lookup(&phrase);
            let accepted: Vec<(Uuid, Via)> = named
                .iter()
                .copied()
                .filter(|(id, _)| self.entries.get(id).is_some_and(Entry::accepted))
                .collect();
            let matched = |(id, via): (Uuid, Via)| Matched {
                phrase: raw.clone(),
                term: id,
                preferred: self.entries[&id].spec.preferred.clone(),
                via,
            };
            match accepted.as_slice() {
                [] if named.is_empty() => coverage.uncovered.push(raw.clone()),
                [] => coverage.proposed.extend(named.iter().copied().map(matched)),
                [one] if one.1 == Via::Avoided => coverage.avoided.push(matched(*one)),
                [one] => coverage.matched.push(matched(*one)),
                many => coverage
                    .ambiguous
                    .push((raw.clone(), many.iter().map(|(id, _)| *id).collect())),
            }
        }
        coverage
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term(
        id: u128,
        status: &str,
        preferred: &str,
        aliases: &[&str],
        avoid: &[&str],
    ) -> (Uuid, String, String) {
        let list = |items: &[&str]| format!("[{}]", items.join(", "));
        (
            Uuid::from_u128(id),
            format!("vocabulary/{id}.md"),
            format!(
                "---\ntype: term\ntitle: {preferred}\nsupabuild:\n  status: {status}\n  source: [seed]\n  term:\n    preferred: {preferred}\n    aliases: {}\n    avoid: {}\n    definition: A thing.\n---\n# {preferred}\n",
                list(aliases),
                list(avoid)
            ),
        )
    }

    fn index(files: Vec<(Uuid, String, String)>) -> TermIndex {
        TermIndex::build(&Graph::build(Uuid::nil(), files))
    }

    #[test]
    fn phrases_normalize_case_punctuation_and_plurals() {
        assert_eq!(Phrase::of("Release Cohorts"), Phrase::of("release-cohort"));
        assert_eq!(Phrase::of("  "), None);
    }

    #[test]
    fn scan_finds_whole_phrases_longest_first() {
        let index = index(vec![
            term(
                1,
                "accepted",
                "Release cohort",
                &["cohort"],
                &["tenant group"],
            ),
            term(2, "accepted", "Release", &[], &[]),
        ]);
        let hits = index.scan("Promote the release cohorts, not the tenant groups; one release.");
        let found: Vec<&str> = hits.iter().map(|h| h.phrase.as_str()).collect();
        assert_eq!(found, vec!["release cohort", "tenant group", "release"]);
        assert_eq!(hits[1].terms, vec![(Uuid::from_u128(1), Via::Avoided)]);
    }

    #[test]
    fn coverage_separates_matched_avoided_ambiguous_proposed_and_uncovered() {
        let index = index(vec![
            term(
                1,
                "accepted",
                "Release cohort",
                &["cohort", "track"],
                &["tenant group"],
            ),
            term(2, "accepted", "Release track", &["track"], &[]),
            term(3, "proposed", "Pitch", &[], &[]),
            term(4, "superseded", "Ticket", &[], &[]),
        ]);
        let coverage = index.resolve(&[
            "cohorts".into(),
            "tenant group".into(),
            "track".into(),
            "pitch".into(),
            "ticket".into(),
        ]);
        assert_eq!(coverage.matched.len(), 1);
        assert_eq!(coverage.matched[0].via, Via::Alias);
        assert_eq!(coverage.avoided[0].preferred, "Release cohort");
        assert_eq!(coverage.ambiguous[0].1.len(), 2);
        assert_eq!(coverage.proposed[0].preferred, "Pitch");
        assert_eq!(coverage.uncovered, vec!["ticket".to_owned()]);
        assert!((coverage.ratio() - 0.4).abs() < f64::EPSILON);
        assert_eq!(
            index.terms_in("a cohort and a pitch", false),
            BTreeSet::from([Uuid::from_u128(1)])
        );
    }
}

/// Read operations over the vocabulary of one revision, as the caller may see it.
pub(super) mod read {
    use super::super::*;
    use super::TermIndex;
    use crate::knowledge_files::graph::{Graph, term_json};

    /// Most terms a glossary or list returns.
    const MAX_TERMS: usize = 64;
    /// Definition characters a glossary line carries.
    const GLOSSARY_DEFINITION: usize = 240;

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Glossary {
        /// Text to find terms in: a message, request or diff. Empty lists the vocabulary.
        #[serde(default)]
        text: String,
        /// Read from the arguments before parsing; accepted here so it is not unknown.
        #[allow(dead_code)]
        revision: Option<Uuid>,
        limit: Option<usize>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Terms {
        #[allow(dead_code)]
        revision: Option<Uuid>,
        standing: Option<String>,
        limit: Option<usize>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Term {
        id: Uuid,
        #[allow(dead_code)]
        revision: Option<Uuid>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct CoverageInput {
        phrases: Vec<String>,
        #[allow(dead_code)]
        revision: Option<Uuid>,
    }

    fn short(text: &str, limit: usize) -> String {
        let mut out: String = text.chars().take(limit).collect();
        if text.chars().count() > limit {
            out.push('…');
        }
        out
    }

    /// One compact line a prompt can carry.
    pub(crate) fn line(graph: &Graph, index: &TermIndex, id: Uuid) -> Value {
        let entry = &index.entries[&id];
        json!({
            "id": id,
            "path": entry.path,
            "revision": graph.revision,
            "standing": graph.standing(id),
            "origin": entry.spec.origin.as_str(),
            "preferred": entry.spec.preferred,
            "aliases": entry.spec.aliases,
            "avoid": entry.spec.avoid.iter().map(|a| &a.name).collect::<Vec<_>>(),
            "definition": short(&entry.spec.definition, GLOSSARY_DEFINITION),
            "represents": entry.spec.represents,
            "relations": graph.relations(&entry.spec),
            "instruction": entry.spec.instruction,
        })
    }

    pub(crate) async fn execute(
        state: &AppState,
        authority: &Authority<'_>,
        operation: &str,
        args: &Value,
        storage: &Storage,
    ) -> AppResult<Value> {
        let revision = args["revision"].as_str().and_then(|r| r.parse().ok());
        if operation == "vocabulary.status" {
            authorize(state, authority, "read").await?;
            let graph = match head(state, authority.project_id).await? {
                Some(_) => Some(retrieval::graph_at(state, authority, None, storage).await?),
                None => None,
            };
            return crate::vocabulary::status::read(state, authority.project_id, graph.as_deref())
                .await;
        }
        if operation == "vocabulary.changes" {
            authorize(state, authority, "read").await?;
            let limit = args["limit"].as_i64().unwrap_or(50);
            let changes = crate::vocabulary::feed::read(state, authority.project_id, limit).await?;
            return Ok(json!({"changes": changes}));
        }
        if revision.is_none() && head(state, authority.project_id).await?.is_none() {
            authorize(state, authority, "read").await?;
            return Ok(match operation {
                "vocabulary.coverage" => {
                    json!({"revision":null,"coverage":super::Coverage::default(),"ratio":1.0})
                }
                "vocabulary.term" => return Err(AppError::NotFound),
                _ => json!({"revision":null,"terms":[]}),
            });
        }
        let graph = retrieval::graph_at(state, authority, revision, storage).await?;
        let index = graph.vocabulary();
        match operation {
            "vocabulary.glossary" => {
                let input: Glossary = serde_json::from_value(args.clone())
                    .map_err(|_| invalid("Provide text, an optional revision and limit."))?;
                if input.text.len() > 32 * 1024 {
                    return Err(invalid("Provide at most 32 KiB of text."));
                }
                let limit = input.limit.unwrap_or(16).clamp(1, MAX_TERMS);
                let ids: Vec<Uuid> = if input.text.trim().is_empty() {
                    index
                        .entries
                        .values()
                        .filter(|e| e.accepted())
                        .map(|e| e.id)
                        .collect()
                } else {
                    let mut found = Vec::new();
                    for hit in index.scan(&input.text) {
                        for (id, _) in hit.terms {
                            if index.entries[&id].accepted() && !found.contains(&id) {
                                found.push(id);
                            }
                        }
                    }
                    found
                };
                let total = ids.len();
                Ok(json!({
                    "revision": graph.revision,
                    "terms": ids.into_iter().take(limit).map(|id| line(&graph, index, id)).collect::<Vec<_>>(),
                    "complete": total <= limit,
                    "total": total,
                }))
            }
            "vocabulary.terms" => {
                let input: Terms = serde_json::from_value(args.clone())
                    .map_err(|_| invalid("Provide an optional revision, standing and limit."))?;
                let limit = input.limit.unwrap_or(MAX_TERMS).clamp(1, 500);
                let terms: Vec<Value> = index
                    .entries
                    .keys()
                    .filter(|id| {
                        input
                            .standing
                            .as_deref()
                            .is_none_or(|s| graph.standing(**id) == s)
                    })
                    .take(limit)
                    .map(|id| line(&graph, index, *id))
                    .collect();
                Ok(json!({"revision":graph.revision,"terms":terms}))
            }
            "vocabulary.term" => {
                let input: Term = serde_json::from_value(args.clone())
                    .map_err(|_| invalid("Provide the term id and an optional revision."))?;
                let node = graph.nodes.get(&input.id).ok_or(AppError::NotFound)?;
                let spec = node
                    .concept
                    .as_ref()
                    .and_then(|c| c.term.as_ref())
                    .ok_or_else(|| invalid("That document is not a vocabulary term."))?;
                let inventories =
                    crate::vocabulary::inventory::latest(state, authority.project_id).await?;
                let mut value = graph.summary(input.id);
                value["term"] = term_json(spec);
                value["term"]["relations"] = graph.relations(spec);
                value["links"] = graph.links(input.id);
                value["anchors"] = json!(crate::vocabulary::inventory::resolve(
                    &inventories,
                    &spec.represents
                ));
                value["content"] = json!(node.content);
                Ok(value)
            }
            "vocabulary.coverage" => {
                let input: CoverageInput = serde_json::from_value(args.clone()).map_err(|_| {
                    invalid("Provide the phrases to check and an optional revision.")
                })?;
                if input.phrases.len() > 64 || input.phrases.iter().any(|p| p.len() > 200) {
                    return Err(invalid(
                        "Provide at most 64 phrases of at most 200 characters.",
                    ));
                }
                let coverage = index.resolve(&input.phrases);
                Ok(json!({"revision":graph.revision,"ratio":coverage.ratio(),"coverage":coverage}))
            }
            _ => Err(invalid("Unknown vocabulary operation.")),
        }
    }

    /// Phrases a request names that the vocabulary does not cover, for knowledge.context.
    pub(crate) fn coverage(graph: &Graph, phrases: &[String]) -> Value {
        let coverage = graph.vocabulary().resolve(phrases);
        json!({"ratio":coverage.ratio(),"coverage":coverage})
    }
}
