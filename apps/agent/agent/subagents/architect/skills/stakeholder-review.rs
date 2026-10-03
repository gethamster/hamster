adam::skill! {
    description: "Prepare and follow up on artifact review while separating feedback, decisions, permissions, and version-specific acceptance.",
    markdown: include_str!("../../../skills/stakeholder-review/SKILL.md")
        .splitn(3, "---").nth(2).expect("authored skill has frontmatter").trim(),
}
