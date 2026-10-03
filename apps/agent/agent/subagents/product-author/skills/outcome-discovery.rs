adam::skill! {
    description: "Clarify an unclear System request into an actionable outcome, scope, constraints, and evidence of success without premature artifact creation.",
    markdown: include_str!("../../../skills/outcome-discovery/SKILL.md")
        .splitn(3, "---").nth(2).expect("authored skill has frontmatter").trim(),
}
