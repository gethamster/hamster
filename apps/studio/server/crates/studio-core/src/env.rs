//! Studio environment names are canonical across every deployment profile.

use std::ffi::OsString;

/// Read a canonical environment value.
pub fn var(name: &str) -> Result<String, std::env::VarError> {
    std::env::var(name)
}

/// Read a canonical environment value without requiring UTF-8.
pub fn var_os(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}
