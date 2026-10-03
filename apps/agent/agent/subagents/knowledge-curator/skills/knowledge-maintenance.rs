adam::skill! {
    description: "Maintain durable scoped knowledge with provenance, applicability, and deduplication while avoiding private audience expansion.",
    markdown: include_str!("../../../skills/knowledge-maintenance/SKILL.md")
        .splitn(3, "---").nth(2).expect("authored skill has frontmatter").trim(),
}
