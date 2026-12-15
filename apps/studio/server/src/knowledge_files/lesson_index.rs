//! Compact, revision-keyed trigger index for just-in-time lesson lookup (decision 7fa5b838).
//!
//! Built lazily once per published revision alongside [`Graph`] with zero model calls and zero
//! extra Studio search latency. Local hooks (`.hamster-oss/lesson-index.json`) and delivery
//! sandboxes (`/sandbox/knowledge/lesson-index.json`) match runtime signals (error output,
//! edited code areas, commands) against this index locally in a few milliseconds.
use super::graph::Graph;
use super::okf::{self, Concept};
use super::selection::lesson_effective;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use uuid::Uuid;

/// Maximum distilled fix characters kept per lesson entry in the index.
pub const MAX_FIX_CHARS: usize = 800;
const MAX_TRIGGERS_PER_KIND: usize = 12;

/// Well-known top-level repository area roots recognized during deterministic path extraction.
const PATH_ROOTS: &[&str] = &[
    "apps/",
    "crates/",
    "packages/",
    "services/",
    "sandboxes/",
    "contracts/",
    "migrations/",
    "distribution/",
    "signals/",
    "discovery/",
    "releases/",
    "scripts/",
    "docs/",
    "src/",
    "cmd/",
    "internal/",
    "pkg/",
    "lib/",
    "web/",
    "server/",
];

/// Distinctive CLI tools/subcommands extracted when a lesson does not list `triggers.commands`.
const KNOWN_COMMANDS: &[&str] = &[
    "cargo dev",
    "cargo test",
    "cargo clippy",
    "cargo build",
    "cargo nextest",
    "docker run",
    "docker build",
    "docker compose",
    "podman exec",
    "podman run",
    "kata-workspace",
    "sqlx",
    "squawk",
    "agent-browser",
    "pnpm test",
    "pnpm build",
    "npm test",
    "uv sync",
    "uv run",
    "go test",
    "gh pr",
    "git push",
    "git clone",
    "journalctl",
    "system-agent knowledge",
    "hooks.py",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub id: Uuid,
    pub short_id: String,
    pub path: String,
    pub title: String,
    pub applies_to: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recorded: Option<String>,
    pub paths: Vec<String>,
    pub errors: Vec<String>,
    pub commands: Vec<String>,
    pub fix: String,
}

#[derive(Clone, Debug)]
pub struct LessonIndex {
    pub revision: Uuid,
    pub entries: Vec<Entry>,
}

impl LessonIndex {
    pub fn build(graph: &Graph) -> Self {
        let mut entries: Vec<Entry> = graph
            .nodes
            .values()
            .filter_map(|node| {
                let concept = node.concept.as_ref()?;
                if !okf::is_lesson(&concept.kind) || !lesson_effective(graph, node.id) {
                    return None;
                }
                let (paths, errors, commands) = extract_triggers(concept);
                let id_str = node.id.to_string();
                Some(Entry {
                    id: node.id,
                    short_id: id_str[..8].to_owned(),
                    path: node.path.clone(),
                    title: concept.title.clone(),
                    applies_to: concept.applies_to.clone(),
                    recorded: concept.recorded.clone(),
                    paths,
                    errors,
                    commands,
                    fix: distill_fix(&concept.body),
                })
            })
            .collect();
        entries.sort_by(|a, b| {
            b.recorded
                .is_some()
                .cmp(&a.recorded.is_some())
                .then_with(|| b.recorded.cmp(&a.recorded))
                .then_with(|| a.id.cmp(&b.id))
        });
        Self {
            revision: graph.revision,
            entries,
        }
    }

    pub fn json(&self) -> Value {
        json!({
            "revision": self.revision,
            "count": self.entries.len(),
            "lessons": self.entries,
        })
    }
}

pub fn empty() -> Value {
    json!({
        "revision": null,
        "count": 0,
        "lessons": [],
    })
}

fn push_unique(target: &mut Vec<String>, seen: &mut BTreeSet<String>, value: &str) {
    let trimmed = value.trim();
    if trimmed.is_empty() || target.len() >= MAX_TRIGGERS_PER_KIND {
        return;
    }
    let key = trimmed.to_ascii_lowercase();
    if seen.insert(key) {
        target.push(trimmed.to_owned());
    }
}

