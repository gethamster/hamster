//! Which term a vocabulary proposal means. The snapshot shows a term's ID, path and names, and
//! a run often sends the path or a name where the ID belongs. One such field refused the whole
//! proposal and lost the run, so System takes a path or name that means exactly one term. The
//! operation is still checked against that term's `expectedSha` and evidence.
use crate::{
    error::{AppError, AppResult},
    evidence_support::normalize,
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

/// Most candidates and most problems one refusal names.
const NAMED: usize = 10;

/// Whether two texts are the same name, but for case, punctuation and spaces. Stricter than the
/// verifier's comparison, for which "Plan A" and "Plan B" are one name.
fn same(a: &str, b: &str) -> bool {
    let a = normalize(a);
    !a.is_empty() && a == normalize(b)
}

/// `guest-egress-proxy` of `vocabulary/guest-egress-proxy.md`. A renamed term keeps its file.
fn file_name(path: &str) -> &str {
    let name = path.strip_prefix("vocabulary/").unwrap_or(path);
    name.strip_suffix(".md").unwrap_or(name)
}

/// The terms `written` may mean: the one whose path it is, or every term with that name or
/// that short file name.
fn find<'t, 'a>(written: &str, terms: &'t [Named<'a>]) -> Vec<&'t Named<'a>> {
    let written = written.trim();
    if let Some(term) = terms.iter().find(|term| term.path == written) {
        return vec![term];
    }
    terms
        .iter()
        .filter(|term| {
            file_name(term.path) == file_name(written)
                || term.spec.names().any(|name| same(name, written))
        })
        .collect()
}

