//! A wording fix to a published document, from a person's own agent, with no Chief turn.
//! The edits apply to the document's body, and a new title to its title, at the exact revision
//! the caller read, all or none. The amendment's reason is that version's change note
//! (`okf::CHANGE_NOTE`); the document's rationale stays as written (decision 8712dcff). An accepted document amended by someone who may approve it gets the fix as a new
//! version in place; anyone else's fix becomes its pending version (`pending_version`), and the
//! accepted text stays current until a person accepts it (decision 8a7ff55c, rule 5). A
//! proposal is amended in place and stays proposed. All publish under the person's own edit
//! permission (`publish`), so `proposedBy` names them.
use super::*;
use serde_yaml::Value as Yaml;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Amend {
    operation_id: String,
    id: Uuid,
    /// The exact published revision the caller read; must still be the head.
    revision: Uuid,
    /// The amendment as JSON: `{"rationale": .., "title": .., "edits": [..]}` ([`Amendment`]).
    amendment: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Amendment {
    rationale: String,
    /// A new title, for a title fix.
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    edits: Vec<Edit>,
}

/// One targeted edit: exact `old` text, or a whole `section` by its heading line, to `new`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    #[serde(default)]
    old: Option<String>,
    #[serde(default)]
    section: Option<String>,
    new: String,
}

/// Most edits one amendment may carry.
const MAX_EDITS: usize = 50;

pub(super) async fn amend(
    state: &AppState,
    grant: &Authority<'_>,
    input: Amend,
    storage: &Storage,
) -> AppResult<Value> {
    authorize(state, grant, "edit").await?;
    // Before any edit is checked against the text, so a refusal can't tell what it holds.
    authorize_file(state, grant, input.id, "read").await?;
    crate::integrations::operations::validate_operation(&input.operation_id)?;
    let amendment: Amendment = serde_json::from_str(&input.amendment).map_err(|_| {
        invalid(r###"Give the amendment as JSON: {"rationale":"why","title":"new title (optional)","edits":[{"old":"exact text","new":"new text"},{"section":"## Heading","new":"## Heading\n\nnew section"}]}."###)
    })?;
    let rationale = amendment.rationale.trim();
    if rationale.is_empty() {
        return Err(invalid("Give a short rationale: why the text changes."));
    }
    let title = amendment
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty());
    if amendment.edits.len() > MAX_EDITS || (amendment.edits.is_empty() && title.is_none()) {
        return Err(invalid("Give a new title, or 1 to 50 edits, or both."));
    }
    let snapshot = load_unchecked(state, grant.project_id, Some(input.revision), storage).await?;
    let (id, path, content, _) = snapshot
        .files
        .iter()
        .find(|f| f.0 == input.id)
        .ok_or(AppError::NotFound)?;
    let status = okf::parse(content).ok().and_then(|c| c.status);
    let file = match status {
        // A wording fix by someone who may approve is a new version of the accepted document.
        // It keeps the decision's record, so it is written as a decision is, not published.
        Some(okf::Status::Accepted) if may_approve(state, grant, *id).await? => {
            let content = amended(content, title, &amendment.edits, rationale)?;
            return in_place(
                state,
                grant,
                &input.operation_id,
                input.revision,
                (id, path),
                content,
                storage,
            )
            .await;
        }
        // Anyone else's becomes a pending version: the accepted text stays until it is accepted.
        Some(okf::Status::Accepted) => {
            let amended = amended(content, title, &amendment.edits, rationale)?;
            let (meta, body) = okf::split(&amended).map_err(invalid)?;
            pending_version(
                grant.project_id,
                &input.operation_id,
                *id,
                path,
                meta,
                &body,
            )?
        }
        Some(okf::Status::Proposed) => File {
            id: *id,
            path: path.clone(),
            content: amended(content, title, &amendment.edits, rationale)?,
        },
        None => {
            return Err(AppError::Conflict(format!(
                "This document is reference text, so nothing supersedes it. If you wrote it, change it with update knowledge/{id}?key=<key>&revision=<revision> and its full new content; otherwise change it through Chief. Nothing changed."
            )));
        }
        Some(other) => {
            return Err(AppError::Conflict(format!(
                "This document is {}: it no longer applies and can't be amended. Amend the document that replaced it. Nothing changed.",
                other.as_str()
            )));
        }
    };
    let publication = Publish {
        operation_id: input.operation_id,
        expected_revision: Some(input.revision),
        files: None,
        changed: Some(vec![file.clone()]),
        removed: None,
        topic_optional: false,
    };
    let published = publish(state, grant, publication, storage).await?;
    let mut receipt =
        json!({"documentId":file.id,"path":file.path,"revision":published["revision"]});
    if file.id != *id {
        receipt["revises"] = json!(id);
    }
    Ok(receipt)
}

