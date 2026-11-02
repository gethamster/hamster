//! Forward migration of installation-owned environment names. Values are identities,
//! credentials, and URLs: rename only declared keys, never their contents.
use super::Environment;
use anyhow::{Context, Result, ensure};
use std::{fs, io::Write, os::unix::fs::PermissionsExt, path::Path};

const RENAMES: &[(&str, &str)] = &[
    ("FOUNDRY_BIND", "STUDIO_BIND"),
    ("FOUNDRY_PUBLIC_ORIGIN", "STUDIO_PUBLIC_ORIGIN"),
    ("FOUNDRY_WEB_DIR", "STUDIO_WEB_DIR"),
    ("FOUNDRY_INSTALLATION", "STUDIO_INSTALLATION"),
    (
        "FOUNDRY_BOOTSTRAP_ORGANIZATION_ID",
        "STUDIO_BOOTSTRAP_ORGANIZATION_ID",
    ),
    ("FOUNDRY_ADAM_URL", "STUDIO_HARNESS_URL"),
    (
        "FOUNDRY_ADAM_SERVICE_SECRET",
        "STUDIO_HARNESS_SERVICE_SECRET",
    ),
    (
        "FOUNDRY_ADAM_SERVICE_AUDIENCE",
        "STUDIO_HARNESS_SERVICE_AUDIENCE",
    ),
    ("FOUNDRY_HORDE_URL", "STUDIO_HORDE_URL"),
    ("FOUNDRY_RELEASES_URL", "STUDIO_RELEASES_URL"),
    ("FOUNDRY_SIGNALS_URL", "STUDIO_SIGNALS_URL"),
    (
        "FOUNDRY_BACKEND_CREDENTIALS_JSON",
        "STUDIO_BACKEND_CREDENTIALS_JSON",
    ),
    ("FOUNDRY_ACCEPTANCE_KEY", "STUDIO_ACCEPTANCE_KEY"),
    (
        "FOUNDRY_ORGANIZATION_EXECUTION_JSON",
        "STUDIO_ORGANIZATION_EXECUTION_JSON",
    ),
    (
        "FOUNDRY_RETAINED_ORGANIZATION_EXECUTION_JSON",
        "STUDIO_RETAINED_ORGANIZATION_EXECUTION_JSON",
    ),
    (
        "FOUNDRY_RETAINED_RUNTIME_TRANSPORT_JSON",
        "STUDIO_RETAINED_RUNTIME_TRANSPORT_JSON",
    ),
    (
        "FOUNDRY_RUNTIME_OWNER_ALIASES_JSON",
        "STUDIO_RUNTIME_OWNER_ALIASES_JSON",
    ),
    ("FOUNDRY_GOOGLE_CLIENT_ID", "STUDIO_GOOGLE_CLIENT_ID"),
    (
        "FOUNDRY_GOOGLE_CLIENT_SECRET",
        "STUDIO_GOOGLE_CLIENT_SECRET",
    ),
    ("FOUNDRY_BOOTSTRAP_SUBJECT", "STUDIO_BOOTSTRAP_SUBJECT"),
    ("FOUNDRY_LOCAL_AUTH", "STUDIO_LOCAL_AUTH"),
    (
        "FOUNDRY_LOCAL_SETUP_TOKEN_FILE",
        "STUDIO_LOCAL_SETUP_TOKEN_FILE",
    ),
    ("FOUNDRY_FEDERATION_MODE", "STUDIO_FEDERATION_MODE"),
    ("FOUNDRY_OIDC_PROVIDERS_JSON", "STUDIO_OIDC_PROVIDERS_JSON"),
    ("FOUNDRY_TUARA_API_KEY", "TUARA_API_KEY"),
    ("STUDIO_TUARA_API_KEY", "TUARA_API_KEY"),
    (
        "FOUNDRY_MAINTENANCE_AUTHORITY_TOKEN",
        "STUDIO_MAINTENANCE_AUTHORITY_TOKEN",
    ),
    ("FOUNDRY_SMOKE_TOKEN", "STUDIO_SMOKE_TOKEN"),
    ("ADAM_FOUNDRY_TOOLS_URL", "ADAM_STUDIO_TOOLS_URL"),
    ("ADAM_FOUNDRY_SERVICE_SECRET", "ADAM_STUDIO_SERVICE_SECRET"),
    (
        "ADAM_FOUNDRY_SERVICE_AUDIENCE",
        "ADAM_STUDIO_SERVICE_AUDIENCE",
    ),
    (
        "ADAM_FOUNDRY_ORGANIZATION_EXECUTION_JSON",
        "ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON",
    ),
];

pub(super) fn canonical(environment: &Environment) -> Result<Environment> {
    let mut result = environment.clone();
    for &(old, new) in RENAMES {
        if let Some(value) = environment.get(old) {
            ensure!(
                result.get(new).is_none_or(|current| current == value),
                "conflicting legacy and canonical environment names: {old} and {new}"
            );
            result.remove(old);
            result.insert(new.into(), value.clone());
        }
    }
    Ok(result)
}

/// Persist only after the caller's configuration/owner checks have succeeded.
pub(super) fn persist(path: &Path, value: &serde_json::Value) -> Result<()> {
    if let Ok(metadata) = fs::symlink_metadata(path) {
        ensure!(
            metadata.is_file() && !metadata.file_type().is_symlink(),
            "runtime configuration must be a regular file"
        );
    }
    let parent = path
        .parent()
        .context("runtime configuration parent missing")?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    file.write_all(&serde_json::to_vec_pretty(value)?)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn equal_names_collapse_but_unknown_names_and_audience_values_do_not_change() {
        let input = Environment::from([
            ("FOUNDRY_BIND".into(), "127.0.0.1:1".into()),
            ("STUDIO_BIND".into(), "127.0.0.1:1".into()),
            (
                "ADAM_FOUNDRY_SERVICE_AUDIENCE".into(),
                "adam-foundry".into(),
            ),
            ("FOUNDRY_UNRECOGNIZED_SETTING".into(), "untouched".into()),
        ]);
        let output = canonical(&input).unwrap();
        assert!(!output.contains_key("FOUNDRY_BIND"));
        assert_eq!(output["ADAM_STUDIO_SERVICE_AUDIENCE"], "adam-foundry");
        assert_eq!(output["FOUNDRY_UNRECOGNIZED_SETTING"], "untouched");
        assert_eq!(canonical(&output).unwrap(), output);
        assert!(input.contains_key("FOUNDRY_BIND"));
    }
}

#[cfg(test)]
mod router_tests {
    use super::*;

    #[test]
    fn migrates_old_tuara_inputs_and_rejects_ambiguous_credentials() {
        for old in ["FOUNDRY_TUARA_API_KEY", "STUDIO_TUARA_API_KEY"] {
            let input = Environment::from([(old.into(), "synthetic-key".into())]);
            let output = canonical(&input).unwrap();
            assert_eq!(output["TUARA_API_KEY"], "synthetic-key");
            assert!(!output.contains_key(old));
            assert_eq!(canonical(&output).unwrap(), output);
        }
        let input = Environment::from([
            ("FOUNDRY_TUARA_API_KEY".into(), "one".into()),
            ("STUDIO_TUARA_API_KEY".into(), "two".into()),
        ]);
        assert!(canonical(&input).is_err());
        let input = Environment::from([
            ("STUDIO_TUARA_API_KEY".into(), "one".into()),
            ("TUARA_API_KEY".into(), "two".into()),
        ]);
        assert!(canonical(&input).is_err());
    }
}
