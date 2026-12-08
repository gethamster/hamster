//! Client-supplied operation ids that make commands idempotent.

use crate::error::{AppError, AppResult};

/// The prefix of a help entry's operation id. Only `steer_with_help` mints one, so a
/// caller-chosen id may not carry it: dispatch reads a delivery whose operation id starts
/// with it as a help entry, which asks only `comment` of the member who wrote the words.
pub const HELP_PREFIX: &str = "help:";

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
    if operation.starts_with(HELP_PREFIX) {
        return Err(AppError::Invalid(
            "Operation IDs that start with help: are reserved for help entries.".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_caller_may_not_choose_a_help_entrys_operation_id() {
        assert!(validate_operation("help:6f1d0c").is_err());
        assert!(validate_operation("bob-help").is_ok());
        assert!(validate_operation("team:1").is_ok());
    }
}