/// Extracts `(paths, errors, commands)` from explicit frontmatter triggers plus deterministic
/// signals in the lesson's title and body.
pub fn extract_triggers(concept: &Concept) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut paths = Vec::new();
    let mut seen_paths = BTreeSet::new();
    for p in &concept.triggers.paths {
        push_unique(&mut paths, &mut seen_paths, p.trim_start_matches("./"));
    }

    let mut errors = Vec::new();
    let mut seen_errors = BTreeSet::new();
    for e in &concept.triggers.errors {
        push_unique(&mut errors, &mut seen_errors, e);
    }

    let mut commands = Vec::new();
    let mut seen_commands = BTreeSet::new();
    for c in &concept.triggers.commands {
        push_unique(&mut commands, &mut seen_commands, c);
    }

    let symptom = symptom_text(&concept.body);
    let combined = format!("{}\n{}", concept.title, concept.body);
    let signal_text = format!("{}\n{symptom}", concept.title);

    // 1. Repository path prefixes from the title and body.
    for token in extract_paths(&combined) {
        push_unique(&mut paths, &mut seen_paths, &token);
    }

    // 2. Quoted and backticked error/symptom phrases from the title and Symptom section.
    for sig in extract_error_signatures(&signal_text) {
        push_unique(&mut errors, &mut seen_errors, &sig);
    }

    // 3. Distinctive commands mentioned in the title or Symptom section.
    let lower_signal = signal_text.to_ascii_lowercase();
    for cmd in KNOWN_COMMANDS {
        if contains_command(&lower_signal, cmd) {
            push_unique(&mut commands, &mut seen_commands, cmd);
        }
    }

    (paths, errors, commands)
}

fn contains_command(haystack: &str, needle: &str) -> bool {
    haystack.match_indices(needle).any(|(at, _)| {
        let before = haystack[..at].chars().next_back();
        let after = haystack[at + needle.len()..].chars().next();
        let boundary =
            |c: Option<char>| c.is_none_or(|ch| !ch.is_ascii_alphanumeric() && ch != '_');
        boundary(before) && boundary(after)
    })
}

/// Returns the `## Symptom` section (or the opening paragraph when none exists) so error
/// extraction focuses on symptoms rather than incidental prose later in the document.
fn symptom_text(body: &str) -> String {
    let mut in_symptom = false;
    let mut section = Vec::new();
    for line in body.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("## ") {
            if in_symptom {
                break;
            }
            if rest.trim().to_ascii_lowercase().starts_with("symptom") {
                in_symptom = true;
                continue;
            }
        } else if in_symptom {
            section.push(line);
        }
    }
    if !section.is_empty() {
        return section.join("\n");
    }
    body.lines()
        .filter(|l| !l.trim_start().starts_with("# "))
        .take(12)
        .collect::<Vec<_>>()
        .join("\n")
}

fn extract_paths(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    for raw in text.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '`' | '\'' | '"' | '(' | ')' | '[' | ']' | '<' | '>' | ',' | ';'
            )
    }) {
        let token = raw
            .trim_start_matches("./")
            .trim_end_matches(['.', ':', ')']);
        if token.contains("://") || token.starts_with('/') || token.len() > 140 {
            continue;
        }
        // Strip `:line` suffixes like `apps/studio/server/src/lib.rs:42`.
        let token = token.split(':').next().unwrap_or(token);
        if PATH_ROOTS.iter().any(|root| token.starts_with(root)) && token.contains('/') {
            // Normalize a file path to its owning directory when it ends with a source file,
            // or keep directory prefixes as written, so sibling files in the same area match.
            let area = normalize_area(token);
            if !area.is_empty() {
                found.push(area);
            }
        }
    }
    found
}

fn normalize_area(path: &str) -> String {
    let trimmed = path.trim_matches('/');
    let parts: Vec<&str> = trimmed.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() < 2 {
        return String::new();
    }
    let last = *parts.last().unwrap_or(&"");
    let has_ext = last.contains('.') && !last.starts_with('.');
    let dir_parts = if has_ext && parts.len() >= 3 {
        &parts[..parts.len() - 1]
    } else if has_ext {
        &parts[..1]
    } else {
        &parts[..]
    };
    dir_parts.join("/")
}

fn extract_error_signatures(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    // Extract double-quoted phrases (`"database is locked"`, `“migration 1 was…”`).
    for (open, close) in [('"', '"'), ('\u{201c}', '\u{201d}')] {
        let mut rest = text;
        while let Some(start) = rest.find(open) {
            let after_open = &rest[start + open.len_utf8()..];
            let Some(end) = after_open.find(close) else {
                break;
            };
            let candidate = after_open[..end].trim();
            if looks_like_error(candidate) {
                out.push(candidate.to_owned());
            }
            rest = &after_open[end + close.len_utf8()..];
        }
    }
    // Extract inline backticked spans (`required_overflow`, `RUST_MIN_STACK`, `exitCode 125`).
    let mut rest = text;
    while let Some(start) = rest.find('`') {
        let after = &rest[start + 1..];
        if let Some(fence) = after.strip_prefix("``") {
            // Skip fenced code blocks here; quoted/inline tokens carry the clean signatures.
            if let Some(end_fence) = fence.find("```") {
                rest = &fence[end_fence + 3..];
                continue;
            }
            break;
        }
        let Some(end) = after.find('`') else {
            break;
        };
        let candidate = after[..end].trim();
        if looks_like_error_token(candidate) {
            out.push(candidate.to_owned());
        }
        rest = &after[end + 1..];
    }
    out
}

