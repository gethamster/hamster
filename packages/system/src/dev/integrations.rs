//! Installation-owned Studio integration settings survive checkout changes.
use super::{layout::Layout, secrets::private_file};
use anyhow::{Result, ensure};
use std::{collections::BTreeMap, fs, os::unix::fs::PermissionsExt, path::Path};

const KEYS: &[&str] = &[
    "STUDIO_SIGNALS_URL",
    "STUDIO_BACKEND_CREDENTIALS_JSON",
    "STUDIO_SIGNALS_DIAGNOSIS_BINDINGS_JSON",
    "STUDIO_SIGNALS_DISCOVERY_GRANTS_JSON",
    "STUDIO_SIGNALS_GITHUB_GRANTS_JSON",
    "STUDIO_FEEDBACK_MAINTENANCE_PROJECT_ID",
    "STUDIO_HOSTED_FEEDBACK_SENDERS_JSON",
];

const RETIRED_KEYS: [&str; 1] = ["STUDIO_HOSTED_FEEDBACK_RELAY_TOKEN_FILE"];

fn read(path: &Path) -> Result<BTreeMap<String, String>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        metadata.is_file() && metadata.permissions().mode() & 0o077 == 0,
        "Studio integrations must be in a private regular file"
    );
    ensure!(
        metadata.len() <= 1_048_576,
        "Studio integrations file is too large"
    );
    let mut values: BTreeMap<String, String> = serde_json::from_slice(&fs::read(path)?)?;
    values.retain(|key, _| !RETIRED_KEYS.contains(&key.as_str()));
    ensure!(
        values.keys().all(|key| KEYS.contains(&key.as_str())),
        "Unknown Studio integration setting"
    );
    Ok(values)
}

pub fn environment(layout: &Layout) -> Result<BTreeMap<String, String>> {
    let path = layout.path("studio-integrations.json");
    let mut values = read(&path)?;
    // Explicit operator input wins, then becomes the installation's retained
    // configuration. No credentials or project identities are inferred.
    for key in KEYS {
        if let Ok(value) = std::env::var(key) {
            values.insert((*key).into(), value);
        }
    }
    if !values.is_empty() {
        private_file(&path, &serde_json::to_vec_pretty(&values)?)?;
    }
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retained_settings_are_private_and_reject_other_process_configuration() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("studio-integrations.json");
        assert!(read(&path).unwrap().is_empty());
        private_file(&path, br#"{"STUDIO_SIGNALS_URL":"http://127.0.0.1:18941"}"#).unwrap();
        assert_eq!(
            read(&path).unwrap()["STUDIO_SIGNALS_URL"],
            "http://127.0.0.1:18941"
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read(&path).is_err());
        private_file(&path, br#"{"SYSTEM_AGENT_MODEL_PROVIDER":"other"}"#).unwrap();
        assert!(read(&path).is_err());
    }

    #[test]
    fn a_saved_relay_token_setting_is_dropped_so_the_stack_still_starts() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("studio-integrations.json");
        private_file(
            &path,
            br#"{"STUDIO_FEEDBACK_MAINTENANCE_PROJECT_ID":"9cd65f40-3d65-4c62-8b6f-6dd731c0adeb","STUDIO_HOSTED_FEEDBACK_RELAY_TOKEN_FILE":"/tmp/relay-token"}"#,
        )
        .unwrap();
        let values = read(&path).unwrap();
        assert_eq!(
            values.keys().collect::<Vec<_>>(),
            ["STUDIO_FEEDBACK_MAINTENANCE_PROJECT_ID"]
        );
    }
}
