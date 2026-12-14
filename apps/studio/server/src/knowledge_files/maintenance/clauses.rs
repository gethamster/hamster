//! A binding repair can quote existing authority, never generate new intent.
//! These optional instructions live in an accepted decision's own frontmatter.
//! They are checked against exact source and target bytes whenever they are used.
use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Replacement {
    document: Uuid,
    before: String,
    after: String,
}

fn accepted_at(node: &Node) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    let (meta, _) = okf::split(&node.content).ok()?;
    chrono::DateTime::parse_from_rfc3339(meta.get(okf::EXTENSION)?.get("decided_at")?.as_str()?)
        .ok()
}

fn later_authority(source: &Node, target: &Node) -> Option<bool> {
    let source_at = accepted_at(source)?;
    let (metadata, _) = okf::split(&target.content).ok()?;
    let prior = metadata
        .get(okf::EXTENSION)?
        .get("reconciled_authority_at")
        .and_then(serde_yaml::Value::as_str)
        .and_then(|v| chrono::DateTime::parse_from_rfc3339(v).ok());
    Some(source_at > accepted_at(target)? && prior.is_none_or(|prior| source_at >= prior))
}

fn record_authority(meta: &mut serde_yaml::Mapping, source: &Node) -> Option<()> {
    let ext = meta.get_mut(okf::EXTENSION)?.as_mapping_mut()?;
    ext.insert("reconciled_from".into(), source.id.to_string().into());
    ext.insert(
        "reconciled_authority_at".into(),
        accepted_at(source)?.to_rfc3339().into(),
    );
    Some(())
}

/// A later reference can discuss an entirely different rule. Only a valid
/// instruction replacing overlapping bytes of the original or of the cited
/// wording can displace an explicit replacement.
pub(super) fn explicit(
    graph: &graph::Graph,
    authority: &Node,
    target: &Node,
) -> Option<(String, Vec<Value>)> {
    let (text, quotes) = instructions(authority, target)?;
    let decided = accepted_at(authority)?;
    for later in graph
        .nodes
        .values()
        .filter(|node| node.content.contains("replaces_passages"))
    {
        if accepted_at(later).is_none_or(|at| at <= decided) {
            continue;
        }
        for (index, document) in [target, authority].into_iter().enumerate() {
            let Some((_, replacements)) = instructions(later, document) else {
                continue;
            };
            let body = &document.concept.as_ref()?.body;
            for replacement in replacements {
                let old = replacement[0].as_str()?;
                let start = body.find(old)?;
                for quote in &quotes {
                    let passage = quote[index].as_str()?;
                    if body
                        .match_indices(passage)
                        .any(|(pos, _)| pos < start + old.len() && start < pos + passage.len())
                    {
                        return None;
                    }
                }
            }
        }
    }
    Some((text, quotes))
}

/// A partial replacement has to be unambiguous and quoted in the accepted
/// authority. Apply every instruction for this target together or leave it alone.
fn instructions(authority: &Node, target: &Node) -> Option<(String, Vec<Value>)> {
    if authority.id == target.id
        || authority.concept.as_ref()?.status != Some(Status::Accepted)
        || target.concept.as_ref()?.status != Some(Status::Accepted)
        || !authority
            .concept
            .as_ref()?
            .kind
            .eq_ignore_ascii_case("decision")
        || !later_authority(authority, target)?
    {
        return None;
    }
    let (meta, source) = okf::split(&authority.content).ok()?;
    let changes: Vec<Replacement> =
        serde_yaml::from_value(meta.get(okf::EXTENSION)?.get("replaces_passages")?.clone()).ok()?;
    if changes.len() > 12 {
        return None;
    }
    let (mut target_meta, body) = okf::split(&target.content).ok()?;
    let mut edits = Vec::new();
    let mut quotes = Vec::new();
    for change in changes
        .into_iter()
        .filter(|change| change.document == target.id)
    {
        if change.before.trim().len() < 12
            || change.after.trim().len() < 12
            || change.before == change.after
            || !source.contains(&change.after)
            || change.before.len() > 4096
            || change.after.len() > 4096
        {
            return None;
        }
        let mut matches = body.match_indices(&change.before);
        let (start, matched) = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        quotes.push(json!([change.before, change.after]));
        edits.push((start, start + matched.len(), change.after));
    }
    if edits.is_empty() {
        return None;
    }
    edits.sort_by_key(|edit| edit.0);
    if edits.windows(2).any(|pair| pair[0].1 > pair[1].0) {
        return None;
    }
    let mut revised = body;
    for (start, end, after) in edits.into_iter().rev() {
        revised.replace_range(start..end, &after);
    }
    let note = format!(
        "Applied the passages replaced by {} ({}).",
        authority.concept.as_ref()?.title,
        authority.id
    );
    amend::noted(&target.content, &mut target_meta, Some(&note));
    record_authority(&mut target_meta, authority)?;
    Some((okf::compose(&target_meta, &revised).ok()?, quotes))
}