/// Writes `content` into the accepted document `file` as its next version, which stays accepted,
/// as a decision is written rather than published so it keeps the decision's record. The
/// document's thread records the change with its note (`record_amendment`).
pub(super) async fn in_place(
    state: &AppState,
    grant: &Authority<'_>,
    operation: &str,
    read: Uuid,
    (id, path): (&Uuid, &String),
    content: String,
    storage: &Storage,
) -> AppResult<Value> {
    let snapshot = load_unchecked(state, grant.project_id, Some(read), storage).await?;
    let before = snapshot
        .files
        .iter()
        .find(|f| f.0 == *id)
        .map(|f| f.2.clone())
        .unwrap_or_default();
    let mut tx = state.pool.begin().await?;
    let (revision, replayed) = apply_system_tx(
        state,
        &mut tx,
        grant.project_id,
        grant.actor_id,
        operation,
        Some(read),
        vec![(*id, path.clone(), content.clone())],
        storage,
    )
    .await?;
    if !replayed {
        record_amendment(
            state,
            &mut tx,
            grant,
            (read, revision),
            *id,
            (&before, &content),
            storage,
        )
        .await?;
    }
    tx.commit().await?;
    if !replayed {
        crate::chat::unfurl::mark_dirty(&state.pool, "knowledge", *id).await;
    }
    Ok(json!({"documentId":id,"path":path,"revision":revision}))
}

/// Whether the caller may decide `document`, so a wording fix applies to it in place. An
/// agent acts on the member's own approve permission, as a decision over MCP does.
pub(super) async fn may_approve(
    state: &AppState,
    grant: &Authority<'_>,
    document: Uuid,
) -> AppResult<bool> {
    let member = match grant.grant {
        Some(agent) => acceptance::member_may(state, agent, "approve")
            .await?
            .is_some(),
        None => authorize(state, grant, "approve").await.is_ok(),
    };
    Ok(member
        && authorize_file(state, grant, document, "approve")
            .await
            .is_ok())
}

/// A pending version of the accepted document `source`: a proposal at a path of its own,
/// marked `revises: <source>`, that accepting writes into `source` (`acceptance`). `meta` is
/// the new version's frontmatter, its change note already set (`noted`); what only a decision
/// writes, and any `supersedes`, is dropped. The id comes from the key, so a retry publishes the
/// same pending version.
pub(super) fn pending_version(
    project: Uuid,
    operation: &str,
    source: Uuid,
    source_path: &str,
    mut meta: serde_yaml::Mapping,
    body: &str,
) -> AppResult<File> {
    let id = replacement_id(project, operation);
    acceptance::strip_lifecycle(&mut meta, false);
    if meta.contains_key("id") {
        meta.insert("id".into(), Yaml::String(id.to_string()));
    }
    let mut ext = extension(&meta);
    ext.remove("supersedes");
    ext.insert("status".into(), Yaml::String("proposed".into()));
    ext.insert(okf::REVISES.into(), Yaml::String(source.to_string()));
    if let Some(Yaml::Sequence(links)) = ext.get_mut("links") {
        links.retain(|link| {
            !matches!(
                link.get("rel").and_then(Yaml::as_str),
                Some("supersedes" | okf::REVISES)
            )
        });
    }
    meta.insert(okf::EXTENSION.into(), Yaml::Mapping(ext));
    Ok(File {
        id,
        path: replacement_path(source_path, id),
        content: okf::compose(&meta, body).map_err(invalid)?,
    })
}

/// The replacement's stable ID, derived from the key so a retry publishes the same document.
fn replacement_id(project: Uuid, operation: &str) -> Uuid {
    let hash = Sha256::digest(format!("knowledge.amend:{project}:{operation}"));
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&hash[..16]);
    uuid::Builder::from_random_bytes(bytes).into_uuid()
}

