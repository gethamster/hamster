adam::skill! {
    description: "Supervise Adam upstream maintenance Runs, reconcile delivery, and report verified releases and remaining work.",
    markdown: include_str!("../../../skills/upstream-maintenance/SKILL.md")
        .splitn(3, "---").nth(2).expect("authored skill has frontmatter").trim(),
}