pub(super) fn targets(node: &Node) -> Vec<Uuid> {
    if node.concept.as_ref().and_then(|c| c.status) != Some(Status::Accepted) {
        return vec![];
    }
    let ids = || {
        let (meta, _) = okf::split(&node.content).ok()?;
        let values = meta
            .get(okf::EXTENSION)?
            .get("replaces_passages")?
            .as_sequence()?;
        (values.len() <= 12).then(|| {
            values
                .iter()
                .filter_map(|v| v.get("document")?.as_str()?.parse().ok())
                .collect()
        })
    };
    ids().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knowledge_files::graph::Graph;

    #[test]
    fn quote_must_be_unique_complete_and_operative() {
        let rule = "Keep exports for seven days.";
        assert!(quoted_rule(rule, rule));
        assert!(!quoted_rule(&format!("Unless archived, {rule}"), rule));
        assert!(!quoted_rule(&format!("## Examples\n{rule}"), rule));
        assert!(!quoted_rule(&format!("{rule} {rule}"), rule));
        assert!(!quoted_rule(&format!("```\n{rule}\n```"), rule));
    }

    fn decision_pair(old: &str, new: &str) -> (Graph, Uuid, Uuid) {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let target = format!(
            "---\ntype: decision\ntitle: Earlier\nsupabuild:\n  status: accepted\n  decided_at: '2026-11-01T00:00:00Z'\n---\n## Rules\n{old}\n"
        );
        let source = format!(
            "---\ntype: decision\ntitle: Later\nsupabuild:\n  status: accepted\n  decided_at: '2026-11-02T00:00:00Z'\n  links:\n  - rel: references\n    target: {a}\n---\n## Decision\n{new}\n"
        );
        let graph = Graph::build(
            Uuid::new_v4(),
            vec![(a, "old.md".into(), target), (b, "new.md".into(), source)],
        );
        (graph, a, b)
    }

    #[test]
    fn punctuation_and_qualifiers_never_license_a_whole_sentence_swap() {
        let new = "Keep exports for thirty days.";
        for old in [
            "Never delete audit logs! Keep exports for seven days.",
            "Can we skip review? No, keep exports for seven days.",
            "Say \"Keep exports for seven days.\" Never delete audit logs.",
            "Keep exports for seven days (see policy.) Never delete audit logs.",
            "Keep exports for seven days - never delete audit logs.",
            "Keep exports for seven days -- never delete audit logs.",
            "Keep exports for seven days if the account is on the free plan.",
            "Keep exports for seven days when legal hold is off.",
            "Keep exports for seven days so auditors can verify every download.",
            "Retry the upload twice before alerting the on-call engineer.",
            "Only admins may keep exports for seven days.",
            "Keep exports for seven days with encryption at rest.",
            "Never keep exports for more than seven days.",
            "Keep exports for seven days (never delete audit logs).",
            "Keep exports for seven days, and never delete audit logs.",
            "Keep exports for seven days + never delete audit logs.",
            "Keep exports for seven days / never delete audit logs.",
            "Keep exports for seven days... Never delete audit logs.",
            "Use short export names, e.g. no longer than seven characters.",
        ] {
            let (g, a, b) = decision_pair(old, new);
            for (before, after) in [("@1", "@1"), (old, new)] {
                assert!(
                    repair(&g, &g.nodes[&b], &g.nodes[&a], before, after).is_none(),
                    "{old}"
                );
            }
        }
        for (old, new) in [
            (
                "Cache GET and HEAD responses for one hour.",
                "Cache GET responses for two hours.",
            ),
            (
                "Reject missing or expired tokens after five minutes.",
                "Reject expired tokens after ten minutes.",
            ),
            (
                "Retry the upload twice before alerting the on-call engineer.",
                "Retry the upload once.",
            ),
            (
                "Keep exports for seven days.",
                "Keep exports for thirty hours.",
            ),
            (
                "Keep bucket 2 for seven days.",
                "Keep bucket 3 for thirty days.",
            ),
            (
                "It keeps only backups, and reports success.",
                "It keeps all backups, and reports success.",
            ),
        ] {
            assert!(!verified_rewrite(new, old, new), "{old}");
        }
    }

    #[test]
    fn changing_one_quantity_preserves_scope_units_and_exceptions() {
        for old in [
            "Keep exports for seven days.",
            "Store exports under /data/exports for seven days.",
            "Only admins may keep exports for seven days when legal hold is off.",
            "Keep exports for seven days with encryption at rest.",
            "Cache GET and HEAD responses for seven hours.",
            "Never keep exports for more than seven days.",
            "Keep exports for seven days + never delete audit logs.",
        ] {
            let new = old.replace("seven", "thirty");
            let (g, a, b) = decision_pair(old, &new);
            assert!(
                repair(&g, &g.nodes[&b], &g.nodes[&a], "@1", "@1")
                    .unwrap()
                    .contains(&new)
            );
        }
    }

    #[test]
    fn a_staged_splice_must_still_be_supported_at_the_end_of_the_chain() {
        let old = "It reports the sandbox lost, with the reason, and replaces it on Docker.";
        let proposed = "It reports a move to Docker, with the reason, and replaces it on Docker.";
        let accepted = "On retry, it reports a move to Docker, beside the usual reason.";
        let (g, a, b) = decision_pair(old, accepted);
        let apply = |g: &Graph| repair(g, &g.nodes[&b], &g.nodes[&a], "@1", proposed);
        assert!(apply(&g).is_some());
        let c = Uuid::new_v4();
        let d = Uuid::new_v4();
        let later = |id: Uuid, day: u8, body: &str| {
            format!(
                "---\ntype: decision\ntitle: Update\nsupabuild:\n  status: accepted\n  decided_at: '2026-11-{day:02}T00:00:00Z'\n  links:\n  - rel: references\n    target: {id}\n---\n## Decision\n{body}\n"
            )
        };
        let mut files = g
            .nodes
            .values()
            .map(|n| (n.id, n.path.clone(), n.content.clone()))
            .collect::<Vec<_>>();
        files.push((c, "next.md".into(), later(b, 3, accepted)));
        assert!(apply(&Graph::build(Uuid::new_v4(), files.clone())).is_some());
        files.push((
            d,
            "latest.md".into(),
            later(
                c,
                4,
                "On retry, it reports an interruption, beside the usual reason.",
            ),
        ));
        let graph = Graph::build(Uuid::new_v4(), files);
        assert!(apply(&graph).is_none());
        assert!(note(&graph, &graph.nodes[&b], &graph.nodes[&a], "@1", "?@1").is_ok());
    }

    #[test]
    fn a_move_changes_reporting_and_keeps_the_reason_and_replacement() {
        let old = "It reports the sandbox lost, with the reason, and replaces it on Docker.";
        let new = "When the owner ends a sandbox to move its thread to Docker, it tells Studio that this end is a move to Docker, beside the usual reason.";
        let (graph, a, b) = decision_pair(
            old,
            &format!("{new} Studio records a move instead of a loss."),
        );
        let apply = |after| repair(&graph, &graph.nodes[&b], &graph.nodes[&a], "@1", after);
        let revised = "It tells Studio that this end is a move to Docker, with the reason, and replaces it on Docker.";
        assert!(apply(revised).unwrap().contains(revised));
        // Chief may cite the explanation, while another passage supplies the clause.
        let refusal = note(&graph, &graph.nodes[&b], &graph.nodes[&a], "@1", "?@2").unwrap_err();
        assert!(matches!(refusal, AppError::Invalid(message) if message.contains(revised)));
        for bad in [
            "@1",
            new,
            "It tells Studio that this end is a move to Docker, and replaces it on Docker.",
            "It tells Studio that this end is a move to Docker, with the reason.",
            "It tells Studio that this end is a move to Docker, with the reason, and replaces it elsewhere.",
            "It says this is a move, with the reason, and replaces it on Docker.",
            "It tells Studio that this end is a move, with the reason, and replaces it on Docker.",
        ] {
            assert!(apply(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn a_quantity_correction_takes_precedence_over_a_note() {
        let new = "Keep exports for thirty days.";
        let (g, a, b) = decision_pair(
            "Keep exports for seven days.",
            &format!("Retention changes this month. {new}"),
        );
        for after in ["?@1", "?@2"] {
            let refusal = note(&g, &g.nodes[&b], &g.nodes[&a], "@1", after).unwrap_err();
            assert!(matches!(refusal, AppError::Invalid(message) if message.contains(new)));
        }
    }

    #[test]
    fn a_new_policy_is_not_a_quantity_substitution() {
        let old = "Keep best matches first. There is no count cap. Open lesson files as needed.";
        let new = "Cap session-start lessons at ≤2 full lessons (≤2,400 chars) and ≤5 one-liners; 0 at start is normal when nothing strongly fits.";
        let (graph, a, b) = decision_pair(old, new);
        let apply = |before| repair(&graph, &graph.nodes[&b], &graph.nodes[&a], before, "@1");
        assert!(apply("@2").is_none());
        assert!(apply("@1-3").is_none());
        assert!(apply(old).is_none());
    }

    #[test]
    fn no_repairable_target_means_no_candidate() {
        let old = "Try the first path; leave exports untouched.";
        let new = "Try the new path.";
        let (graph, a, b) = decision_pair(old, new);
        assert!(!has_quotes(&graph.nodes[&a], &graph.nodes[&b]));
        assert!(repair(&graph, &graph.nodes[&b], &graph.nodes[&a], "@1", "@1").is_none());
        for text in [
            "Try the first path (leave exports untouched).",
            "Try the first path & leave exports untouched.",
            "Try the first path and leave exports untouched.",
            "Try the first path: leave exports untouched.",
        ] {
            assert!(repairable(text));
            assert!(!verified_rewrite(new, text, new));
        }
        let old = "For GET and HEAD, cache /v1 (public) for seven days.";
        let new = "For GET and HEAD, cache /v1 (public) for ten days.";
        let (graph, a, b) = decision_pair(old, new);
        assert!(has_quotes(&graph.nodes[&a], &graph.nodes[&b]));
        assert!(
            repair(&graph, &graph.nodes[&b], &graph.nodes[&a], "@1", "@1")
                .unwrap()
                .contains(new)
        );
    }

    #[test]
    fn references_resolve_only_to_valid_quotes_in_the_selected_document() {
        let old = "Keep the old limit. Use two retries.";
        let after = "Use four retries.";
        let (graph, a, b) = decision_pair(
            &format!("1. {old} Preserve this exception.\n## Examples\nIgnore this sentence."),
            &format!("{after}\nKeep all exceptions."),
        );
        let target = &graph.nodes[&a];
        let source = &graph.nodes[&b];
        let quotes = passages(&target.concept.as_ref().unwrap().body);
        assert_eq!(
            quotes,
            "@1 Keep the old limit.\n@2 Use two retries.\n@3 Preserve this exception.\n"
        );
        let text = repair(&graph, source, target, "@2", "@1").unwrap();
        assert!(text.contains("1. Keep the old limit. Use four retries. Preserve this exception."));
        assert!(repair(&graph, source, target, "Use two retries.", after).is_some());
        assert!(repair(&graph, source, target, old, after).is_none());
        assert!(repair(&graph, source, target, "@1-2", "@1").is_none());
        for invalid in ["@1-2", "@3", "@0", "@2-1", "@1-9999"] {
            assert!(repair(&graph, source, target, "@1", invalid).is_none());
        }
        assert!(repair(&graph, target, source, "@1", "@1").is_none());
    }

    #[test]
    fn explicit_edit_survives_a_citation_but_not_an_overlapping_replacement() {
        let [a, b, c] = [1, 2, 3].map(Uuid::from_u128);
        let earlier = "Keep exports for seven days.";
        let proposed = "Keep exports for thirty days.";
        let unrelated = "Keep the audit trail.";
        let revision = |document: Uuid, before: &str, after: &str| {
            format!(
                "  replaces_passages:\n  - document: {document}\n    before: '{before}'\n    after: '{after}'\n"
            )
        };
        let decision = |day, meta: String, body: &str| {
            format!(
                "---\ntype: decision\ntitle: Retention\nsupabuild:\n  status: accepted\n  decided_at: '2026-11-0{day}T00:00:00Z'\n{meta}---\n## Decision\n{body}\n"
            )
        };
        let apply = |extra: String| {
            let graph = Graph::build(
                Uuid::new_v4(),
                vec![
                    (a, "original.md".into(), decision(1, String::new(), earlier)),
                    (
                        b,
                        "replacement.md".into(),
                        decision(
                            2,
                            revision(a, earlier, proposed),
                            &format!("{proposed} {unrelated}"),
                        ),
                    ),
                    (
                        c,
                        "later.md".into(),
                        decision(
                            3,
                            format!("  links:\n  - rel: references\n    target: {b}\n{extra}"),
                            "Keep exports for sixty days. Archive the audit trail.",
                        ),
                    ),
                ],
            );
            repair(&graph, &graph.nodes[&b], &graph.nodes[&a], "", "")
        };
        assert!(apply(String::new()).unwrap().contains(proposed));
        assert!(
            apply(revision(b, unrelated, "Archive the audit trail."))
                .unwrap()
                .contains(proposed)
        );
        for (document, passage) in [(a, earlier), (b, proposed), (b, "for thirty days.")] {
            assert!(apply(revision(document, passage, "Keep exports for sixty days.")).is_none());
        }
        assert!(apply(revision(b, proposed, "A fabricated replacement.")).is_some());
    }

    #[test]
    fn a_named_policy_conflict_can_reach_a_reader_without_becoming_an_edit() {
        assert_eq!(excerpt("Use `code` here."), "Use  code  here.");
        for (old, context, new) in [
            (
                "There is no count cap.",
                "Replaces from `old`: the unbounded list.",
                "Cap the list at two lessons; show up to five more titles.",
            ),
            (
                "The signal is a row Releases writes to Studio when that build succeeds.",
                "`old` was accepted but not built. The receipt does not exist.",
                "A release watcher reads recent builds outside the event sweep.",
            ),
        ] {
            let (graph, a, b) = decision_pair(old, &format!("{new}\n## Context\n{context}"));
            let (source, target) = (&graph.nodes[&b], &graph.nodes[&a]);
            assert!(has_quotes(target, source));
            assert!(repair(&graph, source, target, "@1", "@1").is_none());
            let text = note(&graph, source, target, "@1", "?@1").unwrap();
            assert!(text.contains(old) && text.contains(new) && text.contains("left unchanged"));
            for (before, after) in [
                ("@1", "@1"),
                ("@1", "?@9"),
                ("@1", "?@1-2"),
                ("invented", "?@1"),
            ] {
                assert!(note(&graph, source, target, before, after).is_err());
            }
            assert!(note(&graph, target, source, "@1", "?@1").is_err());
        }
        let (graph, a, b) = decision_pair(
            "There is no count cap.",
            "See `old` for the current limit.\nKeep the existing retention policy.",
        );
        assert!(!has_quotes(&graph.nodes[&a], &graph.nodes[&b]));
    }

    #[test]
    fn newer_authority_changes_only_the_named_clause() {
        let target = Uuid::new_v4();
        let source = Uuid::new_v4();
        let before = "Serve up to eight qualifying lessons.";
        let after = "Serve every qualifying lesson, including the ninth.";
        let old = format!(
            "---\ntype: decision\ntitle: Serving lessons\nsupabuild:\n  status: accepted\n  decided_at: '2026-10-10T00:00:00Z'\n---\n{before} Keep the delivery excerpt short.\n"
        );
        let authority = format!(
            "---\ntype: decision\ntitle: Remove the count ceiling\nsupabuild:\n  status: accepted\n  decided_at: '2026-10-11T00:00:00Z'\n  replaces_passages:\n  - document: {target}\n    before: '{before}'\n    after: '{after}'\n---\n{after}\n"
        );
        let graph = Graph::build(
            Uuid::new_v4(),
            vec![
                (source, "decision/later.md".into(), authority.clone()),
                (target, "decision/earlier.md".into(), old.clone()),
            ],
        );
        let text = explicit(&graph, &graph.nodes[&source], &graph.nodes[&target])
            .expect("explicit replacement")
            .0;
        assert!(text.contains(&format!("{after} Keep the delivery excerpt short.")));
        assert!(!text.contains(before));
        for obsolete in [
            old.replace(before, after),
            old.replace(before, &format!("{before} {before}")),
            old.replace("2026-10-10", "2026-10-12"),
        ] {
            let graph = Graph::build(
                Uuid::new_v4(),
                vec![
                    (source, "decision/later.md".into(), authority.clone()),
                    (target, "decision/earlier.md".into(), obsolete),
                ],
            );
            assert!(explicit(&graph, &graph.nodes[&source], &graph.nodes[&target]).is_none());
        }
    }
}

/// Older decisions did not carry passage instructions. Consider an inference
/// only when a later accepted decision names this exact earlier record.
pub(super) fn linked_authority(graph: &graph::Graph, newer: &Node, earlier: &Node) -> bool {
    let (Some(newer_at), Some(earlier_at)) = (accepted_at(newer), accepted_at(earlier)) else {
        return false;
    };
    graph.status(newer.id) == Some(Status::Accepted)
        && graph.status(earlier.id) == Some(Status::Accepted)
        && newer
            .concept
            .as_ref()
            .is_some_and(|c| c.kind.eq_ignore_ascii_case("decision"))
        && newer_at > earlier_at
        && later_authority(newer, earlier) == Some(true)
        && graph
            .outgoing(newer.id)
            .any(|e| e.to == earlier.id && e.rel == "references")
}

// Both the preview and the final validator use the same operative sections.
fn operative_lines(body: &str) -> impl Iterator<Item = &str> {
    let mut fenced = false;
    let mut operative = true;
    body.lines().filter_map(move |line| {
        let text = line.trim();
        if text.starts_with("```") || text.starts_with("~~~") {
            fenced = !fenced;
            return None;
        }
        if fenced {
            return None;
        }
        if text.starts_with('#') {
            let heading = text.trim_start_matches('#').trim().to_ascii_lowercase();
            operative = matches!(
                heading.as_str(),
                "decision" | "rules" | "guidance" | "what changes" | "accepted guidance"
            );
            return None;
        }
        if !operative || text.starts_with(['|', '>']) || text.contains('`') {
            return None;
        }
        Some(text)
    })
}

/// Verify the quote Chief supplied against the complete document. Do not
/// require a particular section heading or limit a review to the first lines.
/// A sentence cannot be taken out of an exception, code block or example.
fn quoted_rule(body: &str, quote: &str) -> bool {
    if !(12..=4096).contains(&quote.len())
        || !quote.ends_with('.')
        || body.matches(quote).count() != 1
    {
        return false;
    }
    for text in operative_lines(body) {
        if let Some((left, right)) = text.split_once(quote) {
            return (matches!(left, "" | "- " | "* ") || left.ends_with(". "))
                && (right.is_empty() || right.starts_with(' '));
        }
    }
    false
}

/// Number sentences in source order, preserving the exact boundaries accepted
/// by quoted_rule. A range can recover a multi-sentence rule on the same line.
fn sentences(body: &str) -> Vec<&str> {
    let mut result = Vec::new();
    for line in operative_lines(body) {
        let mut rest = line
            .strip_prefix("- ")
            .or_else(|| line.strip_prefix("* "))
            .unwrap_or(line);
        while let Some((sentence, tail)) = rest.split_once(". ") {
            // A numbered list marker is not part of the rule.
            if !sentence.bytes().all(|b| b.is_ascii_digit()) {
                result.push(&rest[..=sentence.len()]);
            }
            rest = tail;
        }
        if rest.ends_with('.') {
            result.push(rest);
        }
    }
    result
}

/// A decision can explicitly displace a prior policy without specifying
/// a safe edit. Use this only to nominate a pair for Chief, never to
/// establish a conflict, post a comment or authorize a replacement.
pub(super) fn displacement<'a>(target: &Node, source: &'a Node) -> Option<&'a str> {
    static SIGNAL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)\b(replaces|supersedes|overrides|withdraws|revokes|no longer applies|does not exist|never implemented|not (built|implemented|supported))\b")
            .expect("valid displacement signals")
    });
    let id = target.id.to_string();
    let stem = std::path::Path::new(&target.path).file_stem()?.to_str()?;
    source.concept.as_ref()?.body.lines().find(|line| {
        SIGNAL.is_match(line)
            && line
                .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
                .any(|name| name == id || name == &id[..8] || name == stem)
    })
}

