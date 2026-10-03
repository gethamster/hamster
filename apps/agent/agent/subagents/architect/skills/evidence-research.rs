adam::skill! {
    description: "Gather and synthesize evidence for a bounded question with exact provenance, currentness, and audience limits.",
    markdown: include_str!("../../../skills/evidence-research/SKILL.md")
        .splitn(3, "---").nth(2).expect("authored skill has frontmatter").trim(),
}
