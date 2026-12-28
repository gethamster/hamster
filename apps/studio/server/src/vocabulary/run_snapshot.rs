//! What one vocabulary run is given to read. All of it must reach the model, above all the
//! texts to learn from: a run that did not see them would answer "no change", and its texts
//! would be settled unread.
//!
//! When everything fits, the run gets everything. When it does not, the texts stay, the terms
//! that matter to them stay in full, the other terms are listed by name, and the run can read
//! any of those with a second call.
use super::verify::{self, Current, RunContext};
use crate::error::{AppError, AppResult};
use crate::evidence_support::{SNAPSHOT_BYTES, normalize, size, within};
use crate::knowledge_files::{
    graph::tokens,
    okf::{self, Origin},
};
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::collections::BTreeSet;
use uuid::Uuid;

/// Bytes of each other list (earlier refusals, other projects, identifiers, anchors) once not
/// everything fits.
const LIST_BYTES: usize = 5 * 1024;
/// Bytes of terms in full once not everything fits.
const FULL_TERMS_BYTES: usize = 20 * 1024;
/// Characters of each existing term's definition.
const DEFINITION_SHOWN: usize = 200;
/// Code identifiers offered.
const IDENTIFIERS: usize = 200;
/// Terms one call may ask for, and the longest way to write one (an ID, a name or a path).
const ASKED: usize = 20;
const ASKED_CHARS: usize = 300;

const MORE_TERMS: &str = "The project also has these terms, given by name only so that this answer reaches you whole. To read some in full, call vocabulary_dream_snapshot again with this runId and `terms`: up to 20 names or IDs. Do that before you create a term one of them may already mean, or change, merge or relate one of them. If the tool takes no `terms`, leave these terms as they are.";

/// `text` cut to `chars` characters, marked when cut.
fn shown(text: &str, chars: usize) -> String {
    match text.char_indices().nth(chars) {
        Some((at, _)) => format!("{} …", &text[..at]),
        None => text.to_owned(),
    }
}

/// The texts, whole.
fn evidence(context: &RunContext) -> Vec<Value> {
    context
        .evidence
        .iter()
        .map(|e| json!({"evidenceId":e.id,"private":e.private,"written":e.written.as_str(),"text":e.text}))
        .collect()
}

/// A term as the run reads it. Only one it was given to review says what may be taken from it:
/// a missing place shown on any other term made runs try to take it away, which is refused.
fn term(context: &RunContext, t: &Current) -> Value {
    // A run never retires a term people made, so it is not told that one looks unused.
    let learned = t.spec.origin != Origin::Human;
    let mut value = json!({"id":t.id,"expectedSha":t.sha,"path":t.path,"origin":t.spec.origin.as_str(),
        "preferred":t.spec.preferred,"aliases":t.spec.aliases,
        "avoid":t.spec.avoid.iter().map(|a| &a.name).collect::<Vec<_>>(),
        "definition":shown(&t.spec.definition, DEFINITION_SHOWN),
        "represents":t.spec.represents,"relations":t.spec.relations});
    if context.review.contains(&t.id) {
        value["danglingTwice"] = json!(context.dangling_twice.get(&t.id));
        value["quiet"] = json!(learned && context.quiet.contains(&t.id));
        value["withdrawnOnly"] = json!(learned && context.withdrawn.contains(&t.id));
    }
    value
}

/// The steps a run may propose. Those that take something from a term are for terms in review, so
/// a run without any is not offered them.
fn step_shapes(context: &RunContext) -> Vec<Value> {
    let places = json!(["copied from candidateAnchors; leave out when none fits"]);
    let mut steps = vec![
        json!({"op":"createTerm","term":{"preferred":"name","aliases":["other name"],"avoid":[{"name":"wrong name","reason":"why"}],"definition":"business identity and population","represents":places},"evidence":["evidenceId"]}),
        json!({"op":"reviseTerm","target":"id of a term in terms, never its path or name","expectedSha":"…","patch":{"preferred":"…","addAliases":[],"removeAliases":[],"addAvoid":[],"definition":"…","addRepresents":places},"evidence":["evidenceId"]}),
        json!({"op":"mergeTerms","keep":"termId","retire":"termId in review, or of a seed term","evidence":["evidenceId"]}),
        json!({"op":"resolveClash","keep":"termId","other":"termId","phrase":"shared alias","evidence":["evidenceId"]}),
        json!({"op":"relateTerms","term":"termId","expectedSha":"…","rel":"kind_of | part_of | same_as_in","target":"termId","project":"otherProjects project, for same_as_in only","evidence":["evidenceId"]}),
    ];
    if !context.review.is_empty() {
        steps.extend([
            json!({"op":"dropAnchor","target":"termId in review","expectedSha":"…","anchor":"from its danglingTwice"}),
            json!({"op":"retireTerm","target":"termId in review","expectedSha":"…","reason":"…"}),
            json!({"op":"reviewed","term":"termId in review"}),
        ]);
    }
    steps
}

