adam::skill! {
    description: "Turn agreed product and architecture inputs into bounded owned work with dependencies and meaningful verification.",
    markdown: include_str!("../../../skills/dependency-planning/SKILL.md")
        .splitn(3, "---").nth(2).expect("authored skill has frontmatter").trim(),
}