/// A question mark on the newer reference requests a document note, never
/// a write to the rule. Only display quotes resolved by Studio, never
/// arbitrary markdown from a proposal or untrusted document.
pub(super) fn note(
    graph: &graph::Graph,
    source: &Node,
    target: &Node,
    before: &str,
    after: &str,
) -> AppResult<String> {
    let invalid_note = || {
        invalid(
            "For a note, cite one conflicting older passage and one newer passage, for example @2 and ?@3. Skip uncertain conflicts.",
        )
    };
    let older = target.concept.as_ref().ok_or_else(invalid_note)?;
    let newer = source.concept.as_ref().ok_or_else(invalid_note)?;
    let quote = |body: &str, reference: &str| {
        reference.strip_prefix('@')?.parse::<usize>().ok()?;
        let text = resolve(body, reference)?;
        (quoted_rule(body, &text) && !text.contains(". ")).then_some(text)
    };
    let old = quote(&older.body, before).ok_or_else(invalid_note)?;
    let new = after
        .strip_prefix('?')
        .and_then(|r| quote(&newer.body, r))
        .ok_or_else(invalid_note)?;
    if !linked_authority(graph, source, target)
        || old == new
        || older.body.contains(&new)
        || instructions(source, target).is_some()
    {
        return Err(invalid_note());
    }
    if let Some(revised) = correction(graph, source, target, &old) {
        return Err(invalid(&format!(
            "A correction is available for {before} in {}. Resubmit all changes with this repair's after set to {}.",
            target.id,
            json!(revised)
        )));
    }
    Ok(format!(
        "This rule may be out of date. It still says `{}`\n\nThe later accepted decision `{}` says `{}`\n\nPlease review the surrounding guidance. Replacing the whole sentence could remove a condition or leave conflicting instructions, so the wording was left unchanged.",
        excerpt(&old),
        excerpt(&newer.title),
        excerpt(&new)
    ))
}

