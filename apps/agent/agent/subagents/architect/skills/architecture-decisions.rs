adam::skill! {
    description: "Design technical boundaries and record consequential decisions from verified contracts and repository evidence.",
    markdown: include_str!("../../../skills/architecture-decisions/SKILL.md")
        .splitn(3, "---").nth(2).expect("authored skill has frontmatter").trim(),
}