/// `decisions/x.md` becomes `decisions/x-pending-<8 hex of the new id>.md`.
fn replacement_path(path: &str, id: Uuid) -> String {
    let stem = path.strip_suffix(".md").unwrap_or(path);
    let tag = &id.simple().to_string()[..8];
    format!("{stem}-pending-{tag}.md")
}

/// The document's text with the edits and the new title, its status unchanged. The amendment's
/// reason is the version's change note; the document's own rationale stays as written. A
/// level-one heading that repeated the old title follows the new one.
fn amended(content: &str, title: Option<&str>, edits: &[Edit], reason: &str) -> AppResult<String> {
    let (mut meta, body) = okf::split(content).map_err(invalid)?;
    let mut body = if edits.is_empty() {
        body
    } else {
        apply(&body, edits)?
    };
    let old_title = okf::parse(content).map(|c| c.title).unwrap_or_default();
    let retitled = title.is_some_and(|title| title != old_title);
    if let Some(title) = title.filter(|_| retitled) {
        let heading = format!("# {old_title}");
        let mut offset = 0;
        for line in body.split_inclusive('\n') {
            if line.trim_end() == heading {
                body.replace_range(
                    offset..offset + line.trim_end().len(),
                    &format!("# {title}"),
                );
                break;
            }
            offset += line.len();
        }
        meta.insert("title".into(), Yaml::String(title.to_owned()));
    }
    if edits.is_empty() && !retitled {
        return Err(invalid(
            "The new title is the title the document has. Nothing changed.",
        ));
    }
    let mut ext = extension(&meta);
    ext.insert(okf::CHANGE_NOTE.into(), Yaml::String(reason.to_owned()));
    meta.insert(okf::EXTENSION.into(), Yaml::Mapping(ext));
    okf::compose(&meta, &body).map_err(invalid)
}

