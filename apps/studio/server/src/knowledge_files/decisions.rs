//! A new decision that repeats one already proposed or accepted is refused at publication.
//! The author revises that document, supersedes it, or publishes beside it with a
//! `references` link. Capture uses the same title match to ask before Chief publishes.
use super::graph::Graph;
use super::okf;
use super::*;
use uuid::Uuid;

/// A proposed or accepted decision whose title is the one being captured or published.
pub(crate) struct SameDecision {
    pub id: Uuid,
    pub path: String,
    pub title: String,
    pub standing: String,
}

/// Whether two decision titles are the same proposal: equal once whitespace and case are
/// ignored, or the shorter (at least 16 characters) is contained in the longer. "Hold
/// EU-Frankfurt" matches "Hold EU-Frankfurt at the 25% step through Resolve week".
pub(crate) fn titles_match(existing: &str, incoming: &str) -> bool {
    let existing = normalized_title(existing);
    let incoming = normalized_title(incoming);
    if existing.is_empty() || incoming.is_empty() {
        return false;
    }
    if existing == incoming {
        return true;
    }
    let (short, long) = if existing.chars().count() <= incoming.chars().count() {
        (&existing, &incoming)
    } else {
        (&incoming, &existing)
    };
    short.chars().count() >= 16 && long.contains(short.as_str())
}

