//! Client-supplied operation ids that make commands idempotent.

use crate::error::{AppError, AppResult};

pub fn validate_operation(operation: &str) -> AppResult<()> {
    if operation.is_empty()
        || operation.len() > 128
        || !operation
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'-' | b'_' | b'.'))
    {
        return Err(AppError::Invalid(
            "A bounded operation ID is required.".into(),
        ));
    }
    Ok(())
}
