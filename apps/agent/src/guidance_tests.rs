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

#[test]
fn delivery_leaves_the_pull_requests_walkthrough_to_system() {
    // GitHub's attachment upload refuses the member's GitHub App token; Studio adds them.
    let instructions = source("delivery/instructions.md");
    assert!(!instructions.contains("--attach"));
    assert!(instructions.contains("System adds the walkthrough you sent to the pull request"));
    // The session writes the body before System appends the images; a body that says
    // none were taken contradicts the Walkthrough section beneath it.
    assert!(
        instructions.contains("System adds the thread's walkthrough to the pull request after")
    );
    assert!(instructions.contains("so the body does not say whether"));
    assert!(!instructions.contains("Before / After section"));
}

#[test]
fn delivery_chooses_a_captioned_walkthrough_rather_than_a_fixed_pair() {
    // The agent picks what demonstrates the change; Before / After is one choice among them,
    // and every image says what it shows.
    let instructions = source("delivery/instructions.md");
    for needle in [
        "You choose what demonstrates the change",
        "a caption",
        "side before",
        "set viewport 390 844",
        "its index again with a new operationId",
    ] {
        assert!(instructions.contains(needle), "{needle}");
    }
    assert!(!instructions.contains("Every such change gets a before and an after"));
}

#[test]
fn delivery_frames_each_image_on_what_changed() {
    // A full 1280 px viewport with wide gutters left the change a sliver at card width, and a
    // full page ten viewports tall was unreadable anywhere.
    let instructions = source("delivery/instructions.md");
    for needle in [
        "the element or region that changed",
        "wide empty gutters",
        "taller than about twice the viewport",
    ] {
        assert!(instructions.contains(needle), "{needle}");
    }
}

#[test]
fn delivery_leaves_each_captures_server_and_load_check_to_thread_screenshot() {
    // A live After shot captured the orphaned Before server: its `kill` hit the npm
    // wrapper, the After server lost the port, and the page had no styles. The tool now
    // starts and stops each server and refuses a page whose assets failed, so the
    // instructions carry no process or browser steps of their own for that.
    let instructions = source("delivery/instructions.md");
    for needle in [
        "a different port for each side",
        "serves the built app in the foreground",
        "stops the app afterwards",
        "images did not load",
    ] {
        assert!(instructions.contains(needle), "{needle}");
    }
    for gone in [
        "setsid",
        "kill --",
        "naturalWidth",
        "agent-browser --session",
        "/sandbox/.shots",
        "absolute path of its PNG",
    ] {
        assert!(!instructions.contains(gone), "{gone}");
    }
}

#[test]
fn delivery_checks_out_the_before_base_through_walkthrough_base() {
    // `git merge-base HEAD origin/<default branch>` never resolved in /sandbox/app, which
    // has no remote, so those projects got no Before image.
    let instructions = source("delivery/instructions.md");
    assert!(instructions.contains("call walkthrough_base with the repository's path"));
    for gone in [
        "git merge-base",
        "origin/<default branch>",
        "git worktree add",
    ] {
        assert!(!instructions.contains(gone), "{gone}");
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
