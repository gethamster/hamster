adam::skill! {
    description: include_str!("../../../skills/skill-routine-authoring/SKILL.md")
        .lines().find_map(|line| line.strip_prefix("description: "))
        .expect("authored skill has a single-line description"),
    markdown: include_str!("../../../skills/skill-routine-authoring/SKILL.md")
        .splitn(3, "---").nth(2).expect("authored skill has frontmatter").trim(),
}
