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
