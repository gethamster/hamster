//! Current OpenShell references for a long-running agent after provider changes.
//!
//! A fresh OpenShell exec receives the latest provider environment. Its private
//! snapshot contains references only; the gateway still owns every credential.
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
};

const PATH: &str = "/sandbox/.system-minion/provider-environment.json";
const TOKEN_KEYS: &[&str] = &[
    "OPENROUTER_API_KEY",
    "TUARA_API_KEY",
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "SYSTEM_CODEX_ACCESS_TOKEN",
];
const ACCOUNT_KEY: &str = "CODEX_ACCOUNT_ID";
const MAX_BYTES: u64 = 32_768;

/// A provider account identifier: short printable ASCII, never a credential.
pub fn valid_account(value: &str) -> bool {
    !value.is_empty() && value.len() <= 256 && value.bytes().all(|byte| byte.is_ascii_graphic())
}

fn validate(values: &BTreeMap<String, String>) -> Result<()> {
    for (key, value) in values {
        if key == ACCOUNT_KEY {
            ensure!(valid_account(value), "Invalid provider account identifier");
        } else {
            ensure!(
                TOKEN_KEYS.contains(&key.as_str()),
                "Unknown provider environment key"
            );
            let identity = value
                .strip_prefix("openshell:resolve:env:")
                .or_else(|| value.strip_prefix("sk-OPENSHELL-RESOLVE-ENV-"))
                .context("Provider environment must contain only OpenShell references")?;
            ensure!(
                !identity.is_empty()
                    && identity.len() < 2048
                    && identity
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte)),
                "Invalid OpenShell provider reference"
            );
        }
    }
    Ok(())
}

/// Called in a fresh OpenShell exec after its provider attachments converge.
/// `--codex-account ID` supplies the Codex account the gateway does not project.
pub fn main(args: &[String]) -> Result<()> {
    let account = match args {
        [] => None,
        [flag, account] if flag == "--codex-account" => Some(account.clone()),
        _ => anyhow::bail!("usage: provider-environment [--codex-account ID]"),
    };
    let mut values: BTreeMap<String, String> = TOKEN_KEYS
        .iter()
        .copied()
        .chain([ACCOUNT_KEY])
        .filter_map(|key| std::env::var(key).ok().map(|value| (key.to_owned(), value)))
        .collect();
    if let Some(account) = account {
        values.entry(ACCOUNT_KEY.to_owned()).or_insert(account);
    }
    write(Path::new(PATH), &values)
}

fn write(path: &Path, values: &BTreeMap<String, String>) -> Result<()> {
    validate(values)?;
    let directory = path
        .parent()
        .context("Provider environment directory is missing")?;
    let metadata = fs::symlink_metadata(directory)?;
    ensure!(
        metadata.is_dir() && metadata.permissions().mode() & 0o077 == 0,
        "Provider environment directory must be private"
    );
    let bytes = serde_json::to_vec(values)?;
    ensure!(
        bytes.len() as u64 <= MAX_BYTES,
        "Provider environment exceeds size limit"
    );
    let temporary = directory.join(format!(".provider-environment-{}", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(&bytes)?;
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

fn read(path: &Path, key: &str) -> Result<Option<Option<String>>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        metadata.is_file()
            && metadata.len() <= MAX_BYTES
            && metadata.permissions().mode() & 0o077 == 0,
        "Provider environment must be a small private file"
    );
    let values: BTreeMap<String, String> = serde_json::from_slice(&fs::read(path)?)?;
    validate(&values)?;
    Ok(Some(values.get(key).cloned()))
}

pub(crate) fn var(key: &str) -> Result<Option<String>> {
    if crate::minion::active()
        && let Some(value) = read(Path::new(PATH), key)?
    {
        // A present snapshot is authoritative even when a key was revoked.
        return Ok(value);
    }
    Ok(std::env::var(key).ok())
}

#[cfg(test)]
mod tests {
    #[test]
    fn provider_environment_accepts_only_a_codex_account_argument() {
        assert!(super::valid_account("acct-123"));
        assert!(!super::valid_account("acct 123"));
        assert!(!super::valid_account(""));
        let error = super::main(&["--other".into(), "x".into()]).unwrap_err();
        assert!(format!("{error:#}").contains("usage"));
    }

    use super::*;

    #[test]
    fn refresh_replaces_old_keys_and_empty_snapshot_revokes_them() {
        let root = tempfile::tempdir().unwrap();
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let path = root.path().join("providers.json");
        assert_eq!(read(&path, TOKEN_KEYS[0]).unwrap(), None);
        let initial = BTreeMap::from([(
            TOKEN_KEYS[0].into(),
            "openshell:resolve:env:v1_OPENROUTER_API_KEY".into(),
        )]);
        write(&path, &initial).unwrap();
        assert_eq!(
            read(&path, TOKEN_KEYS[0]).unwrap(),
            Some(initial.get(TOKEN_KEYS[0]).cloned())
        );
        let replacement = BTreeMap::from([
            (
                "SYSTEM_CODEX_ACCESS_TOKEN".into(),
                "sk-OPENSHELL-RESOLVE-ENV-v2_SYSTEM_CODEX_ACCESS_TOKEN".into(),
            ),
            (ACCOUNT_KEY.into(), "account-id".into()),
        ]);
        write(&path, &replacement).unwrap();
        assert_eq!(read(&path, TOKEN_KEYS[0]).unwrap(), Some(None));
        assert_eq!(
            read(&path, ACCOUNT_KEY).unwrap(),
            Some(Some("account-id".into()))
        );
        write(&path, &BTreeMap::new()).unwrap();
        assert_eq!(read(&path, ACCOUNT_KEY).unwrap(), Some(None));
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
    }

    #[test]
    fn rejects_real_secrets_unknown_keys_and_untrusted_files() {
        for (key, value) in [
            (TOKEN_KEYS[0], "real-secret"),
            ("UNEXPECTED", "openshell:resolve:env:KEY"),
            (TOKEN_KEYS[0], "openshell:resolve:env:bad/reference"),
            (ACCOUNT_KEY, "bad\naccount"),
        ] {
            assert!(validate(&BTreeMap::from([(key.into(), value.into())])).is_err());
        }
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("providers.json");
        fs::write(&path, b"{}").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read(&path, TOKEN_KEYS[0]).is_err());
        let link = root.path().join("link.json");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(read(&link, TOKEN_KEYS[0]).is_err());
    }
}
