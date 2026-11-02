pub fn __adam_default() -> adam::Export {
    let mut agent = system_agent::execution::definition(
        "Investigate a Signals issue using scoped ClickStack evidence. Record observations, hypotheses, and coverage limits without initiating repairs.",
        true,
    );
    agent.limits = Some(adam::Limits {
        session_timeout_ms: Some(adam::Limit::Value(120_000)),
        max_input_tokens_per_session: Some(adam::Limit::Value(128_000)),
        max_output_tokens_per_session: Some(adam::Limit::Value(16_000)),
        ..Default::default()
    });
    adam::Export::Agent(std::sync::Arc::new(agent))
}