/// Sets the change note of a new version, written over `old`. `reason` is the writer's own;
/// without one, a note the new text names that differs from the old one is kept, and a rationale
/// that only adds text to the old one is read as the old rationale with that text as the note,
/// so the rationale keeps saying why the document exists. A note the new text only copied from
/// the old version is dropped: it said why that version changed.
pub(super) fn noted(old: &str, meta: &mut serde_yaml::Mapping, reason: Option<&str>) {
    let old_ext = okf::split(old)
        .map(|(meta, _)| extension(&meta))
        .unwrap_or_default();
    let mut ext = extension(meta);
    let text = |ext: &serde_yaml::Mapping, key: &str| {
        ext.get(key)
            .and_then(Yaml::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_owned()
    };
    let (old_rationale, new_rationale) = (text(&old_ext, "rationale"), text(&ext, "rationale"));
    let written = text(&ext, okf::CHANGE_NOTE);
    let mut note = reason.map(str::trim).unwrap_or_default().to_owned();
    if note.is_empty() && !written.is_empty() && written != text(&old_ext, okf::CHANGE_NOTE) {
        note = written;
    }
    if !old_rationale.is_empty()
        && let Some(added) = new_rationale.strip_prefix(old_rationale.as_str())
        && !added.trim().is_empty()
    {
        if note.is_empty() {
            let added = added.trim();
            note = added
                .strip_prefix("Amended:")
                .map_or(added, str::trim)
                .to_owned();
        }
        ext.insert("rationale".into(), Yaml::String(old_rationale));
    }
    if note.is_empty() {
        ext.remove(okf::CHANGE_NOTE);
    } else {
        ext.insert(okf::CHANGE_NOTE.into(), Yaml::String(note));
    }
    meta.insert(okf::EXTENSION.into(), Yaml::Mapping(ext));
}

fn extension(meta: &serde_yaml::Mapping) -> serde_yaml::Mapping {
    meta.get(okf::EXTENSION)
        .and_then(Yaml::as_mapping)
        .cloned()
        .unwrap_or_default()
}

/// Applies every edit to `body`, or none. Each edit is located in the original body, must
/// match exactly once and must not overlap another.
fn apply(body: &str, edits: &[Edit]) -> AppResult<String> {
    let mut spans = Vec::with_capacity(edits.len());
    for (n, edit) in edits.iter().enumerate() {
        let n = n + 1;
        let (start, end, new) = match (&edit.old, &edit.section) {
            (Some(old), None) => {
                if old.is_empty() {
                    return Err(invalid(&format!("Edit {n}: old is empty.")));
                }
                let found: Vec<usize> = body.match_indices(old.as_str()).map(|m| m.0).collect();
                match found.as_slice() {
                    [start] => (*start, start + old.len(), edit.new.clone()),
                    [] => {
                        return Err(invalid(&format!(
                            "Edit {n}: the old text is not in the document at this revision. Read it again and copy the text exactly. Nothing changed."
                        )));
                    }
                    many => {
                        return Err(invalid(&format!(
                            "Edit {n}: the old text is in the document {} times. Give more of the surrounding text so it matches once. Nothing changed.",
                            many.len()
                        )));
                    }
                }
            }
            (None, Some(heading)) => {
                let (start, end) = section(body, heading)
                    .map_err(|e| invalid(&format!("Edit {n}: {e} Nothing changed.")))?;
                let mut new = edit.new.clone();
                if !new.is_empty() && !new.ends_with('\n') {
                    new.push('\n');
                }
                if !new.is_empty() && end < body.len() && !new.ends_with("\n\n") {
                    new.push('\n');
                }
                (start, end, new)
            }
            _ => {
                return Err(invalid(&format!(
                    "Edit {n}: give either old (exact text) or section (a heading line), not both."
                )));
            }
        };
        spans.push((start, end, n, new));
    }
    spans.sort_by_key(|s| s.0);
    for pair in spans.windows(2) {
        if pair[1].0 < pair[0].1 {
            return Err(invalid(&format!(
                "Edits {} and {} change the same text. Combine them into one edit. Nothing changed.",
                pair[0].2, pair[1].2
            )));
        }
    }
    let mut out = body.to_owned();
    for (start, end, _, new) in spans.iter().rev() {
        out.replace_range(*start..*end, new);
    }
    if out == body {
        return Err(invalid("The edits change nothing."));
    }
    Ok(out)
}

/// The byte range of the section `heading` starts: from its heading line to the next heading
/// of the same or a higher level, or the end. `#` lines inside code fences are not headings.
fn section(body: &str, heading: &str) -> Result<(usize, usize), String> {
    let wanted = heading.trim();
    let Some(level) = heading_level(wanted) else {
        return Err(
            "section must be a Markdown heading line, for example \"## 3.4 Cooldown\".".into(),
        );
    };
    let mut headings = Vec::new();
    let mut fence: Option<&str> = None;
    let mut offset = 0;
    for line in body.split_inclusive('\n') {
        let text = line.trim_end();
        let marker = text.trim_start();
        match fence {
            Some(open) if marker.starts_with(open) => fence = None,
            Some(_) => {}
            None if marker.starts_with("```") => fence = Some("```"),
            None if marker.starts_with("~~~") => fence = Some("~~~"),
            None => {
                if let Some(l) = heading_level(text) {
                    headings.push((offset, l, text == wanted));
                }
            }
        }
        offset += line.len();
    }
    let matches: Vec<usize> = (0..headings.len()).filter(|&i| headings[i].2).collect();
    let index = match matches.as_slice() {
        [index] => *index,
        [] => {
            return Err(format!(
                "the heading \"{wanted}\" is not in the document at this revision. Copy the heading line exactly."
            ));
        }
        many => {
            return Err(format!(
                "the heading \"{wanted}\" is in the document {} times. Use old with exact text instead.",
                many.len()
            ));
        }
    };
    let start = headings[index].0;
    let end = headings[index + 1..]
        .iter()
        .find(|h| h.1 <= level)
        .map_or(body.len(), |h| h.0);
    Ok((start, end))
}

fn heading_level(line: &str) -> Option<usize> {
    let level = line.bytes().take_while(|b| *b == b'#').count();
    ((1..=6).contains(&level) && line[level..].starts_with(' ')).then_some(level)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn old(old: &str, new: &str) -> Edit {
        Edit {
            old: Some(old.into()),
            section: None,
            new: new.into(),
        }
    }
    fn sect(heading: &str, new: &str) -> Edit {
        Edit {
            old: None,
            section: Some(heading.into()),
            new: new.into(),
        }
    }
    fn message(error: AppError) -> String {
        format!("{error:?}")
    }

    const BODY: &str = "# Doc\n\n## 3.3 Retry\n\nRetry twice.\n\n## 3.4 Cooldown\n\nWait 5 minutes.\n\n```\n## not a heading\n```\n\n### 3.4.1 Detail\n\nDetail.\n\n## 3.5 Next\n\nNext.\n";

    #[test]
    fn exact_text_and_whole_sections_apply_together() {
        let out = apply(
            BODY,
            &[
                old("Retry twice.", "Retry three times."),
                sect("## 3.4 Cooldown", "## 3.4 Cooldown\n\nWait 10 minutes."),
            ],
        )
        .unwrap();
        assert_eq!(
            out,
            "# Doc\n\n## 3.3 Retry\n\nRetry three times.\n\n## 3.4 Cooldown\n\nWait 10 minutes.\n\n## 3.5 Next\n\nNext.\n"
        );
        // The last section runs to the end; a fenced `#` line is not a heading.
        assert_eq!(
            apply(BODY, &[sect("## 3.5 Next", "## 3.5 Next\n\nLater.")])
                .unwrap()
                .rsplit_once("## 3.5")
                .unwrap()
                .1,
            " Next\n\nLater.\n"
        );
    }

    #[test]
    fn missing_ambiguous_overlapping_and_empty_edits_change_nothing() {
        let missing = message(
            apply(
                BODY,
                &[old("Retry twice.", "x"), old("Wait 6 minutes.", "y")],
            )
            .unwrap_err(),
        );
        assert!(
            missing.contains("Edit 2: the old text is not in the document"),
            "{missing}"
        );
        let ambiguous = message(apply(BODY, &[old("## 3.", "x")]).unwrap_err());
        assert!(
            ambiguous.contains("Edit 1: the old text is in the document 4 times"),
            "{ambiguous}"
        );
        let heading = message(apply(BODY, &[sect("## 3.9 Gone", "x")]).unwrap_err());
        assert!(heading.contains("not in the document"), "{heading}");
        let fenced = message(apply(BODY, &[sect("## not a heading", "x")]).unwrap_err());
        assert!(fenced.contains("not in the document"), "{fenced}");
        let overlap = message(
            apply(
                BODY,
                &[sect("## 3.4 Cooldown", "x"), old("Wait 5 minutes.", "y")],
            )
            .unwrap_err(),
        );
        assert!(
            overlap.contains("Edits 1 and 2 change the same text"),
            "{overlap}"
        );
        let both = message(
            apply(
                BODY,
                &[Edit {
                    old: Some("a".into()),
                    section: Some("## b".into()),
                    new: "c".into(),
                }],
            )
            .unwrap_err(),
        );
        assert!(both.contains("not both"), "{both}");
        assert!(
            message(apply(BODY, &[old("Retry twice.", "Retry twice.")]).unwrap_err())
                .contains("change nothing")
        );
    }

    #[test]
    fn an_accepted_document_gets_a_pending_version_that_revises_it() {
        let source = Uuid::new_v4();
        let project = Uuid::new_v4();
        let deciders = Uuid::new_v4();
        let content = format!(
            "---\nid: {source}\ntype: decision\ntitle: Cooldown\nsupabuild:\n  status: accepted\n  decided_by: someone\n  decided_at: '2026-11-01'\n  rationale: Old reason.\n  applies_to: [retries]\n  deciders: ['{deciders}']\n  supersedes: {old}\n  links:\n  - rel: supersedes\n    target: {old}\n  - rel: references\n    target: {old}\n---\n{BODY}",
            old = Uuid::new_v4()
        );
        let (meta, body) = okf::split(&content).unwrap();
        let body = apply(&body, &[old("Wait 5 minutes.", "Wait 10 minutes.")]).unwrap();
        let mut meta = meta;
        noted(&content, &mut meta, Some("Fix the wait."));
        let file = pending_version(project, "k", source, "features/x.md", meta, &body).unwrap();
        let concept = okf::parse(&file.content).unwrap();
        assert_eq!(file.id, replacement_id(project, "k"));
        assert!(
            file.path.starts_with("features/x-pending-"),
            "{}",
            file.path
        );
        assert_eq!(concept.status, Some(okf::Status::Proposed));
        assert_eq!(concept.rationale.as_deref(), Some("Old reason."));
        assert_eq!(
            okf::change_note(&file.content).as_deref(),
            Some("Fix the wait.")
        );
        assert_eq!(concept.title, "Cooldown");
        assert_eq!(concept.applies_to, ["retries"]);
        assert_eq!(concept.deciders, [deciders.to_string()]);
        let rels: Vec<_> = concept
            .links
            .iter()
            .map(|l| (l.rel.as_str(), l.target.clone()))
            .collect();
        assert!(
            !rels.iter().any(|(rel, _)| *rel == "supersedes"),
            "{rels:?}"
        );
        assert!(
            rels.contains(&(okf::REVISES, source.to_string())),
            "{rels:?}"
        );
        assert_eq!(
            rels.iter().filter(|(rel, _)| *rel == "references").count(),
            1
        );
        assert!(
            file.content.contains(&format!("id: {}", file.id))
                && !file.content.contains("decided_by"),
            "{}",
            file.content
        );
        assert!(concept.body.contains("Wait 10 minutes.") && concept.body.contains("Retry twice."));
    }

    #[test]
    fn a_proposal_is_amended_in_place_and_stays_proposed() {
        let content = format!(
            "---\ntype: decision\ntitle: Cooldown\nsupabuild:\n  status: proposed\n  rationale: First reason.\n---\n{BODY}"
        );
        let out = amended(
            &content,
            None,
            &[old("Wait 5 minutes.", "Wait 10 minutes.")],
            "Fix the wait.",
        )
        .unwrap();
        let concept = okf::parse(&out).unwrap();
        assert_eq!(concept.status, Some(okf::Status::Proposed));
        assert_eq!(concept.rationale.as_deref(), Some("First reason."));
        assert_eq!(okf::change_note(&out).as_deref(), Some("Fix the wait."));
        assert!(concept.body.contains("Wait 10 minutes."));
    }

    #[test]
    fn a_title_fix_changes_the_title_and_the_heading_that_repeats_it() {
        let content = "---\ntype: decision\ntitle: Batch every 5 s\nsupabuild:\n  status: accepted\n  rationale: Why.\n---\n## Batch every 5 s\n\n# Batch every 5 s\n\nWait 8 s.\n";
        let out = amended(content, Some("Batch every 8 s"), &[], "Title says 8 s.").unwrap();
        let concept = okf::parse(&out).unwrap();
        assert_eq!(concept.title, "Batch every 8 s");
        assert_eq!(concept.status, Some(okf::Status::Accepted));
        assert_eq!(concept.rationale.as_deref(), Some("Why."));
        assert_eq!(
            concept.body,
            "## Batch every 5 s\n\n# Batch every 8 s\n\nWait 8 s.\n"
        );
        let same = message(amended(content, Some("Batch every 5 s"), &[], "x").unwrap_err());
        assert!(same.contains("Nothing changed"), "{same}");
    }

    #[test]
    fn a_change_note_is_the_reason_and_the_rationale_stays_as_written() {
        let old = "---\ntype: decision\ntitle: T\nsupabuild:\n  rationale: Why it exists.\n  change_note: Earlier fix.\n---\nBody\n";
        let note = |new: &str, reason: Option<&str>| {
            let (mut meta, body) = okf::split(new).unwrap();
            noted(old, &mut meta, reason);
            let out = okf::compose(&meta, &body).unwrap();
            (okf::parse(&out).unwrap().rationale, okf::change_note(&out))
        };
        // An appended "Amended:" run becomes the note; the rationale is the old one.
        let appended = "---\ntype: decision\ntitle: T\nsupabuild:\n  rationale: \"Why it exists.\\n\\nAmended: Title says 8 s.\"\n  change_note: Earlier fix.\n---\nBody\n";
        assert_eq!(
            note(appended, None),
            (
                Some("Why it exists.".into()),
                Some("Title says 8 s.".into())
            )
        );
        // A copied note is dropped; a given reason wins.
        assert_eq!(note(old, None), (Some("Why it exists.".into()), None));
        assert_eq!(note(old, Some("Because.")).1.as_deref(), Some("Because."));
        // A rewritten rationale is the document's new rationale.
        let rewritten = old.replace("Why it exists.", "A new why.");
        assert_eq!(note(&rewritten, None).0.as_deref(), Some("A new why."));
    }

    #[test]
    fn the_replacement_id_is_stable_per_key() {
        let project = Uuid::new_v4();
        assert_eq!(replacement_id(project, "k"), replacement_id(project, "k"));
        assert_ne!(replacement_id(project, "k"), replacement_id(project, "k2"));
    }
}
