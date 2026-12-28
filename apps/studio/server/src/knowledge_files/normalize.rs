//! Repairs an incoming concept's shape so a write lands as the author meant it, instead of
//! being refused or silently read as something else. Supabuild-owned keys written at the top
//! level move under `supabuild:`, a missing `type` is inferred from the path, and content
//! without frontmatter gets some. Content that needs no repair keeps its exact bytes.
use super::{
    File,
    okf::{self, EXTENSION},
};
use serde_yaml::{Mapping, Value as Yaml};

/// Keys only the Supabuild extension gives meaning to. At the top level Studio ignores them,
/// so a proposal written that way would read as reference.
const OWNED: [&str; 9] = [
    "status",
    "revises",
    "applies_to",
    "deciders",
    "supersedes",
    "rationale",
    "capture_id",
    "links",
    "recorded",
];

/// Folder names (singular or plural) that say what a concept is.
const KINDS: [(&str, &str); 9] = [
    ("decision", "decision"),
    ("scope", "scope"),
    ("method", "method"),
    ("lesson", "lesson"),
    ("term", "term"),
    ("goal", "goal"),
    ("feature", "feature"),
    ("vocabulary", "term"),
    ("result", "result"),
];

const FALLBACK_KIND: &str = "note";

/// The repaired content of an incoming file at `path`, or `None` when it already has the
/// right shape (or is not YAML at all, which `validate` still reports).
pub fn repair(path: &str, content: &str) -> Option<String> {
    let normalized = content.replace("\r\n", "\n");
    if !normalized.starts_with("---\n") {
        return with_frontmatter(path, &normalized);
    }
    let (meta, body) = okf::split(content).ok()?;
    let (repaired, changed) = repair_meta(path, meta);
    if !changed {
        return None;
    }
    okf::compose(&repaired, &body).ok()
}

/// `content` as every reader can store it. Postgres takes no U+0000 in text or `jsonb`, so a
/// document that held one was refused wherever Studio copies its words; it becomes a space.
pub fn storable(content: String) -> String {
    match content.contains('\0') {
        true => content.replace('\0', " "),
        false => content,
    }
}

/// `file` with its content repaired by [`repair`].
pub fn file(file: File) -> File {
    match repair(&file.path, &file.content) {
        Some(content) => File { content, ..file },
        None => file,
    }
}

fn with_frontmatter(path: &str, body: &str) -> Option<String> {
    let mut meta = Mapping::new();
    meta.insert("type".into(), Yaml::String(infer_kind(path).into()));
    okf::compose(&meta, body).ok()
}

fn repair_meta(path: &str, meta: Mapping) -> (Mapping, bool) {
    let missing_type = meta
        .get("type")
        .and_then(Yaml::as_str)
        .is_none_or(|kind| kind.trim().is_empty());
    let kind = match missing_type {
        true => infer_kind(path).to_owned(),
        false => meta["type"].as_str().unwrap_or_default().trim().to_owned(),
    };
    let misplaced: Vec<&str> = OWNED
        .iter()
        .copied()
        .chain(okf::is_term(&kind).then_some("term"))
        .filter(|key| meta.contains_key(*key) && owned_shape(key, &meta[*key]))
        .collect();
    let reference = meta
        .get(EXTENSION)
        .and_then(Yaml::as_mapping)
        .and_then(|extension| extension.get("status"))
        .and_then(Yaml::as_str)
        == Some("reference");
    if !missing_type && misplaced.is_empty() && !reference {
        return (meta, false);
    }
    let extension_key = Yaml::String(EXTENSION.into());
    let mut extension = meta
        .get(&extension_key)
        .and_then(Yaml::as_mapping)
        .cloned()
        .unwrap_or_default();
    // Reference is a standing, represented by the absence of lifecycle status.
    // Keep the rest of the concept readable when a client writes that standing.
    if reference {
        extension.remove("status");
    }
    let mut repaired = Mapping::new();
    for (key, value) in meta {
        let name = key.as_str().unwrap_or_default().to_owned();
        if misplaced.contains(&name.as_str()) {
            if !extension.contains_key(&name) {
                let value = hoisted(&name, value);
                extension.insert(key, value);
            }
        } else if key != extension_key {
            repaired.insert(key, value);
        }
    }
    if missing_type {
        repaired.insert("type".into(), Yaml::String(kind));
    }
    if !extension.is_empty() {
        repaired.insert(extension_key, Yaml::Mapping(extension));
    }
    (repaired, true)
}

