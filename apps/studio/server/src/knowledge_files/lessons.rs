//! Lessons stay tidy: a new lesson that says what an existing one already says is refused at
//! publication, naming the existing lesson, so the author revises it or replaces it with
//! `supersedes` instead of adding a near-copy that later work would read twice.
use super::graph::{self, Graph};
use super::okf;
use super::selection::{self, lesson_effective};
use super::*;
use std::collections::BTreeSet;

/// Share of title words two lessons have in common (Jaccard) at which they say the same
/// within the same topic.
const SIMILAR_TITLES: f64 = 0.6;
/// Higher title-word overlap at which two lessons repeat each other even across different
/// topic keys (catches pairs like the duplicate RustFS and schema-snapshot lessons).
const CROSS_TOPIC_SIMILAR_TITLES: f64 = 0.72;

fn title_words(graph: &Graph, id: Uuid) -> BTreeSet<String> {
    graph.nodes[&id]
        .concept
        .as_ref()
        .map(|c| graph::tokens(&c.title).into_iter().collect())
        .unwrap_or_default()
}

fn keys(graph: &Graph, id: Uuid) -> BTreeSet<String> {
    graph.nodes[&id]
        .concept
        .as_ref()
        .map(|c| {
            c.applies_to
                .iter()
                .map(|k| selection::normalize(k))
                .collect()
        })
        .unwrap_or_default()
}

/// Whether two lessons say the same: their titles share most words for the same topic, or
/// share very high title overlap even when authored under different topic keys.
pub(super) fn similar(graph: &Graph, a: Uuid, b: Uuid) -> bool {
    let (wa, wb) = (title_words(graph, a), title_words(graph, b));
    if wa.is_empty() || wb.is_empty() {
        return false;
    }
    let shared = wa.intersection(&wb).count() as f64;
    let jaccard = shared / wa.union(&wb).count() as f64;
    let (ka, kb) = (keys(graph, a), keys(graph, b));
    let same_work = (ka.is_empty() && kb.is_empty()) || !ka.is_disjoint(&kb);
    (jaccard >= SIMILAR_TITLES && same_work)
        || (jaccard >= CROSS_TOPIC_SIMILAR_TITLES && shared >= 4.0)
}

/// Deterministic publish-time generality lint for newly created lessons (decision 7fa5b838).
/// Rejects personal workstation paths and already-fixed bug titles with an actionable message;
/// never calls a model and never blocks unrelated document publishes.
pub(super) fn publish_lint(file: &File) -> AppResult<()> {
    let Ok(concept) = okf::parse(&file.content) else {
        return Ok(());
    };
    let text = format!("{}\n{}", concept.title, concept.body);
    if let Some(label) = personal_home_path(&text) {
        return Err(AppError::Invalid(format!(
            "This lesson contains {label}. Remove machine-specific paths so it applies on any checkout, or save personal setup notes with create memory instead."
        )));
    }
    let lower = text.to_ascii_lowercase();
    for (needle, label) in [
        (
            "/opt/homebrew/",
            "a local Homebrew path (`/opt/homebrew/...`)",
        ),
        ("my laptop", "a personal laptop reference (`my laptop`)"),
        ("my mac", "a personal machine reference (`my mac`)"),
        ("my machine", "a personal machine reference (`my machine`)"),
    ] {
        if lower.contains(needle) {
            return Err(AppError::Invalid(format!(
                "This lesson contains {label}. Remove machine-specific paths so it applies on any checkout, or save personal setup notes with create memory instead."
            )));
        }
    }
    let title_lower = concept.title.trim().to_ascii_lowercase();
    if title_lower.ends_with(": fixed")
        || title_lower.ends_with("— fixed")
        || title_lower.ends_with("- fixed")
        || title_lower.ends_with("(fixed)")
        || title_lower.contains(": fixed,")
    {
        return Err(AppError::Invalid(
            "This lesson title describes a bug that is already fixed. Put bug-fix details on the change description instead of publishing a lesson."
                .into(),
        ));
    }
    Ok(())
}

/// Linux home folders that belong to a CI runner, container or sandbox image rather than a
/// person, so a lesson about them applies to the whole team.
const SHARED_HOMES: &[&str] = &[
    "runner",
    "app",
    "sandbox",
    "node",
    "user",
    "vscode",
    "codespace",
    "coder",
    "ubuntu",
    "debian",
    "ci",
    "build",
    "builder",
    "circleci",
    "gitlab-runner",
    "jenkins",
    "linuxbrew",
    "dev",
    "agent",
    "appuser",
    "nonroot",
    "rust",
    "worker",
];