fn excerpt(s: &str) -> String {
    let mut text: String = s.chars().take(1000).collect();
    if text.len() < s.len() {
        text.push('…');
    }
    text.replace(['`', '\r', '\n'], " ")
}

/// The passage that explains a conflict need not contain the replacement.
/// Search the same decision for a correction to the cited rule, then run the
/// publication validator, including the check for later authority.
fn correction(graph: &graph::Graph, source: &Node, target: &Node, old: &str) -> Option<String> {
    if !repairable(old) {
        return None;
    }
    let body = &source.concept.as_ref()?.body;
    let passes = |after: &str| repair(graph, source, target, old, after).is_some();
    let evidence = sentences(body);
    if let Some(sentence) = evidence
        .iter()
        .find(|s| quantity_change(old, s) && passes(s))
    {
        return Some((*sentence).to_owned());
    }
    for (span, subject) in splice_candidates(old) {
        for clause in evidence.iter().flat_map(|s| clauses(s)) {
            if !clause
                .split_once(' ')
                .is_some_and(|(word, _)| word.eq_ignore_ascii_case(subject))
            {
                continue;
            }
            // Preserve the initial case of the old subject.
            let mut revised = old.to_owned();
            revised.replace_range(span.start + 1..span.end, &clause[1..]);
            if passes(&revised) {
                return Some(revised);
            }
        }
    }
    None
}

