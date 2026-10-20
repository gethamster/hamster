adam::skill! {
    description: "Maintain Adam's audited upstream parity through authorized nightly work and verified publication.",
    markdown: include_str!("../../../skills/upstream-maintenance/SKILL.md")
        .splitn(3, "---").nth(2).expect("authored skill has frontmatter").trim(),
}