/// The kind of personal home path `text` names, if any: a macOS `/Users/<name>/`, a Windows
/// `C:\Users\<name>\` or a Linux `/home/<name>/` whose name is not a shared CI or container
/// account. A placeholder such as `/Users/<you>/` or `/home/$USER/` is not personal, and an
/// API route such as `/users/{id}` is not a home path.
fn personal_home_path(text: &str) -> Option<&'static str> {
    let named = |rest: &str| {
        let name: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            .collect();
        (!name.is_empty()).then_some(name)
    };
    for (marker, label) in [
        ("/Users/", "a personal home path (`/Users/...`)"),
        ("C:\\Users\\", "a personal Windows path (`C:\\Users\\...`)"),
    ] {
        for (at, _) in text.match_indices(marker) {
            if named(&text[at + marker.len()..]).is_some_and(|n| n != "Shared") {
                return Some(label);
            }
        }
    }
    for (at, _) in text.match_indices("/home/") {
        if named(&text[at + "/home/".len()..])
            .is_some_and(|n| !SHARED_HOMES.contains(&n.to_ascii_lowercase().as_str()))
        {
            return Some("a personal home path (`/home/<name>/...`)");
        }
    }
    None
}

/// The effective lesson already published that a new lesson repeats, if any. A lesson that
/// names the older one under `supersedes` replaces it and is not a repeat.
pub(super) fn repeated(graph: &Graph, new: Uuid, existing: &BTreeSet<Uuid>) -> Option<Uuid> {
    existing.iter().copied().find(|old| {
        *old != new
            && graph
                .nodes
                .get(old)
                .and_then(|n| n.concept.as_ref())
                .is_some_and(|c| okf::is_lesson(&c.kind))
            && lesson_effective(graph, *old)
            && similar(graph, new, *old)
    })
}

/// Refuses a publication that adds a lesson repeating an effective one already published.
pub(super) fn duplicate_guard(
    base: &[(Uuid, String, String, ObjectRef)],
    files: &[File],
) -> AppResult<()> {
    guard(&base.iter().map(|b| b.0).collect(), files)
}