/// Whether a top-level value looks like the extension field of that name, so an unrelated
/// key that happens to share the name (say a `links` list of URLs) stays where it is.
fn owned_shape(key: &str, value: &Yaml) -> bool {
    match key {
        "status" => value
            .as_str()
            .is_some_and(|s| okf::Status::parse(s.trim()).is_some()),
        "links" => value
            .as_sequence()
            .is_some_and(|items| items.iter().all(|item| item.get("rel").is_some())),
        "term" => value.is_mapping(),
        _ => true,
    }
}

/// An author's own write can only propose, so a hoisted lifecycle claim becomes a proposal;
/// a decision is recorded by the decide path.
fn hoisted(key: &str, value: Yaml) -> Yaml {
    match key {
        "status" => Yaml::String(okf::Status::Proposed.as_str().into()),
        _ => value,
    }
}

fn infer_kind(path: &str) -> &'static str {
    path.rsplit('/')
        .skip(1)
        .find_map(|folder| {
            let folder = folder.to_ascii_lowercase();
            let singular = folder.strip_suffix('s').unwrap_or(&folder);
            KINDS
                .iter()
                .find(|(name, _)| *name == singular || *name == folder)
                .map(|(_, kind)| *kind)
        })
        .unwrap_or(FALLBACK_KIND)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hoists_top_level_status_and_applies_to_under_supabuild() {
        let content = "---\ntype: scope\ntitle: Prep\nstatus: proposed\napplies_to: [oss-system]\ncustom: keep\n---\n# Prep\n\nBody ✓\n";
        let repaired = repair("scope/prep.md", content).expect("repairs");
        let concept = okf::parse(&repaired).unwrap();
        assert_eq!(concept.status, Some(okf::Status::Proposed));
        assert_eq!(concept.applies_to, ["oss-system"]);
        assert!(repaired.contains("custom: keep"));
        assert!(repaired.ends_with("# Prep\n\nBody ✓\n"));
        let (meta, _) = okf::split(&repaired).unwrap();
        assert!(!meta.contains_key("status") && !meta.contains_key("applies_to"));
    }

    #[test]
    fn nested_value_wins_over_a_top_level_duplicate() {
        let content = "---\ntype: decision\napplies_to: [top]\nsupabuild:\n  status: proposed\n  applies_to: [nested]\n---\nx\n";
        let concept = okf::parse(&repair("d.md", content).unwrap()).unwrap();
        assert_eq!(concept.applies_to, ["nested"]);
    }

    #[test]
    fn a_hoisted_decided_status_lands_as_proposed() {
        let content = "---\ntype: decision\nstatus: accepted\n---\nx\n";
        let concept = okf::parse(&repair("d.md", content).unwrap()).unwrap();
        assert_eq!(concept.status, Some(okf::Status::Proposed));
    }

    #[test]
    fn reference_standing_preserves_the_concepts_metadata_and_links() {
        let content = "---\ntype: note\ntitle: Concern\nsupabuild:\n  status: reference\n  applies_to: [cart]\n  links:\n  - rel: references\n    target: decision.md\n---\nUnverified report.\n";
        let repaired = repair("notes/concern.md", content).unwrap();
        let concept = okf::parse(&repaired).unwrap();
        assert_eq!(concept.status, None);
        assert_eq!(concept.title, "Concern");
        assert_eq!(concept.applies_to, ["cart"]);
        assert_eq!(concept.links[0].target, "decision.md");
        assert_eq!(repair("notes/concern.md", &repaired), None);
    }

    #[test]
    fn well_formed_content_keeps_its_bytes() {
        let content = "---\ntype: scope\nsupabuild:\n  status: proposed\n---\nx\n";
        assert_eq!(repair("scope/a.md", content), None);
    }

    #[test]
    fn unrelated_top_level_keys_with_owned_names_stay() {
        let content =
            "---\ntype: feature\nstatus: in progress\nlinks: [https://example.com]\n---\nx\n";
        assert_eq!(repair("features/a.md", content), None);
    }

    #[test]
    fn infers_a_missing_type_from_the_folder() {
        let typed = |path, content| okf::parse(&repair(path, content).unwrap()).unwrap().kind;
        assert_eq!(typed("scope/a.md", "---\ntitle: A\n---\nx\n"), "scope");
        assert_eq!(
            typed("decisions/a.md", "---\ntype: \"\"\n---\nx\n"),
            "decision"
        );
        assert_eq!(typed("notes/a.md", "---\ntitle: A\n---\nx\n"), "note");
        assert_eq!(
            typed("methods/a.md", "# Method\n\nNo frontmatter.\n"),
            "method"
        );
    }
}
