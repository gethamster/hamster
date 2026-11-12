//! Checks the instruction exports that the native runtime actually receives.
use adam::{LinkedManifest, LinkedNode, LinkedResource};

/// Every runtime manifest this binary can start: the main (Discovery) agent and the delivery minion.
fn runtime_manifests() -> [(&'static str, &'static LinkedManifest); 2] {
    [
        ("main", &super::ADAM_MANIFEST),
        ("delivery", &super::delivery_runtime::ADAM_MANIFEST),
    ]
}

fn source(path: &str) -> String {
    std::fs::read_to_string(format!("{}/{path}", env!("CARGO_MANIFEST_DIR")))
        .unwrap_or_else(|error| panic!("{path} must exist: {error}"))
}

/// Standing system instructions a node receives from its own modules.
fn instruction_modules(node: &LinkedNode) -> Vec<std::sync::Arc<adam::InstructionsDefinition>> {
    node.modules
        .iter()
        .filter_map(|module| match (module.export)() {
            adam::Export::Instructions(definition) => Some(definition),
            _ => None,
        })
        .collect()
}

/// Markdown instructions a node receives from its own tree and from every mounted extension.
fn markdown_instructions(node: &LinkedNode) -> Vec<&'static str> {
    let extension_nodes = node
        .extensions
        .iter()
        .flat_map(|extension| extension.package.nodes.iter());
    std::iter::once(node)
        .chain(extension_nodes)
        .flat_map(|node| node.resources.iter())
        .filter_map(|resource| match resource {
            LinkedResource::Markdown {
                logical_path,
                content,
            } if logical_path.starts_with("instructions/") => Some(*content),
            _ => None,
        })
        .collect()
}

#[test]
fn every_runtime_agent_receives_the_operating_principles_and_shared_policy_once() {
    let principles = source("agent/operating-principles.md");
    let policy = source("extensions/system-shared/extension/instructions/policy.md");
    for (runtime, manifest) in runtime_manifests() {
        for node in manifest.nodes {
            let agent = format!("{runtime} agent {:?}", node.logical_path);
            let shared: Vec<_> = instruction_modules(node)
                .into_iter()
                .filter(|definition| definition.content == principles)
                .collect();
            assert_eq!(shared.len(), 1, "{agent} operating principles");
            assert_eq!(
                shared[0].effective_role(),
                adam::InstructionsRole::System,
                "{agent} must receive standing system instructions"
            );
            let policies = markdown_instructions(node)
                .into_iter()
                .filter(|content| content.trim() == policy.trim())
                .count();
            assert_eq!(policies, 1, "{agent} shared policy");
        }
    }
}

#[test]
fn skill_modules_use_canonical_descriptions_and_bodies() {
    for node in super::ADAM_MANIFEST.nodes {
        for module in node.modules {
            let adam::Export::Skill(skill) = (module.export)() else {
                continue;
            };
            let name = std::path::Path::new(module.logical_path)
                .file_stem()
                .expect("skill module has a filename")
                .to_str()
                .expect("skill module names are UTF-8");
            let source = source(&format!("agent/skills/{name}/SKILL.md"));
            let description = source
                .lines()
                .find_map(|line| line.strip_prefix("description: "))
                .expect("canonical skills use a single-line description");
            assert_eq!(skill.description, description, "{name}");
            assert_eq!(
                skill.markdown,
                source.splitn(3, "---").nth(2).unwrap().trim(),
                "{name}"
            );
        }
    }
}