/// `<id> (Brief, vocabulary/brief.md), <id> (Release, vocabulary/release.md)`.
fn candidates(terms: &[&Named<'_>]) -> String {
    terms
        .iter()
        .take(NAMED)
        .map(|term| format!("{} ({}, {})", term.id, term.spec.preferred, term.path))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The term `written` means in `field`, or why it is refused.
fn resolve(
    operation: &Value,
    field: &str,
    written: &str,
    terms: &[Named<'_>],
) -> Result<Uuid, String> {
    if field == "target" && operation["rel"] == "same_as_in" {
        return Err("names a term of another project: send its id from otherProjects".into());
    }
    let found = find(written, terms);
    match found[..] {
        // `expectedSha` checks the term itself, and for a relation the cited sentence names both
        // terms. Merging and a clash have neither, so there another name of a term is too little:
        // the wrong term could be folded away.
        [term]
            if operation.get("expectedSha").is_some()
                || term.path == written.trim()
                || same(&term.spec.preferred, written) =>
        {
            Ok(term.id)
        }
        [term] => Err(format!(
            "is only another name of a term: if you mean it, send the id of {}",
            candidates(&[term])
        )),
        [] => {
            // A path in the code names an anchor and no term, however few terms carry it.
            let anchor = operation["anchor"].as_str().map(str::trim);
            let carriers: Vec<&Named<'_>> = terms
                .iter()
                .filter(|term| {
                    term.spec
                        .represents
                        .iter()
                        .any(|a| Some(a.as_str()) == anchor)
                })
                .collect();
            Err(if carriers.is_empty() {
                "is not a current term: send the term's id from the snapshot's terms, or leave this operation out".into()
            } else {
                format!(
                    "is not a current term: send the id of the term you mean. This anchor is on {}",
                    candidates(&carriers)
                )
            })
        }
        _ => Err(format!(
            "means several terms: send the id of one of {}",
            candidates(&found)
        )),
    }
}

/// The proposal with every term it names by path or name replaced by that term's ID. A field
/// that is empty, or that means no term or several, is refused, and the refusal names every
/// such field, so one more try is enough.
pub fn identify(proposal: &Value, terms: &[Named<'_>]) -> AppResult<Value> {
    let mut identified = proposal.clone();
    let mut wrong = Vec::new();
    for (index, operation) in operations(proposal).enumerate() {
        let (empty, written): (Vec<_>, Vec<_>) = unidentified(operation)
            .into_iter()
            .partition(|(_, written)| written.trim().is_empty());
        if !empty.is_empty() {
            let fields: Vec<&str> = empty.iter().map(|(field, _)| *field).collect();
            wrong.push(format!(
                "operations[{index}] has no term in {}: send a term's id from the snapshot's terms, or leave this operation out",
                fields.join(" and ")
            ));
        }
        for (field, written) in written {
            match resolve(operation, field, &written, terms) {
                Ok(id) => identified["operations"][index][field] = id.to_string().into(),
                Err(why) => {
                    let shown: String = written.chars().take(80).collect();
                    wrong.push(format!("operations[{index}].{field} \"{shown}\" {why}"));
                }
            }
        }
    }
    if wrong.is_empty() {
        return Ok(identified);
    }
    let more = wrong.len().saturating_sub(NAMED);
    wrong.truncate(NAMED);
    if more > 0 {
        wrong.push(format!("{more} more fields are wrong in the same way"));
    }
    Err(AppError::Invalid(format!(
        "Invalid vocabulary proposal: {}. Nothing was recorded.",
        wrong.join("; ")
    )))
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
                && several.contains(&format!("{brief} (Brief, vocabulary/brief.md)"))
                && several.contains(&format!("{release} (Release, vocabulary/release.md)")),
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
    fn every_way_to_write_a_term_drops_its_anchors_many_at_once() {
        let (proxy, plan) = (Uuid::new_v4(), Uuid::new_v4());
        // The plan was called Roadmap when its file was made.
        let (a, b) = (spec("Guest egress proxy", &[]), spec("Plan A", &[]));
        let terms = [
            Named {
                id: proxy,
                path: "vocabulary/guest-egress-proxy.md",
                spec: &a,
            },
            Named {
                id: plan,
                path: "vocabulary/roadmap.md",
                spec: &b,
            },
        ];
        let ways = [
            ("vocabulary/guest-egress-proxy.md", proxy),
            ("Guest egress proxy", proxy),
            ("guest-egress-proxy", proxy),
            ("vocabulary/roadmap.md", plan),
            ("Plan A", plan),
            ("roadmap", plan),
        ];
        let drop = |target: &str, anchor: usize| json!({"op": "dropAnchor", "target": target, "expectedSha": "s", "anchor": format!("table:t{anchor}")});
        let operations: Vec<Value> = (0..18).map(|i| drop(ways[i % 6].0, i)).collect();
        let read = identify(&json!({"runId": "r", "operations": operations}), &terms).unwrap();
        for i in 0..18 {
            let operation = &read["operations"][i];
            assert_eq!(operation["target"], ways[i % 6].1.to_string());
            assert_eq!(operation["anchor"], format!("table:t{i}"));
        }
        // Another name, however near, the content hash and a stray letter are no term.
        for wrong in ["Plan B", "The plan", "x", "ab".repeat(32).as_str()] {
            let refusal = identify(&json!({"operations": [drop(wrong, 0)]}), &terms)
                .unwrap_err()
                .to_string();
            assert!(refusal.contains("is not a current term"), "{refusal}");
        }
    }

    #[test]
    fn an_empty_id_is_refused_and_every_wrong_field_is_named_at_once() {
        let brief = Uuid::new_v4();
        let spec = spec("Brief", &[]);
        let terms = [Named {
            id: brief,
            path: "vocabulary/brief.md",
            spec: &spec,
        }];
        let proposal = json!({"runId": "r", "operations": [
            {"op": "mergeTerms", "keep": "", "retire": " ", "evidence": []},
            {"op": "resolveClash", "keep": brief, "other": "", "phrase": "Pitch", "evidence": []},
            {"op": "dropAnchor", "target": "", "expectedSha": "s", "anchor": "table:x"},
            {"op": "retireTerm", "target": "Nothing", "expectedSha": "s", "reason": "quiet"},
        ]});
        assert!(needs_terms(&proposal));
        let refusal = identify(&proposal, &terms).unwrap_err().to_string();
        for named in [
            "operations[0] has no term in keep and retire",
            "operations[1] has no term in other",
            "operations[2] has no term in target",
            "operations[3].target \"Nothing\" is not a current term",
        ] {
            assert!(refusal.contains(named), "{named}: {refusal}");
        }
        assert!(refusal.contains("Nothing was recorded"), "{refusal}");
    }

    #[test]
    fn a_merge_or_a_clash_takes_no_term_by_another_name_only() {
        let (brief, release) = (Uuid::new_v4(), Uuid::new_v4());
        let (a, b) = (spec("Brief", &["Pitch"]), spec("Release", &["Pitch note"]));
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
        let read = |operation: Value| identify(&json!({"operations": [operation]}), &terms);
        for (operation, field) in [
            (
                json!({"op": "mergeTerms", "keep": "Release", "retire": "Pitch", "evidence": []}),
                "retire",
            ),
            (
                json!({"op": "resolveClash", "keep": "Pitch", "other": "vocabulary/release.md", "phrase": "Pitch", "evidence": []}),
                "keep",
            ),
        ] {
            let refusal = read(operation).unwrap_err().to_string();
            assert!(
                refusal.contains(&format!(
                    "operations[0].{field} \"Pitch\" is only another name"
                )),
                "{refusal}"
            );
            assert!(
                refusal.contains(&format!("{brief} (Brief, vocabulary/brief.md)")),
                "{refusal}"
            );
            assert!(!refusal.contains(&release.to_string()), "{refusal}");
        }
        // The path and the main name are enough, and `expectedSha` checks any other name.
        let clash = read(json!({"op": "resolveClash", "keep": "brief", "other": "vocabulary/release.md", "phrase": "Pitch", "evidence": []})).unwrap();
        assert_eq!(clash["operations"][0]["keep"], brief.to_string());
        assert_eq!(clash["operations"][0]["other"], release.to_string());
        let dropped = read(
            json!({"op": "dropAnchor", "target": "Pitch", "expectedSha": "s", "anchor": "table:x"}),
        )
        .unwrap();
        assert_eq!(dropped["operations"][0]["target"], brief.to_string());
    }

    #[test]
    fn a_code_path_is_no_term_and_the_terms_with_the_anchor_are_named() {
        let (brief, release) = (Uuid::new_v4(), Uuid::new_v4());
        let anchor = "code:src/brief.rs#Brief";
        let a = TermSpec {
            represents: vec![anchor.into()],
            ..spec("Brief", &[])
        };
        let b = spec("Release", &[]);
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
        for written in ["src/brief.rs", anchor] {
            let refusal = identify(
                &json!({"operations": [{"op": "dropAnchor", "target": written, "expectedSha": "s", "anchor": anchor}]}),
                &terms,
            )
            .unwrap_err()
            .to_string();
            assert!(
                refusal.contains(&format!(
                    "This anchor is on {brief} (Brief, vocabulary/brief.md)"
                )),
                "{refusal}"
            );
            assert!(!refusal.contains(&release.to_string()), "{refusal}");
        }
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