fn guard(before: &BTreeSet<Uuid>, files: &[File]) -> AppResult<()> {
    let added: Vec<&File> = files
        .iter()
        .filter(|f| !before.contains(&f.id))
        .filter(|f| {
            // A pending version of a lesson (a topic proposal) is that lesson, not a new one.
            okf::parse(&f.content).is_ok_and(|c| {
                okf::is_lesson(&okf::effective_kind(&f.path, &c.kind))
                    && !c.links.iter().any(|l| l.rel == okf::REVISES)
            })
        })
        .collect();
    if added.is_empty() {
        return Ok(());
    }
    for file in &added {
        publish_lint(file)?;
    }
    let graph = Graph::build(
        Uuid::nil(),
        files
            .iter()
            .map(|f| (f.id, f.path.clone(), f.content.clone()))
            .collect(),
    );
    for file in added {
        if let Some(old) = repeated(&graph, file.id, before) {
            let node = &graph.nodes[&old];
            let title = node.concept.as_ref().map_or("", |c| c.title.as_str());
            return Err(AppError::Conflict(format!(
                "Lesson \"{title}\" ({}, document {old}) already says this for the same work. Nothing was published. Revise that lesson with create knowledge/{old}/revisions, or, if the new lesson replaces it, add supersedes: {old} under supabuild and publish again.",
                node.path
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lesson(title: &str, applies_to: &str, extra: &str) -> String {
        format!(
            "---\ntype: lesson\ntitle: '{title}'\nsupabuild:\n  applies_to: [{applies_to}]\n{extra}---\nBody\n"
        )
    }

    fn base(files: &[(Uuid, &str, String)]) -> BTreeSet<Uuid> {
        files.iter().map(|f| f.0).collect()
    }

    fn file(id: Uuid, path: &str, content: String) -> File {
        File {
            id,
            path: path.to_owned(),
            content,
        }
    }

    #[test]
    fn a_repeated_lesson_is_refused_and_a_replacement_or_new_one_is_not() {
        let old = Uuid::new_v4();
        let old_content = lesson(
            "cargo dev fails from a worktree — use a pool checkout",
            "cargo dev",
            "",
        );
        let existing = base(&[(old, "lessons/cargo-dev.md", old_content.clone())]);
        let kept = file(old, "lessons/cargo-dev.md", old_content);
        let new = Uuid::new_v4();
        let repeat = lesson(
            "cargo dev fails from a worktree — use pool checkout",
            "cargo dev",
            "",
        );
        let refused = guard(
            &existing,
            &[kept.clone(), file(new, "lessons/again.md", repeat.clone())],
        );
        assert!(
            matches!(&refused, Err(AppError::Conflict(m)) if m.contains(&old.to_string())),
            "{refused:?}"
        );
        // Replacing it names the old one.
        let replacing = lesson(
            "cargo dev fails from a worktree — use pool checkout",
            "cargo dev",
            &format!("  supersedes: {old}\n"),
        );
        assert!(
            guard(
                &existing,
                &[kept.clone(), file(new, "lessons/again.md", replacing)]
            )
            .is_ok()
        );
        // A near-identical title for another topic is still refused as a cross-topic duplicate.
        let elsewhere = lesson(
            "cargo dev fails from a worktree — use pool checkout",
            "releases",
            "",
        );
        assert!(
            matches!(
                guard(
                    &existing,
                    &[kept.clone(), file(new, "lessons/x.md", elsewhere)]
                ),
                Err(AppError::Conflict(_))
            ),
            "cross-topic near-duplicate must be refused"
        );
        let other = lesson("Squawk refuses a lock — split the index", "cargo dev", "");
        assert!(guard(&existing, &[kept, file(new, "lessons/y.md", other)]).is_ok());
    }

    #[test]
    fn publish_lint_allows_shared_ci_and_container_homes() {
        for body in [
            "The cache lives in /home/runner/.cargo on CI.",
            "The image runs as /home/app/bin/server.",
            "Use /home/$USER/.config or /Users/<you>/dev on your machine.",
            "GET /users/123 returns 404 for a removed member.",
            "Files under /Users/Shared/ are visible to every account.",
        ] {
            let ok = lesson("Shared cache path differs on CI", "ci", "").replace("Body", body);
            assert!(
                guard(
                    &BTreeSet::new(),
                    &[file(Uuid::new_v4(), "lessons/ci.md", ok)]
                )
                .is_ok(),
                "{body}"
            );
        }
        let personal = lesson("Shared cache path differs on CI", "ci", "")
            .replace("Body", "It lives in /home/alice/.cargo.");
        assert!(matches!(
            guard(&BTreeSet::new(), &[file(Uuid::new_v4(), "lessons/p.md", personal)]),
            Err(AppError::Invalid(m)) if m.contains("/home/")
        ));
    }

    #[test]
    fn publish_lint_rejects_personal_paths_and_already_fixed_titles() {
        let laptop = lesson("z3 linker fails on macOS", "openshell", "").replace(
            "Body",
            "Point LDFLAGS at /opt/homebrew/opt/z3/lib on /Users/alice/dev.",
        );
        assert!(matches!(
            guard(&BTreeSet::new(), &[file(Uuid::new_v4(), "lessons/laptop.md", laptop)]),
            Err(AppError::Invalid(m)) if m.contains("create memory")
        ));
        let fixed = lesson("Studio aborted on first comment: fixed", "studio", "");
        assert!(matches!(
            guard(&BTreeSet::new(), &[file(Uuid::new_v4(), "lessons/fixed.md", fixed)]),
            Err(AppError::Invalid(m)) if m.contains("already fixed")
        ));
    }

    #[test]
    fn an_older_kit_lesson_note_counts_as_a_lesson() {
        let old = Uuid::new_v4();
        let note = "---\ntype: note\ntitle: 'Studio tests need a Postgres container — start one'\n---\nBody\n".to_owned();
        let existing = base(&[(old, "notes/lessons/postgres.md", note.clone())]);
        let repeat =
            "---\ntype: lesson\ntitle: 'Studio tests need a Postgres container — start it'\n---\nBody\n"
                .to_owned();
        let refused = guard(
            &existing,
            &[
                file(old, "notes/lessons/postgres.md", note),
                file(Uuid::new_v4(), "lessons/postgres.md", repeat),
            ],
        );
        assert!(matches!(refused, Err(AppError::Conflict(_))));
    }
}
