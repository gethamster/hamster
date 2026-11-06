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
fn delivery_receives_the_sandbox_recipe_workflow_and_the_guide_stays_on_demand() {
    let instructions = source("delivery/instructions.md");
    for needle in [
        "system-agent recipe guide",
        "system-agent recipe check",
        "snapshot_trial",
        "offers a sandbox recipe",
        "leave out\ninternal identifiers",
    ] {
        assert!(instructions.contains(needle), "{needle}");
    }
    let guide = source("delivery/recipe-guide.md");
    assert_eq!(system_agent::recipe::GUIDE, guide);
    let delivery = &super::delivery_runtime::ADAM_MANIFEST;
    let markdown: Vec<&str> = delivery
        .nodes
        .iter()
        .flat_map(|node| node.resources.iter())
        .filter_map(|resource| match resource {
            LinkedResource::Markdown { content, .. } => Some(*content),
            _ => None,
        })
        .collect();
    assert!(
        markdown
            .iter()
            .any(|content| content.trim() == instructions.trim()),
        "the delivery minion receives delivery/instructions.md"
    );
    // The guide is printed by `system-agent recipe guide`, not sent every turn.
    assert!(
        !markdown
            .iter()
            .any(|content| content.contains("# Writing a sandbox recipe"))
    );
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
fn delivery_captures_before_and_after_from_separate_servers_with_their_assets_loaded() {
    // A live After shot captured the orphaned Before server: its `kill` hit the
    // npm wrapper, the After server lost the port, and the page had no styles.
    let instructions = source("delivery/instructions.md");
    for needle in [
        "a different free loopback port",
        "setsid",
        "kill -- -<pid>",
        "until `curl` on its port fails",
        "a same-origin stylesheet or script the page references",
        "naturalWidth",
    ] {
        assert!(instructions.contains(needle), "{needle}");
    }
}
