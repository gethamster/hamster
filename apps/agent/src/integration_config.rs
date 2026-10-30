//! Transitional reads for installation-owned configuration. New names take precedence.
use std::env::VarError;

fn legacy_name(name: &str) -> Option<String> {
    name.strip_prefix("ADAM_STUDIO_")
        .map(|suffix| format!("ADAM_FOUNDRY_{suffix}"))
        .or_else(|| (name == "STUDIO_TUARA_API_KEY").then(|| "FOUNDRY_TUARA_API_KEY".into()))
}

fn read_with(
    name: &str,
    read: impl Fn(&str) -> Result<String, VarError>,
) -> Result<String, VarError> {
    match read(name) {
        Err(VarError::NotPresent) => match legacy_name(name) {
            Some(legacy) => read(&legacy),
            None => Err(VarError::NotPresent),
        },
        result => result,
    }
}

pub(crate) fn var(name: &str) -> Result<String, VarError> {
    read_with(name, |key| std::env::var(key))
}

// Model descriptors name an environment key; they never contain credential values.
pub(crate) fn tuara_key_name() -> &'static str {
    if std::env::var_os("STUDIO_TUARA_API_KEY").is_none()
        && std::env::var_os("FOUNDRY_TUARA_API_KEY").is_some()
    {
        "FOUNDRY_TUARA_API_KEY"
    } else {
        "STUDIO_TUARA_API_KEY"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_configuration_precedes_legacy_and_missing_names_fall_back() {
        for (canonical, legacy) in [
            ("ADAM_STUDIO_SERVICE_SECRET", "ADAM_FOUNDRY_SERVICE_SECRET"),
            (
                "ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON",
                "ADAM_FOUNDRY_ORGANIZATION_EXECUTION_JSON",
            ),
            ("STUDIO_TUARA_API_KEY", "FOUNDRY_TUARA_API_KEY"),
        ] {
            assert_eq!(
                read_with(canonical, |key| if key == legacy {
                    Ok("legacy-value".into())
                } else {
                    Err(VarError::NotPresent)
                })
                .unwrap(),
                "legacy-value"
            );
            assert_eq!(
                read_with(canonical, |key| Ok(if key == canonical {
                    "canonical-value"
                } else {
                    "legacy-value"
                }
                .into()))
                .unwrap(),
                "canonical-value"
            );
            assert!(matches!(
                read_with(canonical, |_| Err(VarError::NotUnicode(
                    std::ffi::OsString::new()
                ))),
                Err(VarError::NotUnicode(_))
            ));
        }
        assert!(legacy_name("OTHER_KEY").is_none());
    }
}