/// The code's identifiers the evidence uses, whole or by one longer word.
fn identifiers(context: &RunContext) -> Vec<Value> {
    let text = context
        .evidence
        .iter()
        .map(|e| e.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();
    context
        .inventories
        .iter()
        .flat_map(|i| i.identifiers.keys())
        .filter(|p| {
            text.contains(p.as_str()) || p.split(' ').any(|w| w.len() > 3 && text.contains(w))
        })
        .take(IDENTIFIERS)
        .map(|p| json!(p))
        .collect()
}

/// The lists of an answer. They are the parts that grow with a project.
struct Lists {
    evidence: Vec<Value>,
    refused: Option<Value>,
    terms: Vec<Value>,
    neighbours: Vec<Value>,
    identifiers: Vec<Value>,
    candidates: Vec<Value>,
}

/// The texts come first and the terms late, so that whatever is cut one day, it is not the texts.
fn assemble(context: &RunContext, run: Uuid, revision: Option<Uuid>, lists: &Lists) -> Value {
    json!({
        "runId": run,
        "revision": revision,
        "evidence": lists.evidence,
        "review": context.review,
        "lastRefusal": lists.refused,
        "limits": {"maxOperations":verify::MAX_OPERATIONS,"maxAliases":okf::MAX_ALIASES,"maxName":okf::MAX_NAME,"maxDefinition":okf::MAX_DEFINITION},
        "proposalShape": {
            "operations": step_shapes(context),
            "noChange":{"reason":"why nothing changes"}
        },
        "suppressions": context.suppressions.len(),
        "terms": lists.terms,
        "otherProjects": lists.neighbours,
        "codeIdentifiers": lists.identifiers,
        "candidateAnchors": lists.candidates,
    })
}

/// Every term, the ones this run needs first: those to review, those a text names, those that share
/// a word with a text, those a run may rename (starter terms), then the rest by name.
fn by_need(context: &RunContext) -> Vec<(bool, &Current)> {
    let said: Vec<Vec<String>> = context.evidence.iter().map(|e| tokens(&e.text)).collect();
    let words: BTreeSet<&str> = said.iter().flatten().map(String::as_str).collect();
    let mut ranked: Vec<_> = context
        .terms
        .values()
        .map(|t| {
            let names: Vec<&str> = t
                .spec
                .names()
                .chain(t.spec.avoid.iter().map(|a| a.name.as_str()))
                .collect();
            let named = names
                .iter()
                .any(|n| said.iter().any(|text| verify::phrase_in_tokens(text, n)));
            let shared = names
                .iter()
                .flat_map(|n| tokens(n))
                .filter(|w| words.contains(w.as_str()))
                .collect::<BTreeSet<_>>()
                .len();
            let need = if context.review.contains(&t.id) {
                0
            } else if named {
                1
            } else if shared > 0 {
                2
            } else if t.spec.origin == Origin::Seed {
                3
            } else {
                4
            };
            (need, Reverse(shared), t.spec.preferred.as_str(), t)
        })
        .collect();
    ranked.sort_by(|a, b| (a.0, &a.1, a.2, a.3.id).cmp(&(b.0, &b.1, b.2, b.3.id)));
    ranked
        .into_iter()
        .map(|(need, _, _, t)| (need < 4, t))
        .collect()
}

/// The run's snapshot, or nothing when its texts are too large for one: the model must not be given
/// part of them, because the run's answer settles them all.
pub(super) fn render(
    context: &RunContext,
    run: Uuid,
    revision: Option<Uuid>,
    refused: Option<Value>,
) -> Option<Value> {
    let everything = Lists {
        evidence: evidence(context),
        refused,
        terms: context.terms.values().map(|t| term(context, t)).collect(),
        neighbours: context
            .neighbours
            .iter()
            .map(|n| json!({"project":n.project,"projectName":n.project_name,"id":n.id,"names":n.names}))
            .collect(),
        identifiers: identifiers(context),
        candidates: context.candidates.iter().map(|c| json!(c)).collect(),
    };
    let whole = assemble(context, run, revision, &everything);
    if size(&whole) <= SNAPSHOT_BYTES {
        return Some(whole);
    }

    let refusals = match everything.refused {
        Some(Value::Array(reasons)) => reasons,
        other => other.into_iter().collect(),
    };
    let (refusals, refusals_left) = within(refusals, LIST_BYTES);
    let (neighbours, neighbours_left) = within(everything.neighbours, LIST_BYTES);
    let (identifiers, identifiers_left) = within(everything.identifiers, LIST_BYTES);
    let (candidates, candidates_left) = within(everything.candidates, LIST_BYTES);
    let mut lists = Lists {
        evidence: evidence(context),
        refused: (!refusals.is_empty()).then(|| json!(refusals)),
        terms: Vec::new(),
        neighbours,
        identifiers,
        candidates,
    };
    let finish = |lists: &Lists, names: &[Value], not_listed: usize| {
        let mut answer = assemble(context, run, revision, lists);
        answer["leftOut"] = json!({"lastRefusal":refusals_left,"otherProjects":neighbours_left,
            "codeIdentifiers":identifiers_left,"candidateAnchors":candidates_left});
        answer["moreTerms"] = json!({"how":MORE_TERMS,"notListed":not_listed,"names":names});
        answer
    };
    let room = SNAPSHOT_BYTES.saturating_sub(size(&finish(&lists, &[], context.terms.len())));

    // The terms the run needs take at most three quarters of the room; the names take the rest.
    let budget = FULL_TERMS_BYTES.min(room / 4 * 3);
    let (mut used, mut names) = (0, Vec::new());
    for (needed, t) in by_need(context) {
        let entry = needed.then(|| term(context, t));
        let next = used + entry.as_ref().map_or(0, |e| size(e) + 1);
        match entry {
            Some(entry) if next <= budget => {
                used = next;
                lists.terms.push(entry);
            }
            _ => names.push(json!(t.spec.preferred)),
        }
    }
    let (names, not_listed) = within(names, room.saturating_sub(used));
    let answer = finish(&lists, &names, not_listed);
    (size(&answer) <= SNAPSHOT_BYTES).then_some(answer)
}

/// Refuses a request for terms that is too long to answer, before anything is read.
pub(super) fn check_asked(asked: &[String]) -> AppResult<()> {
    if asked.len() > ASKED || asked.iter().any(|a| a.chars().count() > ASKED_CHARS) {
        return Err(AppError::Invalid(format!(
            "Ask for at most {ASKED} terms at once, each by its name or ID."
        )));
    }
    Ok(())
}

/// The terms `asked` for by name, ID or path, in full. Two terms with one name both come back.
pub(super) fn details(context: &RunContext, run: Uuid, asked: &[String]) -> Value {
    let mut found = BTreeSet::new();
    let mut not_found = Vec::new();
    for given in asked {
        let wanted = normalize(given);
        let matches: Vec<Uuid> = context
            .terms
            .values()
            .filter(|t| {
                t.id.to_string() == given.trim()
                    || t.path == given.trim()
                    || (!wanted.is_empty() && t.spec.names().any(|n| normalize(n) == wanted))
            })
            .map(|t| t.id)
            .collect();
        if matches.is_empty() {
            not_found.push(given);
        }
        found.extend(matches);
    }
    let answer = |terms: &[Value], left: usize| json!({"runId":run,"notFound":not_found,"tooMany":left,"terms":terms});
    let entries = found
        .iter()
        .map(|id| term(context, &context.terms[id]))
        .collect();
    let room = SNAPSHOT_BYTES.saturating_sub(size(&answer(&[], found.len())));
    let (terms, left) = within(entries, room);
    answer(&terms, left)
}

#[cfg(test)]
mod tests;
