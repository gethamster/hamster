pub fn __adam_default() -> adam::Export {
    adam::Export::Agent(std::sync::Arc::new(system_agent::execution::definition(
        "Resolve technical boundaries, tradeoffs, and architecture decisions using verified evidence.",
        true,
    )))
}
