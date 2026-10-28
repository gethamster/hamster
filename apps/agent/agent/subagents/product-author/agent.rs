pub fn __adam_default() -> adam::Export {
    adam::Export::Agent(std::sync::Arc::new(system_agent::execution::definition(
        "Author and revise briefs and OKF product knowledge from scoped intent and evidence.",
        true,
    )))
}
