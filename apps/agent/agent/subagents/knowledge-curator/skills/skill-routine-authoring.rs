adam::skill! {
    description: "Author or revise a reusable skill or bounded routine with clear triggers, ownership, recovery, activation, and cancellation.",
    markdown: include_str!("../../../skills/skill-routine-authoring/SKILL.md")
        .splitn(3, "---").nth(2).expect("authored skill has frontmatter").trim(),
}
