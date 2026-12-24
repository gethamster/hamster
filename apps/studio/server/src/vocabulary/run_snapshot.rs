//! What one vocabulary run is given to read. All of it must reach the model, above all the
//! texts to learn from: a run that did not see them would answer "no change", and its texts
//! would be settled unread.
//!
//! When everything fits, the run gets everything. When it does not, the texts stay, the terms
//! that matter to them stay in full, the other terms are listed by name, and the run can read
//! any of those with a second call.
use super::verify::{self, Current, RunContext};
use crate::error::{AppError, AppResult};
use crate::evidence_support::normalize;
use crate::knowledge_files::{
    graph::tokens,
    okf::{self, Origin},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::collections::BTreeSet;
use uuid::Uuid;

/// Most bytes of one answer. The agent gives the model at most 64 KiB of a tool result, and only
/// the start of a larger one (`MAX_MODEL_RESULT_BYTES` in `apps/agent/src/redaction.rs`). The
/// rest is room for what its redaction adds.
const LIMIT: usize = 60 * 1024;
/// Characters of evidence text, shared equally by its items.
const EVIDENCE_CHARS: usize = 24_000;
/// Bytes of evidence text once not everything fits. Only text of many-byte characters or
/// escapes is cut further by it.
const EVIDENCE_BYTES: usize = 28 * 1024;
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

fn size(value: &impl Serialize) -> usize {
    serde_json::to_vec(value).map_or(usize::MAX, |bytes| bytes.len())
}

/// The bytes a character takes inside a JSON string.
fn encoded(c: char) -> usize {
    match c {
        '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
        c if c < ' ' => 6,
        c => c.len_utf8(),
    }
}

/// `text` cut to `chars` characters and `bytes` encoded bytes, marked when cut.
fn shown(text: &str, chars: usize, bytes: usize) -> String {
    let mut used = 0;
    let end = text
        .char_indices()
        .enumerate()
        .find(|(count, (_, c))| {
            used += encoded(*c);
            *count >= chars || used > bytes
        })
        .map(|(_, (at, _))| at);
    match end {
        Some(at) => format!("{} …", &text[..at]),
        None => text.to_owned(),
    }
}

/// The items that fit in `bytes`, in order, and how many did not.
fn within(items: Vec<Value>, bytes: usize) -> (Vec<Value>, usize) {
    let all = items.len();
    let mut used = 0;
    let kept: Vec<Value> = items
        .into_iter()
        .filter(|item| {
            let next = used + size(item) + 1;
            let fits = next <= bytes;
            if fits {
                used = next;
            }
            fits
        })
        .collect();
    let left = all - kept.len();
    (kept, left)
}

fn evidence(context: &RunContext, bytes: usize) -> Vec<Value> {
    let items = context.evidence.len().max(1);
    context
        .evidence
        .iter()
        .map(|e| {
            json!({"evidenceId":e.id,"private":e.private,"written":e.written.as_str(),
                "text":shown(&e.text, EVIDENCE_CHARS / items, bytes / items)})
        })
        .collect()
}

fn term(context: &RunContext, t: &Current) -> Value {
    json!({"id":t.id,"expectedSha":t.sha,"path":t.path,"origin":t.spec.origin.as_str(),
        "preferred":t.spec.preferred,"aliases":t.spec.aliases,
        "avoid":t.spec.avoid.iter().map(|a| &a.name).collect::<Vec<_>>(),
        "definition":shown(&t.spec.definition, DEFINITION_SHOWN, usize::MAX),
        "represents":t.spec.represents,"relations":t.spec.relations,
        "danglingTwice":context.dangling_twice.get(&t.id),"quiet":context.quiet.contains(&t.id),
        "withdrawnOnly":context.withdrawn.contains(&t.id)})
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
            "operations":[
                {"op":"createTerm","term":{"preferred":"name","aliases":["other name"],"avoid":[{"name":"wrong name","reason":"why"}],"definition":"business identity and population","represents":["candidate anchor"]},"evidence":["evidenceId"]},
                {"op":"reviseTerm","target":"termId","expectedSha":"…","patch":{"preferred":"…","addAliases":[],"removeAliases":[],"addAvoid":[],"definition":"…","addRepresents":[]},"evidence":["evidenceId"]},
                {"op":"mergeTerms","keep":"termId","retire":"termId","evidence":["evidenceId"]},
                {"op":"dropAnchor","target":"termId","expectedSha":"…","anchor":"anchor dangling twice"},
                {"op":"retireTerm","target":"termId","expectedSha":"…","reason":"…"},
                {"op":"resolveClash","keep":"termId","other":"termId","phrase":"shared alias","evidence":["evidenceId"]},
                {"op":"relateTerms","term":"termId","expectedSha":"…","rel":"kind_of | part_of | same_as_in","target":"termId","project":"otherProjects project, for same_as_in only","evidence":["evidenceId"]},
                {"op":"reviewed","term":"termId"}],
            "noChange":{"reason":"why nothing changes"}
        },
        "suppressions": context.suppressions.len(),
        "terms": lists.terms,
        "otherProjects": lists.neighbours,
        "codeIdentifiers": lists.identifiers,
        "candidateAnchors": lists.candidates,
    })
}

/// Every term, the ones this run needs first: those to review, those a text names or a run may
/// rename (starter terms), those that share a word with a text, then the rest by name.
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
            } else if named || t.spec.origin == Origin::Seed {
                1
            } else if shared > 0 {
                2
            } else {
                3
            };
            (need, Reverse(shared), t.spec.preferred.as_str(), t)
        })
        .collect();
    ranked.sort_by(|a, b| (a.0, &a.1, a.2, a.3.id).cmp(&(b.0, &b.1, b.2, b.3.id)));
    ranked
        .into_iter()
        .map(|(need, _, _, t)| (need < 3, t))
        .collect()
}

/// The run's snapshot, never larger than [`LIMIT`].
pub(super) fn render(
    context: &RunContext,
    run: Uuid,
    revision: Option<Uuid>,
    refused: Option<Value>,
) -> Value {
    let everything = Lists {
        evidence: evidence(context, usize::MAX),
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
    if size(&whole) <= LIMIT {
        return whole;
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
        evidence: evidence(context, EVIDENCE_BYTES),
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
    let room = LIMIT.saturating_sub(size(&finish(&lists, &[], context.terms.len())));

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
    let (names, not_listed) = within(names, room - used);
    finish(&lists, &names, not_listed)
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
    let room = LIMIT.saturating_sub(size(&answer(&[], found.len())));
    let (terms, left) = within(entries, room);
    answer(&terms, left)
}

#[cfg(test)]
mod tests;
