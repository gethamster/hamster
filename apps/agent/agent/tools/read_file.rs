//! Adam's framework `read_file`, enabled for Chief's on-disk OKF knowledge (ADR 0007).
//! Chief prefers its file tools for the workspace knowledge tree over bash.
pub fn __adam_default() -> adam::Export {
    adam::Export::Tool(std::sync::Arc::new(
        system_agent::redaction::model_output(adam::tools::read_file()),
    ))
}