/// Avoid constructing a whole preview for a candidate that will not fit
/// this window. The publication check repeats these tests on the exact text.
pub(super) fn has_quotes(target: &Node, source: &Node) -> bool {
    let (Some(t), Some(s)) = (&target.concept, &source.concept) else {
        return false;
    };
    let evidence: Vec<_> = sentences(&s.body)
        .into_iter()
        .filter(|q| !t.body.contains(q) && quoted_rule(&s.body, q))
        .collect();
    let review_only = displacement(target, source).is_some();
    !evidence.is_empty()
        && sentences(&t.body).into_iter().any(|q| {
            quoted_rule(&t.body, q)
                && (review_only
                    || (repairable(q)
                        && (splice_candidates(q).next().is_some()
                            || evidence.iter().any(|new| quantity_change(q, new)))))
        })
}

/// Neither lists nor ranges are eligible inferred edits.
fn repairable(text: &str) -> bool {
    !text.contains(". ") && !text.contains([';', '；', '。'])
}

/// Without a proven cut, only a change of one quantity is safe. Match a
/// whole token on both sides so neither a modifier nor a unit can disappear.
fn quantity_change(before: &str, after: &str) -> bool {
    static NUMBER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"\b(?:[0-9]+|zero|one|two|three|four|five|six|seven|eight|nine|ten|eleven|twelve|thirteen|fourteen|fifteen|sixteen|seventeen|eighteen|nineteen|twenty|thirty|forty|fifty|sixty|seventy|eighty|ninety|once|twice)\b")
            .expect("valid quantities")
    });
    NUMBER
        .find_iter(before)
        .zip(NUMBER.find_iter(after))
        .any(|(old, new)| {
            old.as_str() != new.as_str()
                && before[..old.start()] == after[..new.start()]
                && before[old.end()..] == after[new.end()..]
        })
}

