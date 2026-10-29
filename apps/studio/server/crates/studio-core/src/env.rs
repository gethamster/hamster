//! Studio's environment (ADR 0008): `STUDIO_*` names, with the legacy `FOUNDRY_*` names still
//! accepted for one release. "Foundry" is reserved for the installation that builds supabuild.

use std::collections::HashSet;
use std::ffi::OsString;
use std::sync::{Mutex, OnceLock};

/// Names whose legacy spelling is not `FOUNDRY_` plus the same suffix.
const RENAMED: &[(&str, &str)] = &[
    ("STUDIO_HARNESS_URL", "FOUNDRY_ADAM_URL"),
    (
        "STUDIO_HARNESS_SERVICE_SECRET",
        "FOUNDRY_ADAM_SERVICE_SECRET",
    ),
    (
        "STUDIO_HARNESS_SERVICE_AUDIENCE",
        "FOUNDRY_ADAM_SERVICE_AUDIENCE",
    ),
];

/// The legacy name accepted for `name`, if any.
pub fn legacy_name(name: &str) -> Option<String> {
    RENAMED
        .iter()
        .find(|(current, _)| *current == name)
        .map(|(_, legacy)| (*legacy).to_owned())
        .or_else(|| {
            name.strip_prefix("STUDIO_")
                .map(|suffix| format!("FOUNDRY_{suffix}"))
        })
}

/// Reads `name` (a `STUDIO_*` name), falling back to its legacy spelling.
pub fn var(name: &str) -> Result<String, std::env::VarError> {
    match std::env::var(name) {
        Err(std::env::VarError::NotPresent) => match legacy_name(name) {
            Some(legacy) => std::env::var(&legacy).inspect(|_| warn_legacy(name, &legacy)),
            None => Err(std::env::VarError::NotPresent),
        },
        other => other,
    }
}

/// [`var`] for values that need not be UTF-8.
pub fn var_os(name: &str) -> Option<OsString> {
    std::env::var_os(name).or_else(|| {
        let legacy = legacy_name(name)?;
        std::env::var_os(&legacy).inspect(|_| warn_legacy(name, &legacy))
    })
}

fn warn_legacy(name: &str, legacy: &str) {
    static WARNED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let mut warned = WARNED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if warned.insert(legacy.to_owned()) {
        tracing::warn!(
            legacy,
            current = name,
            "deprecated environment name; rename it"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_legacy_names() {
        assert_eq!(
            legacy_name("STUDIO_HARNESS_URL").as_deref(),
            Some("FOUNDRY_ADAM_URL")
        );
        assert_eq!(legacy_name("STUDIO_BIND").as_deref(), Some("FOUNDRY_BIND"));
        assert_eq!(legacy_name("DATABASE_URL"), None);
    }

    // One test owns these variables, so the process-wide environment is not raced.
    #[test]
    fn prefers_current_names_and_falls_back_to_legacy() {
        let (current, legacy) = ("STUDIO_ENV_PROBE_VALUE", "FOUNDRY_ENV_PROBE_VALUE");
        // SAFETY: no other test reads or writes these probe variables.
        unsafe {
            std::env::remove_var(current);
            std::env::set_var(legacy, "legacy");
        }
        assert_eq!(var(current).as_deref(), Ok("legacy"));
        assert_eq!(var_os(current), Some(OsString::from("legacy")));
        // SAFETY: as above.
        unsafe { std::env::set_var(current, "current") };
        assert_eq!(var(current).as_deref(), Ok("current"));
        // SAFETY: as above.
        unsafe {
            std::env::remove_var(current);
            std::env::remove_var(legacy);
        }
        assert_eq!(var(current), Err(std::env::VarError::NotPresent));
    }
}
