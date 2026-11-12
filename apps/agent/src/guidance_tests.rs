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

#[test]
fn delivery_has_no_walkthrough_or_preview_step() {
    // Foundry, 12 November 2026: a thread's change was committed, pushed and validated in its
    // first run. The minion then spent 150 model calls in three runs on a walkthrough, never
    // completed, and its model budget ran out. Nothing consumed the walkthrough, so delivery
    // has no such step until it is built again; completion follows validation.
    let instructions = flat("delivery/instructions.md");
    assert!(instructions.contains("Take no screenshots and open no preview"));
    for gone in [
        "walkthrough",
        "thread_screenshot",
        "preview_open",
        "agent-browser --session",
    ] {
        assert!(!instructions.contains(gone), "{gone}");
    }
    let tools = source("src/capabilities.rs");
    for gone in ["\"thread_screenshot\"", "\"walkthrough_base\""] {
        assert!(!tools.contains(gone), "{gone}");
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
}
