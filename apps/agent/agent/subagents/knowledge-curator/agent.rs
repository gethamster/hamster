pub fn __adam_default() -> adam::Export {
    adam::Export::Agent(std::sync::Arc::new(system_agent::execution::definition(
        "Maintain scoped durable knowledge, skills, and routines with provenance and explicit activation.",
        true,
    )))
}
