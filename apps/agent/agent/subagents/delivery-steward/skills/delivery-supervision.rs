adam::skill! {
    description: "Dispatch, inspect, steer, and cancel authorized Horde work using durable handles and bounded recovery.",
    markdown: include_str!("../../../skills/delivery-supervision/SKILL.md")
        .splitn(3, "---").nth(2).expect("authored skill has frontmatter").trim(),
}