/// Commas can isolate a clause, but punctuation, a qualifier, or a
/// conjunction inside the cut is not evidence that it can be removed.
/// Only splice a simple affirmative clause with the same subject. Other
/// forms need a precise replacement instruction from an accepted decision.
fn splice_candidates(before: &str) -> impl Iterator<Item = (std::ops::Range<usize>, &str)> {
    static SIMPLE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^([A-Za-z]+) [a-z]+s (?:the |a |an )?[a-z]+(?: [a-z]+)?$")
            .expect("simple clause")
    });
    static QUALIFIER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)\b(?:if|when|so|before|after|with|without|only|never|not|no|always|until|unless|while|except|for|by|under|over|once|then|also|and|or|but|nor|including|plus|whereas|during|on|at|in|to|from)\b").expect("qualifiers")
    });
    let text = before.strip_suffix('.').unwrap_or(before);
    let separated = text.contains(", ");
    let mut offset = 0;
    text.split(", ").filter_map(move |clause| {
        let start = offset;
        let end = start + clause.len();
        offset = end + 2;
        if !separated || QUALIFIER.is_match(clause) {
            return None;
        }
        let subject = SIMPLE.captures(clause)?.get(1)?.as_str();
        Some((start..end, subject))
    })
}

fn splice<'a>(before: &str, after: &'a str) -> Option<&'a str> {
    splice_candidates(before).find_map(|(span, subject)| {
        let inserted = after
            .strip_prefix(&before[..span.start])?
            .strip_suffix(&before[span.end..])?;
        (inserted.len() >= 12 && inserted.split_once(' ')?.0.eq_ignore_ascii_case(subject))
            .then_some(inserted)
    })
}

