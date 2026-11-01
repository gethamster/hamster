pub fn __adam_default() -> adam::Export {
    adam::Export::Agent(std::sync::Arc::new(system_agent::execution::definition(
        "Deliver one thread's accepted scope through supervised coding sessions.",
        false,
    )))
}
