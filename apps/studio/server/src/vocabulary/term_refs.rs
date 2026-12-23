//! Which term a vocabulary proposal means. The snapshot shows a term's ID, path and names, and
//! a run often sends the path or a name where the ID belongs. One such field refused the whole
//! proposal and lost the run, so System takes a path or name that means exactly one term. The
//! operation is still checked against that term's `expectedSha` and evidence.
use crate::{
    error::{AppError, AppResult},
    knowledge_files::okf::TermSpec,
};
use serde_json::Value;
use uuid::Uuid;

/// One current term, as a proposal may name it.
pub struct Named<'a> {
    pub id: Uuid,
    pub path: &'a str,
    pub spec: &'a TermSpec,
}

/// Fields of an operation that hold a term's ID. `createTerm` holds the new term itself in
/// `term`, which is an object and not a reference.
const TERM_FIELDS: [&str; 5] = ["target", "keep", "retire", "other", "term"];

fn is_id(text: &str) -> bool {
    text.parse::<Uuid>().is_ok()
}

/// The fields of an operation that should hold a term's ID and hold other text. A
/// `same_as_in` target is a term of another project, which only its ID names.
fn unidentified(operation: &Value) -> Vec<(&'static str, String)> {
    TERM_FIELDS
        .into_iter()
        .filter_map(|field| Some((field, operation.get(field)?.as_str()?.to_owned())))
        .filter(|(_, written)| !is_id(written))
        .collect()
}

/// Whether [`identify`] has anything to look up.
pub fn needs_terms(proposal: &Value) -> bool {
    operations(proposal).any(|operation| !unidentified(operation).is_empty())
}

fn operations(proposal: &Value) -> impl Iterator<Item = &Value> {
    proposal["operations"].as_array().into_iter().flatten()
}

fn find(written: &str, terms: &[Named<'_>]) -> Vec<Uuid> {
    let written = written.trim();
    let by_path: Vec<Uuid> = terms
        .iter()
        .filter(|term| term.path == written)
        .map(|term| term.id)
        .collect();
    if !by_path.is_empty() {
        return by_path;
    }
    terms
        .iter()
        .filter(|term| {
            term.spec
                .names()
                .any(|name| super::verify::same_name(name, written))
        })
        .map(|term| term.id)
        .collect()
}

/// The proposal with every term it names by path or name replaced by that term's ID. A name
/// that means no term, or several, is refused with the field and what it needs.
pub fn identify(proposal: &Value, terms: &[Named<'_>]) -> AppResult<Value> {
    let mut identified = proposal.clone();
    for (index, operation) in operations(proposal).enumerate() {
        for (field, written) in unidentified(operation) {
            let other_project = field == "target" && operation["rel"] == "same_as_in";
            let found = if other_project {
                Vec::new()
            } else {
                find(&written, terms)
            };
            let [id] = found[..] else {
                let shown: String = written.chars().take(80).collect();
                let why = if other_project {
                    "names a term of another project: send its id from otherProjects".to_owned()
                } else if found.is_empty() {
                    "is not a current term: send the term's id from the snapshot's terms, or leave this operation out".to_owned()
                } else {
                    format!(
                        "means several terms: send the id of one of {}",
                        found
                            .iter()
                            .map(Uuid::to_string)
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                };
                return Err(AppError::Invalid(format!(
                    "Invalid vocabulary proposal: operations[{index}].{field} \"{shown}\" {why}. Nothing was recorded."
                )));
            };
            identified["operations"][index][field] = id.to_string().into();
        }
    }
    Ok(identified)
}

/// Why `proposal` could not be read, with the field an evidence ID is wrong in when that is it.
pub fn unreadable(proposal: &Value, error: &serde_json::Error) -> AppError {
    let evidence = operations(proposal)
        .enumerate()
        .find_map(|(index, operation)| {
            operation["evidence"]
                .as_array()?
                .iter()
                .any(|id| id.as_str().is_none_or(|id| !is_id(id)))
                .then_some(index)
        });
    AppError::Invalid(match evidence {
        Some(index) => format!(
            "Invalid vocabulary proposal: operations[{index}].evidence must list evidenceId values from the snapshot, copied whole. Nothing was recorded."
        ),
        None => format!("Invalid vocabulary proposal: {error}. Nothing was recorded."),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{knowledge_files::okf::Origin, vocabulary::terms::Draft};
    use serde_json::json;

    fn spec(preferred: &str, aliases: &[&str]) -> TermSpec {
        Draft {
            preferred: preferred.into(),
            aliases: aliases.iter().map(ToString::to_string).collect(),
            definition: "A thing.".into(),
            ..Draft::default()
        }
        .spec(Origin::Learned)
    }

    #[test]
    fn a_path_or_a_name_of_one_term_becomes_its_id() {
        let (brief, release) = (Uuid::new_v4(), Uuid::new_v4());
        let (a, b) = (spec("Brief", &["Pitch"]), spec("Release", &["Pitch"]));
        let terms = [
            Named {
                id: brief,
                path: "vocabulary/brief.md",
                spec: &a,
            },
            Named {
                id: release,
                path: "vocabulary/release.md",
                spec: &b,
            },
        ];
        let proposal = json!({"runId": "r", "operations": [
            {"op": "dropAnchor", "target": "vocabulary/brief.md", "expectedSha": "s", "anchor": "table:x"},
            {"op": "mergeTerms", "keep": "release", "retire": brief, "evidence": []},
            {"op": "createTerm", "term": {"preferred": "Brief"}, "evidence": []},
        ]});
        assert!(needs_terms(&proposal));
        let read = identify(&proposal, &terms).unwrap();
        assert_eq!(read["operations"][0]["target"], brief.to_string());
        assert_eq!(read["operations"][0]["expectedSha"], "s");
        assert_eq!(read["operations"][1]["keep"], release.to_string());
        assert_eq!(read["operations"][1]["retire"], brief.to_string());
        assert_eq!(read["operations"][2], proposal["operations"][2]);
        assert!(!needs_terms(&read));

        let refused = |operation: Value| {
            identify(&json!({"operations": [operation]}), &terms)
                .unwrap_err()
                .to_string()
        };
        let several = refused(json!({"op": "reviewed", "term": "Pitch"}));
        assert!(
            several.contains("operations[0].term")
                && several.contains(&brief.to_string())
                && several.contains(&release.to_string()),
            "{several}"
        );
        let unknown = refused(json!({"op": "retireTerm", "target": "Nothing"}));
        assert!(unknown.contains("id from the snapshot"), "{unknown}");
        let elsewhere = refused(
            json!({"op": "relateTerms", "term": brief, "rel": "same_as_in", "target": "Release"}),
        );
        assert!(elsewhere.contains("otherProjects"), "{elsewhere}");
    }

    #[test]
    fn a_wrong_evidence_id_is_named() {
        let proposal = json!({"runId": Uuid::new_v4(), "operations": [
            {"op": "mergeTerms", "keep": Uuid::new_v4(), "retire": Uuid::new_v4(), "evidence": ["message 1"]},
        ]});
        let error =
            serde_json::from_value::<super::super::verify::Proposal>(proposal.clone()).unwrap_err();
        let refusal = unreadable(&proposal, &error).to_string();
        assert!(refusal.contains("operations[0].evidence"), "{refusal}");
    }
}
