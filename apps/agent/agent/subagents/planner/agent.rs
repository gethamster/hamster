pub fn __adam_default() -> adam::Export {
    adam::Export::Agent(std::sync::Arc::new(system_agent::execution::definition(
        "Create dependency-aware execution plans with bounded work, ownership, and outcome evidence.",
        true,
    )))
}