fn clauses(sentence: &str) -> impl Iterator<Item = &str> {
    sentence
        .trim_end_matches('.')
        .split(", ")
        .flat_map(|part| part.split("; "))
}

fn quoted_clause(source: &str, inserted: &str) -> bool {
    sentences(source).into_iter().any(|sentence| {
        quoted_rule(source, sentence)
            && clauses(sentence).any(|clause| {
                let first = |s: &str| s.chars().next().map(|c| c.to_ascii_lowercase());
                first(clause) == first(inserted)
                    && clause.chars().skip(1).eq(inserted.chars().skip(1))
            })
    })
}

fn verified_rewrite(source: &str, before: &str, after: &str) -> bool {
    if !(12..=4096).contains(&after.len())
        || !after.ends_with('.')
        || after.contains(". ")
        || before == after
    {
        return false;
    }
    (quantity_change(before, after) && quoted_rule(source, after))
        || splice(before, after).is_some_and(|inserted| quoted_clause(source, inserted))
}

/// Follow references and explicit replacements to the ends of every
/// accepted branch. If later evidence no longer states the proposed rule,
/// defer. A newer decision can itself be cited when it names the target.
fn current(graph: &graph::Graph, source: &Node, supports: impl Fn(&str) -> bool) -> bool {
    let instructions: Vec<_> = graph
        .nodes
        .values()
        .filter(|n| n.content.contains("replaces_passages"))
        .flat_map(|n| targets(n).into_iter().map(move |target| (target, n.id)))
        .collect();
    let mut pending = vec![source.id];
    let mut seen = HashSet::new();
    while let Some(id) = pending.pop() {
        if !seen.insert(id) {
            continue;
        }
        let mut leaf = true;
        let later = graph
            .incoming(id)
            .filter(|e| e.rel == "references")
            .map(|e| e.from)
            .chain(
                instructions
                    .iter()
                    .filter(|(target, _)| *target == id)
                    .map(|(_, newer)| *newer),
            );
        for newer in later {
            let node = &graph.nodes[&newer];
            if node
                .concept
                .as_ref()
                .is_some_and(|c| c.kind.eq_ignore_ascii_case("decision"))
                && graph.status(newer) == Some(Status::Accepted)
                && later_authority(node, &graph.nodes[&id]) == Some(true)
            {
                leaf = false;
                pending.push(newer);
            }
        }
        if leaf
            && id != source.id
            && !graph.nodes[&id]
                .concept
                .as_ref()
                .is_some_and(|c| supports(&c.body))
        {
            return false;
        }
    }
    true
}

