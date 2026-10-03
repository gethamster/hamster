adam::skill! {
    description: "Create or update a product brief that connects user needs, desired outcomes, scope, constraints, and success evidence.",
    markdown: include_str!("../../../skills/brief-authoring/SKILL.md")
        .splitn(3, "---").nth(2).expect("authored skill has frontmatter").trim(),
}
