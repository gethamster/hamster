adam::skill! {
    description: "Apply a scoped document change using the actual direct or proposed editing contract while preserving concurrent work.",
    markdown: include_str!("../../../skills/collaborative-editing/SKILL.md")
        .splitn(3, "---").nth(2).expect("authored skill has frontmatter").trim(),
}
