pub fn __adam_default() -> adam::Export {
    adam::Export::Tool(std::sync::Arc::new(
        system_agent::outbound_connections::sources_definition(),
    ))
}