pub(super) fn passages(body: &str) -> String {
    let mut out = String::new();
    for (index, text) in sentences(body).iter().enumerate() {
        if quoted_rule(body, text) {
            let mark = if !repairable(text) {
                "!"
            } else if text.contains(", ") {
                "~"
            } else {
                ""
            };
            out.push_str(&format!("{mark}@{} {text}\n", index + 1));
        }
    }
    out
}

fn resolve(body: &str, value: &str) -> Option<String> {
    let Some(reference) = value.strip_prefix('@').filter(|_| !value.ends_with('.')) else {
        return Some(value.to_owned());
    };
    let (start, end) = reference.split_once('-').unwrap_or((reference, reference));
    let first = start.parse::<usize>().ok()?.checked_sub(1)?;
    let last = end.trim_start_matches('@').parse::<usize>().ok()?;
    let sentences = sentences(body);
    let range = sentences.get(first..last)?;
    if range.is_empty()
        || range.iter().map(|s| s.len()).sum::<usize>() > 4096
        || range.iter().any(|text| !quoted_rule(body, text))
    {
        return None;
    }
    Some(range.join(" "))
}

pub(super) fn repair(
    graph: &graph::Graph,
    source: &Node,
    target: &Node,
    before: &str,
    after: &str,
) -> Option<String> {
    if targets(source).contains(&target.id) {
        return explicit(graph, source, target).map(|(text, _)| text);
    }
    let s = source.concept.as_ref()?;
    let t = target.concept.as_ref()?;
    let before = resolve(&t.body, before)?;
    let after = resolve(&s.body, after)?;
    if !linked_authority(graph, source, target)
        || !repairable(&before)
        || !quoted_rule(&t.body, &before)
        || !verified_rewrite(&s.body, &before, &after)
        || t.body.contains(&after)
        || !current(graph, source, |body| {
            verified_rewrite(body, &before, &after)
        })
    {
        return None;
    }
    let (mut meta, body) = okf::split(&target.content).ok()?;
    let note = format!(
        "Updated the quoted rule from the later accepted decision {} ({}).",
        s.title, source.id
    );
    amend::noted(&target.content, &mut meta, Some(&note));
    record_authority(&mut meta, source)?;
    okf::compose(&meta, &body.replacen(&before, &after, 1)).ok()
}
