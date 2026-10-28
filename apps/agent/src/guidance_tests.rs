//! Checks the instruction exports that the native runtime actually receives.
use super::ADAM_MANIFEST;

#[test]
fn every_native_agent_receives_the_same_operating_principles_once() {
    let principles = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/agent/operating-principles.md"
    ))
    .expect("shared operating principles must exist");
    for node in ADAM_MANIFEST.nodes {
        let instructions: Vec<_> = node
            .modules
            .iter()
            .filter_map(|module| match (module.export)() {
                adam::Export::Instructions(definition) => Some(definition),
                _ => None,
            })
            .collect();
        let shared: Vec<_> = instructions
            .iter()
            .filter(|definition| definition.content == principles)
            .collect();
        assert_eq!(shared.len(), 1, "agent {}", node.logical_path);
        assert_eq!(
            shared[0].effective_role(),
            adam::InstructionsRole::System,
            "agent {} must receive standing system instructions",
            node.logical_path
        );
    }
}

#[test]
fn specialist_skills_use_canonical_descriptions_and_bodies() {
    for node in ADAM_MANIFEST.nodes {
        for module in node.modules {
            let adam::Export::Skill(skill) = (module.export)() else {
                continue;
            };
            let name = std::path::Path::new(module.logical_path)
                .file_stem()
                .expect("skill module has a filename")
                .to_str()
                .expect("skill module names are UTF-8");
            let source = std::fs::read_to_string(format!(
                "{}/agent/skills/{name}/SKILL.md",
                env!("CARGO_MANIFEST_DIR")
            ))
            .expect("specialist skill must have a canonical source");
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
