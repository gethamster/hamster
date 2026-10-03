pub fn __adam_default() -> adam::Export {
    adam::Export::Agent(std::sync::Arc::new(system_agent::execution::definition(
        "Gather source-grounded evidence and answer bounded research questions without mutating workspace or delivery state.",
        true,
    )))
}