fn looks_like_error(candidate: &str) -> bool {
    let len = candidate.chars().count();
    if !(6..=120).contains(&len) || candidate.contains('\n') || candidate.contains("://") {
        return false;
    }
    // Skip plain file paths or URLs.
    if PATH_ROOTS.iter().any(|r| candidate.starts_with(r)) {
        return false;
    }
    let lower = candidate.to_ascii_lowercase();
    // Avoid ultra-generic 1-word quotes.
    candidate.contains(' ')
        || candidate.contains('_')
        || candidate.contains(':')
        || lower.contains("error")
        || lower.contains("fail")
        || lower.contains("refus")
        || lower.contains("timeout")
        || lower.contains("lock")
        || lower.contains("expired")
        || lower.contains("overflow")
        || lower.contains("denied")
}

fn looks_like_error_token(candidate: &str) -> bool {
    let len = candidate.chars().count();
    if !(6..=100).contains(&len) || candidate.contains('\n') || candidate.contains("://") {
        return false;
    }
    if PATH_ROOTS.iter().any(|r| candidate.starts_with(r)) || candidate.starts_with('/') {
        return false;
    }
    let lower = candidate.to_ascii_lowercase();
    // Accept distinctive identifiers or error phrases (`required_overflow`, `RUST_MIN_STACK`,
    // `exit 125`, `ECONNREFUSED`, `RunExpired`, `SQLITE_BUSY`, `403 Forbidden`).
    let has_error_word = [
        "error", "fail", "refus", "timeout", "lock", "expired", "overflow", "denied", "panic",
        "exit", "403", "404", "409", "500", "502", "503", "504", "137", "125", "busy", "deadlock",
        "oom", "stack", "mismatch", "corrupt", "missing", "invalid", "conflict",
    ]
    .iter()
    .any(|w| lower.contains(w));
    let upper_env_or_code = candidate
        .chars()
        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        && candidate.contains('_');
    has_error_word || upper_env_or_code
}

/// Distills a lesson body to at most [`MAX_FIX_CHARS`] characters, dropping a leading `# Title`
/// heading so the injected payload stays dense and immediately actionable.
fn distill_fix(body: &str) -> String {
    let cleaned: String = body
        .lines()
        .skip_while(|line| line.trim().is_empty() || line.trim_start().starts_with("# "))
        .collect::<Vec<_>>()
        .join("\n");
    let trimmed = cleaned.trim();
    let mut out: String = trimmed.chars().take(MAX_FIX_CHARS).collect();
    if trimmed.chars().count() > MAX_FIX_CHARS {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_compact_index_with_explicit_and_extracted_triggers() {
        let explicit_id = Uuid::new_v4();
        let legacy_id = Uuid::new_v4();
        let retired_id = Uuid::new_v4();
        let files = vec![
            (
                explicit_id,
                "lessons/sqlite-lock.md".into(),
                "---\ntype: lesson\ntitle: 'SQLite writer queue returns database is locked'\ntriggers:\n  errors: ['database is locked']\n  paths: ['apps/studio/server/src/knowledge_files']\n  commands: ['cargo test']\nsupabuild:\n  applies_to: [sqlite]\n  recorded: '2026-12-09'\n---\n# SQLite lock\n\nSerialize writes through the queue.\n".into(),
            ),
            (
                legacy_id,
                "lessons/kata-symlink.md".into(),
                "---\ntype: lesson\ntitle: 'Move to Kata refused with \"a path led outside of the filesystem\"'\nsupabuild:\n  applies_to: [delivery]\n  recorded: '2026-11-27'\n---\n# Move to Kata\n\n## Symptom\nAfter `docker run`, `workspace_transfer_preflight_failed` appears in `apps/agent/src/coding.rs`.\n\n## Fix\nCarry absolute links as link text.\n".into(),
            ),
            (
                retired_id,
                "lessons/old.md".into(),
                "---\ntype: lesson\ntitle: 'Retired lesson'\nsupabuild:\n  status: retired\n  applies_to: [delivery]\n---\nOld.\n".into(),
            ),
        ];
        let graph = Graph::build(Uuid::new_v4(), files);
        let index = LessonIndex::build(&graph);
        assert_eq!(index.entries.len(), 2, "retired lessons excluded");
        // Newest recorded first.
        assert_eq!(index.entries[0].id, explicit_id);
        assert_eq!(index.entries[0].errors, vec!["database is locked"]);
        assert_eq!(
            index.entries[0].paths,
            vec!["apps/studio/server/src/knowledge_files"]
        );
        assert_eq!(index.entries[0].commands, vec!["cargo test"]);

        let legacy = &index.entries[1];
        assert_eq!(legacy.id, legacy_id);
        assert!(
            legacy
                .errors
                .iter()
                .any(|e| e == "a path led outside of the filesystem"),
            "{:?}",
            legacy.errors
        );
        assert!(
            legacy
                .errors
                .iter()
                .any(|e| e == "workspace_transfer_preflight_failed"),
            "{:?}",
            legacy.errors
        );
        assert!(
            legacy.commands.iter().any(|c| c == "docker run"),
            "{:?}",
            legacy.commands
        );
        assert!(
            legacy.paths.iter().any(|p| p == "apps/agent/src"),
            "{:?}",
            legacy.paths
        );
    }
}