fn normalized_title(title: &str) -> String {
    title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// The closest proposed or accepted decision with the same title. A proposal wins over an
/// accepted decision, and an exact title wins over a shorter one contained in a longer one.
pub(crate) fn find_same_decision(graph: &Graph, title: &str) -> Option<SameDecision> {
    ranked_matches(graph, title, None).into_iter().next()
}

fn ranked_matches(graph: &Graph, title: &str, except: Option<Uuid>) -> Vec<SameDecision> {
    let mut hits: Vec<SameDecision> = graph
        .nodes
        .iter()
        .filter_map(|(id, node)| {
            if except == Some(*id) {
                return None;
            }
            let concept = node.concept.as_ref()?;
            if !concept.kind.eq_ignore_ascii_case("decision") {
                return None;
            }
            let standing = graph.standing(*id);
            if standing != "proposed" && standing != "accepted" {
                return None;
            }
            if !titles_match(&concept.title, title) {
                return None;
            }
            Some(SameDecision {
                id: *id,
                path: node.path.clone(),
                title: concept.title.clone(),
                standing: standing.to_owned(),
            })
        })
        .collect();
    let wanted = normalized_title(title);
    hits.sort_by(|a, b| {
        let rank = |hit: &SameDecision| {
            (
                hit.standing != "proposed",
                normalized_title(&hit.title) != wanted,
                hit.title.chars().count(),
            )
        };
        rank(a).cmp(&rank(b))
    });
    hits
}

/// Refuses a publication that adds a decision repeating a proposed or accepted one, unless
/// the new document supersedes that one or references it (the Keep both choice). A pending
/// version (`revises`, decision 8a7ff55c rule 5b) is the next text of a published decision, not
/// a new one, so it is never a repeat, even beside another pending version of the same one.
pub(super) fn duplicate_guard(
    base: &[(Uuid, String, String, ObjectRef)],
    files: &[File],
) -> AppResult<()> {
    let before: std::collections::BTreeSet<Uuid> = base.iter().map(|file| file.0).collect();
    let added: Vec<&File> = files
        .iter()
        .filter(|file| !before.contains(&file.id))
        .filter(|file| {
            okf::parse(&file.content).is_ok_and(|concept| {
                concept.kind.eq_ignore_ascii_case("decision")
                    && !concept.links.iter().any(|link| {
                        link.rel == okf::REVISES
                            && link
                                .target
                                .parse::<Uuid>()
                                .is_ok_and(|target| before.contains(&target))
                    })
            })
        })
        .collect();
    if added.is_empty() {
        return Ok(());
    }
    let graph = Graph::build(
        Uuid::nil(),
        files
            .iter()
            .map(|file| (file.id, file.path.clone(), file.content.clone()))
            .collect(),
    );
    for file in added {
        if let Some(existing) = repeated(&graph, file, &before) {
            return Err(AppError::Conflict(format!(
                "Decision \"{}\" ({}, document {}) is already {}. Nothing was published. For the same question and audience, revise document {} in place. An accepted decision stays effective until its pending version is accepted. When intent is ambiguous, offer Replace it or Keep both. For a distinct question, publish it with a references link to {}.",
                existing.title,
                existing.path,
                existing.id,
                existing.standing,
                existing.id,
                existing.id
            )));
        }
    }
    Ok(())
}

/// An already-published decision this new file repeats, when the new file does not name it.
fn repeated(
    graph: &Graph,
    file: &File,
    before: &std::collections::BTreeSet<Uuid>,
) -> Option<SameDecision> {
    let title = okf::parse(&file.content).ok()?.title;
    // Skip this file: its own title is the closest match, and it is not published yet.
    let existing = ranked_matches(graph, &title, Some(file.id))
        .into_iter()
        .next()?;
    if !before.contains(&existing.id) || names_existing(file, &existing) {
        return None;
    }
    Some(existing)
}

fn names_existing(file: &File, existing: &SameDecision) -> bool {
    let Ok(concept) = okf::parse(&file.content) else {
        return false;
    };
    let id = existing.id.to_string();
    concept.links.iter().any(|link| {
        (link.rel == "supersedes" || link.rel == "references")
            && (link.target == id || link.target == existing.path)
    })
}

#[cfg(test)]
mod tests {
    use super::super::{AppError, File, ObjectRef};
    use super::*;
    use serde_json::json;
    use uuid::Uuid;

    fn decision(title: &str, status: &str, extra: &str) -> String {
        format!(
            "---\ntype: decision\ntitle: '{title}'\nsupabuild:\n  status: {status}\n{extra}---\nBody\n"
        )
    }

    fn file(id: Uuid, path: &str, content: String) -> File {
        File {
            id,
            path: path.to_owned(),
            content,
        }
    }

    #[test]
    fn a_shorter_capture_title_matches_the_existing_proposal() {
        let proposed = Uuid::new_v4();
        let accepted = Uuid::new_v4();
        let graph = Graph::build(
            Uuid::nil(),
            vec![
                (
                    accepted,
                    "decisions/accepted.md".into(),
                    decision(
                        "Hold EU-Frankfurt at the 25% step through Resolve week",
                        "accepted",
                        "",
                    ),
                ),
                (
                    proposed,
                    "decisions/frankfurt.md".into(),
                    decision(
                        "Hold EU-Frankfurt at the 25% step through Resolve week",
                        "proposed",
                        "",
                    ),
                ),
            ],
        );
        let hit = find_same_decision(&graph, "Hold EU-Frankfurt").unwrap();
        assert_eq!(hit.id, proposed, "a proposal is the one to replace");
        assert_eq!(hit.standing, "proposed");
        assert!(find_same_decision(&graph, "Ship CSV export").is_none());
    }

    #[test]
    fn a_repeated_decision_is_refused_unless_it_replaces_or_sits_beside() {
        let old = Uuid::new_v4();
        let kept = file(
            old,
            "decisions/frankfurt.md",
            decision("Hold EU-Frankfurt at the 25% step", "proposed", ""),
        );
        let object: ObjectRef =
            serde_json::from_value(json!({"store":"s","key":"k","version":"v","sha256":"x"}))
                .unwrap();
        let base = [(old, kept.path.clone(), kept.content.clone(), object)];
        let repeat = file(
            Uuid::new_v4(),
            "decisions/again.md",
            decision("Hold EU-Frankfurt", "proposed", ""),
        );
        let refused = duplicate_guard(&base, &[kept.clone(), repeat]);
        assert!(
            matches!(&refused, Err(AppError::Conflict(message)) if message.contains(&old.to_string()) && message.contains("Replace it") && message.contains("Keep both")),
            "{refused:?}"
        );
        let replacing = file(
            Uuid::new_v4(),
            "decisions/again.md",
            decision(
                "Hold EU-Frankfurt",
                "proposed",
                &format!("  supersedes: {old}\n"),
            ),
        );
        assert!(duplicate_guard(&base, &[kept.clone(), replacing]).is_ok());
        let beside = file(
            Uuid::new_v4(),
            "decisions/again.md",
            decision(
                "Hold EU-Frankfurt",
                "proposed",
                &format!("  links:\n  - rel: references\n    target: {old}\n"),
            ),
        );
        assert!(duplicate_guard(&base, &[kept.clone(), beside]).is_ok());
        // An edit of an accepted decision becomes its pending version, with the same title.
        let pending = file(
            Uuid::new_v4(),
            "decisions/frankfurt-pending-0a1b2c3d.md",
            decision(
                "Hold EU-Frankfurt at the 25% step",
                "proposed",
                &format!("  revises: {old}\n"),
            ),
        );
        assert!(duplicate_guard(&base, &[kept.clone(), pending.clone()]).is_ok());
        // A second pending version of the same decision is not a repeat of the first.
        let second = file(
            Uuid::new_v4(),
            "decisions/frankfurt-pending-4e5f6a7b.md",
            decision(
                "Hold EU-Frankfurt at the 25% step",
                "proposed",
                &format!("  revises: {old}\n"),
            ),
        );
        let mut with_first = base.to_vec();
        with_first.push((
            pending.id,
            pending.path.clone(),
            pending.content.clone(),
            with_first[0].3.clone(),
        ));
        assert!(duplicate_guard(&with_first, &[kept, pending, second]).is_ok());
    }
}
