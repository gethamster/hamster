//! Adam's framework `read_file`, enabled for Chief's on-disk OKF knowledge (ADR 0007).
//! Chief prefers its file tools for the workspace knowledge tree over bash.
//! Uses `model_output_file_read` so OpenShell placeholders and binary blobs are stripped
//! without rewriting token-shaped test fixtures in repo files to `[redacted]` before edits.
pub fn __adam_default() -> adam::Export {
    adam::Export::Tool(std::sync::Arc::new(
        system_agent::redaction::model_output_file_read(adam::tools::read_file()),
    ))
}
