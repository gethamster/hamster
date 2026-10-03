adam::skill! {
    description: "Define or revise a goal and its evidence; choose optional measurement methods without inventing baselines, targets, or achievement.",
    markdown: include_str!("../../../skills/goals-measurement/SKILL.md")
        .splitn(3, "---").nth(2).expect("authored skill has frontmatter").trim(),
}
