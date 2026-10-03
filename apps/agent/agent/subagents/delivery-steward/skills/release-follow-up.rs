adam::skill! {
    description: "Promote only authorized verified delivery and distinguish build, promotion, rollout, and live outcome evidence.",
    markdown: include_str!("../../../skills/release-follow-up/SKILL.md")
        .splitn(3, "---").nth(2).expect("authored skill has frontmatter").trim(),
}
