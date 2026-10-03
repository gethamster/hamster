pub fn __adam_default() -> adam::Export {
    adam::Export::Tool(std::sync::Arc::new(adam::tools::task_cancel()))
}