/// A source file with each run of white space as one space, so a phrase matches across the
/// file's line breaks.
fn flat(path: &str) -> String {
    source(path)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// What the minion is told about the walkthrough, and the guide a coding session reads to
/// prepare it.
fn walkthrough() -> (String, String) {
    (
        flat("delivery/instructions.md"),
        flat("delivery/walkthrough.md"),
    )
}

#[test]
fn the_coding_session_prepares_the_walkthrough_and_the_minion_only_sends_it() {
    // Foundry, 12 November 2026: a thread's change was committed, pushed and validated in its
    // first run. The minion then built the app, wrote a backend to stand in for the one the
    // page needed, and drove the browser in its own shell: 150 model calls in three runs. It
    // never completed and its model budget ran out. Building and serving the app is work on
    // the code, so the session does it and writes a plan; the minion sends what the plan says.
    let (instructions, guide) = walkthrough();
    for needle in [
        "The coding session prepares the walkthrough and you send it",
        "do not build, serve or open the app in your shell",
        "as /sandbox/.coding/walkthrough.md says",
        "cat /sandbox/.coding/walkthrough.json",
        "Never repair a capture yourself",
        "it never holds up team_complete",
    ] {
        assert!(instructions.contains(needle), "{needle}");
    }
    for gone in [
        "Every such change gets a walkthrough",
        "Build the app the way the repository builds it",
        "fix the cause, and retry once",
    ] {
        assert!(!instructions.contains(gone), "{gone}");
    }
    for needle in [
        "/sandbox/.coding/walkthrough.json",
        "Do not write a server, a stub or fixtures",
        "A plan with no images is a correct result",
        "Change no tracked file and make no commit",
    ] {
        assert!(guide.contains(needle), "{needle}");
    }
    assert_eq!(
        source("delivery/walkthrough.md"),
        system_agent::coding::WALKTHROUGH_GUIDE,
        "the session reads the guide this binary carries"
    );
}

#[test]
fn delivery_chooses_a_captioned_walkthrough_rather_than_a_fixed_pair() {
    // The session picks what demonstrates the change; Before / After is one choice among
    // them, and every image says what it shows.
    let (instructions, guide) = walkthrough();
    for needle in [
        "You choose what demonstrates the change",
        "a caption",
        r#""side":"before""#,
        r#"["set","viewport","390","844"]"#,
    ] {
        assert!(guide.contains(needle), "{needle}");
    }
    assert!(instructions.contains("send its index again with a new operationId"));
    for text in [&instructions, &guide] {
        assert!(!text.contains("Every such change gets a before and an after"));
    }
}

#[test]
fn delivery_frames_each_image_on_what_changed() {
    // A full 1280 px viewport with wide gutters left the change a sliver at card width, and a
    // full page ten viewports tall was unreadable anywhere.
    let (_, guide) = walkthrough();
    for needle in [
        "the element or region that changed",
        "wide empty gutters",
        "taller than about twice the viewport",
    ] {
        assert!(guide.contains(needle), "{needle}");
    }
}

#[test]
fn delivery_leaves_each_captures_server_and_load_check_to_thread_screenshot() {
    // A live After shot captured the orphaned Before server: its `kill` hit the npm
    // wrapper, the After server lost the port, and the page had no styles. The tool now
    // starts and stops each server and refuses a page whose assets failed, so neither the
    // minion nor the session is told process or browser steps of its own for that.
    let (instructions, guide) = walkthrough();
    for needle in [
        "a different port for each side",
        "serves the built app in the foreground",
        "images did not load",
    ] {
        assert!(guide.contains(needle), "{needle}");
    }
    assert!(instructions.contains("stops the app afterwards"));
    for gone in [
        "setsid",
        "kill --",
        "naturalWidth",
        "agent-browser --session",
        "/sandbox/.shots",
        "absolute path of its PNG",
    ] {
        for text in [&instructions, &guide] {
            assert!(!text.contains(gone), "{gone}");
        }
    }
}

#[test]
fn delivery_checks_out_the_before_base_through_walkthrough_base() {
    // `git merge-base HEAD origin/<default branch>` never resolved in /sandbox/app, which
    // has no remote, so those projects got no Before image.
    let (instructions, guide) = walkthrough();
    assert!(instructions.contains("call walkthrough_base with the repository's path"));
    assert!(guide.contains("Do not create that checkout yourself"));
    for gone in [
        "git merge-base",
        "origin/<default branch>",
        "git worktree add",
    ] {
        for text in [&instructions, &guide] {
            assert!(!text.contains(gone), "{gone}");
        }
    }
}

#[test]
fn delivery_works_from_and_targets_the_base_branch_the_thread_cloned() {
    // The thread clones Studio's base branch and points origin/HEAD at it. The remote's
    // default branch is a different branch when the project sets one, and `gh pr create`
    // without --base targets that default.
    let instructions = source("delivery/instructions.md");
    assert!(instructions.contains("gh pr create --base"));
    assert!(!instructions.contains("from the default branch"));
    let walkthrough_base = source("src/capabilities.rs");
    let walkthrough_base = walkthrough_base
        .split_once("\"walkthrough_base\",")
        .expect("the walkthrough_base tool description")
        .1;
    let walkthrough_base = walkthrough_base.split("tool!(").next().unwrap();
    assert!(
        !walkthrough_base.contains("default branch"),
        "{walkthrough_base}"
    );
    assert!(walkthrough_base.contains("the branch the thread cloned"));
}
