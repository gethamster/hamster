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

/// A partial replacement has to be unambiguous and quoted in the accepted
/// authority. Apply every instruction for this target together or leave it alone.
pub(super) fn reconcile(authority: &Node, target: &Node) -> Option<String> {
    explicit(authority, target).map(|(text, _)| text)
}

pub(super) fn explicit(authority: &Node, target: &Node) -> Option<(String, Vec<Value>)> {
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
    fn a_move_changes_reporting_and_keeps_the_reason_and_replacement() {
        let old = "It reports the sandbox lost, with the reason, and replaces it on Docker.";
        let new = "When the owner ends a sandbox to move its thread to Docker, it tells Studio that this end is a move to Docker, beside the usual reason.";
        let (graph, a, b) = decision_pair(old, new);
        let apply = |after| repair(&graph, &graph.nodes[&b], &graph.nodes[&a], "@1", after);
        let revised = "It tells Studio that this end is a move to Docker, with the reason, and replaces it on Docker.";
        assert!(apply(revised).unwrap().contains(revised));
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
    fn an_unambiguous_limit_can_change_without_discarding_its_neighbors() {
        let old = "Keep best matches first. There is no count cap. Open lesson files as needed.";
        let new = "Cap session-start lessons at ≤2 full lessons (≤2,400 chars) and ≤5 one-liners; 0 at start is normal when nothing strongly fits.";
        let (graph, a, b) = decision_pair(old, new);
        let apply = |before| repair(&graph, &graph.nodes[&b], &graph.nodes[&a], before, "@1");
        assert!(
            apply("@2")
                .unwrap()
                .contains(&old.replace("There is no count cap.", new))
        );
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
        let old = "For GET and HEAD, cache /v1 (public) for one hour.";
        let new = "For GET and HEAD, cache /v1 (public) for two hours.";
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
        let after = "Retry four times.";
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
        assert!(text.contains("1. Keep the old limit. Retry four times. Preserve this exception."));
        assert!(repair(&graph, source, target, "Use two retries.", after).is_some());
        assert!(repair(&graph, source, target, old, after).is_none());
        assert!(repair(&graph, source, target, "@1-2", "@1").is_none());
        for invalid in ["@1-2", "@3", "@0", "@2-1", "@1-9999"] {
            assert!(repair(&graph, source, target, "@1", invalid).is_none());
        }
        assert!(repair(&graph, target, source, "@1", "@1").is_none());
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
        let text =
            reconcile(&graph.nodes[&source], &graph.nodes[&target]).expect("explicit replacement");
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
            assert!(reconcile(&graph.nodes[&source], &graph.nodes[&target]).is_none());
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

/// Avoid constructing a whole preview for a candidate that will not fit
/// this window. The publication check repeats these tests on the exact text.
pub(super) fn has_quotes(target: &Node, source: &Node) -> bool {
    let (Some(t), Some(s)) = (&target.concept, &source.concept) else {
        return false;
    };
    sentences(&t.body)
        .into_iter()
        .any(|q| repairable(q) && quoted_rule(&t.body, q))
        && sentences(&s.body)
            .into_iter()
            .any(|q| !t.body.contains(q) && quoted_rule(&s.body, q))
}

/// A source may state several requirements together. We can cite it in
/// full, but never infer that a whole list of older requirements can go.
fn repairable(text: &str) -> bool {
    !text.contains(". ") && !text.contains([';', '；', '。']) && parts(text).next().is_some()
}

/// Keep separators outside each editable span. A path, a parenthesis or a
/// colon does not disqualify a sentence. Conjunctions in technical names
/// still allow changes elsewhere in the sentence, e.g. a new timeout for
/// "GET and HEAD". The validator compares the unchanged bytes on both sides.
fn parts(text: &str) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
    static BOUNDARY: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)[,，;；—–:：()&]|\s/\s|\b(?:and|or|but|nor|also|except|unless|while|whereas|plus|including|without|then)\b")
            .expect("valid clause boundaries")
    });
    let text = text.strip_suffix('.').unwrap_or(text);
    let mut start = 0;
    BOUNDARY
        .find_iter(text)
        .map(|m| m.range())
        .chain(std::iter::once(text.len()..text.len()))
        .filter_map(move |boundary| {
            let phrase = &text[start..boundary.start];
            let end = start + phrase.trim_end().len();
            let begin = end.saturating_sub(phrase.trim().len());
            start = boundary.end;
            (begin < end).then_some(begin..end)
        })
}

/// Chief can supply a whole new quotation, or propose a sentence with one
/// clause spliced in from the cited decision. Never trust its description of
/// what it kept. Derive every legal cut from the original, and verify that
/// the new words fill exactly one cut and form a complete source clause.
fn verified_rewrite(source: &str, before: &str, after: &str) -> bool {
    if !(12..=4096).contains(&after.len())
        || !after.ends_with('.')
        || after.contains(". ")
        || before == after
    {
        return false;
    }
    let whole = quoted_rule(source, after);
    let Some(inserted) = parts(before).find_map(|span| {
        let changed = after
            .strip_prefix(&before[..span.start])?
            .strip_suffix(&before[span.end..])?;
        (!changed.is_empty()).then_some(changed)
    }) else {
        return false;
    };
    if whole {
        return true;
    }
    if inserted.len() < 12 || parts(before).nth(1).is_none() {
        return false;
    }
    sentences(source).into_iter().any(|sentence| {
        quoted_rule(source, sentence)
            && sentence
                .trim_end_matches('.')
                .split(", ")
                .flat_map(|part| part.split("; "))
                .any(|clause| {
                    let first = |s: &str| s.chars().next().map(|c| c.to_ascii_lowercase());
                    first(clause) == first(inserted)
                        && clause.chars().skip(1).eq(inserted.chars().skip(1))
                })
    })
}

pub(super) fn passages(body: &str) -> String {
    let mut out = String::new();
    for (index, text) in sentences(body).iter().enumerate() {
        if quoted_rule(body, text) {
            let mark = if !repairable(text) {
                "!"
            } else if parts(text).nth(1).is_some() {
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
    if let Some(text) = reconcile(source, target) {
        return Some(text);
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
