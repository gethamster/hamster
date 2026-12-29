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
/// Whether Studio offers this thread the built-in coding session (`hostedCoding` in its
/// desired environment), as the owner last published it.
const CODING_PATH: &str = "/sandbox/.system-minion/coding.json";
const TOKEN_KEYS: &[&str] = &[
    "OPENROUTER_API_KEY",
    "TUARA_API_KEY",
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "SYSTEM_CODEX_ACCESS_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
];
const GITHUB_TOKEN_KEYS: &[&str] = &["GITHUB_INSTALLATION_TOKEN", "GITHUB_USER_TOKEN"];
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
            ensure!(token_key(key), "Unknown provider environment key");
            validate_reference(value)?;
        }
    }
    Ok(())
}

fn git_token_key(key: &str) -> bool {
    GITHUB_TOKEN_KEYS.contains(&key)
        || key.strip_prefix("OUR_GIT_TOKEN_").is_some_and(|id| {
            id.len() == 32
                && id
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
}

fn token_key(key: &str) -> bool {
    TOKEN_KEYS.contains(&key) || git_token_key(key)
}

fn validate_reference(value: &str) -> Result<()> {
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
    Ok(())
}

/// Called in a fresh OpenShell exec after its provider attachments converge.
/// `--codex-account ID` supplies the Codex account the gateway does not project.
/// With `--hosted-coding true|false`, publishes only whether the built-in coding session may
/// start. The owner runs it as its own call: an agent from before it refuses the flag.
pub fn main(args: &[String]) -> Result<()> {
    let account = match args {
        [] => None,
        [flag, account] if flag == "--codex-account" => Some(account.clone()),
        [flag, offered] if flag == "--hosted-coding" => {
            let offered = match offered.as_str() {
                "true" => true,
                "false" => false,
                _ => anyhow::bail!("--hosted-coding takes true or false"),
            };
            return write_coding(Path::new(CODING_PATH), offered);
        }
        _ => anyhow::bail!(
            "usage: provider-environment [--codex-account ID | --hosted-coding true|false]"
        ),
    };
    let mut values: BTreeMap<String, String> = std::env::vars_os()
        .filter_map(|(key, value)| {
            let key = key.into_string().ok()?;
            if key == ACCOUNT_KEY || token_key(&key) {
                Some((key, value.into_string().ok()?))
            } else {
                None
            }
        })
        .collect();
    if let Some(account) = account {
        values.entry(ACCOUNT_KEY.to_owned()).or_insert(account);
    }
    write(Path::new(PATH), &values)
}

fn write(path: &Path, values: &BTreeMap<String, String>) -> Result<()> {
    validate(values)?;
    let directory = private_directory(path)?;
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

fn private_directory(path: &Path) -> Result<&Path> {
    let directory = path
        .parent()
        .context("Provider environment directory is missing")?;
    let metadata = fs::symlink_metadata(directory)?;
    ensure!(
        metadata.is_dir() && metadata.permissions().mode() & 0o077 == 0,
        "Provider environment directory must be private"
    );
    Ok(directory)
}

fn write_coding(path: &Path, offered: bool) -> Result<()> {
    let directory = private_directory(path)?;
    let temporary = directory.join(format!(".coding-{}", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(&serde_json::to_vec(
            &serde_json::json!({"hostedCoding": offered}),
        )?)?;
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

fn read_coding(path: &Path) -> bool {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return false;
    };
    metadata.is_file()
        && metadata.len() <= 1024
        && metadata.permissions().mode() & 0o077 == 0
        && fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .is_some_and(|value| value["hostedCoding"] == true)
}

/// Whether Studio offers this thread the built-in coding session. Absent until an owner
/// that knows the flag publishes it, which reads as not offered.
pub(crate) fn hosted_coding() -> bool {
    let boot = crate::minion::boot_file("coding.json").ok().flatten();
    offered(Path::new(CODING_PATH), boot.as_deref())
}

/// The flag a provider refresh published, else the one this generation booted with: a
/// thread's first coding call can come before its first refresh.
fn offered(published: &Path, boot: Option<&Path>) -> bool {
    if fs::symlink_metadata(published).is_ok() {
        return read_coding(published);
    }
    // The owner placed the boot file, like `session.json`, which is read the same way.
    boot.and_then(|path| fs::read(path).ok())
        .filter(|bytes| bytes.len() <= 1024)
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .is_some_and(|value| value["hostedCoding"] == true)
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
    // Git invokes its helper from a coding process that has a clean environment.
    if (crate::minion::active() || git_token_key(key))
        && let Some(value) = read(Path::new(PATH), key)?
    {
        // A present snapshot is authoritative even when a key was revoked.
        return Ok(value);
    }
    let value = std::env::var(key).ok();
    if git_token_key(key)
        && let Some(reference) = &value
    {
        validate_reference(reference)?;
    }
    Ok(value)
}

/// The current reference of a model key, for Adam. It asks for one only when this process
/// started without it: a person connected the provider later. A snapshot that cannot be read
/// answers nothing, and the model is then refused as one without a key.
pub(crate) fn connected_key(key: &str) -> Option<String> {
    var(key).ok().flatten()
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
            (
                "CLAUDE_CODE_OAUTH_TOKEN".into(),
                "openshell:resolve:env:v2_CLAUDE_CODE_OAUTH_TOKEN".into(),
            ),
        ]);
        write(&path, &replacement).unwrap();
        // A subscription connected after boot reaches coding sessions through the snapshot.
        assert_eq!(
            read(&path, "CLAUDE_CODE_OAUTH_TOKEN").unwrap(),
            Some(Some(
                "openshell:resolve:env:v2_CLAUDE_CODE_OAUTH_TOKEN".into()
            ))
        );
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
    fn the_hosted_coding_flag_is_published_privately_and_absent_reads_as_not_offered() {
        let root = tempfile::tempdir().unwrap();
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let path = root.path().join("coding.json");
        assert!(!read_coding(&path));
        write_coding(&path, true).unwrap();
        assert!(read_coding(&path));
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
        write_coding(&path, false).unwrap();
        assert!(!read_coding(&path));
        write_coding(&path, true).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(
            !read_coding(&path),
            "a file others can write is not trusted"
        );
        assert!(super::main(&["--hosted-coding".into(), "yes".into()]).is_err());
    }

    #[test]
    fn the_boot_flag_offers_the_session_until_a_refresh_publishes_its_own() {
        let root = tempfile::tempdir().unwrap();
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let (published, boot) = (
            root.path().join("coding.json"),
            root.path().join("boot.json"),
        );
        assert!(!offered(&published, None));
        assert!(!offered(&published, Some(&boot)), "no boot file");
        fs::write(&boot, br#"{"hostedCoding":true}"#).unwrap();
        assert!(offered(&published, Some(&boot)));
        write_coding(&published, false).unwrap();
        assert!(!offered(&published, Some(&boot)), "the refresh wins");
        fs::write(&boot, br#"{"hostedCoding":false}"#).unwrap();
        write_coding(&published, true).unwrap();
        assert!(offered(&published, Some(&boot)));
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

    #[test]
    fn preserves_distinct_git_references_and_rejects_invalid_aliases() {
        let first = "OUR_GIT_TOKEN_0123456789abcdef0123456789abcdef";
        let second = "OUR_GIT_TOKEN_11111111111111111111111111111111";
        let placeholder = |key: &str| format!("openshell:resolve:env:v1_{key}");
        let values = [
            first,
            second,
            "GITHUB_INSTALLATION_TOKEN",
            "GITHUB_USER_TOKEN",
        ]
        .map(|key| (key.to_owned(), placeholder(key)))
        .into();
        assert!(validate(&values).is_ok());
        for invalid in [
            "OUR_GIT_TOKEN",
            "OUR_GIT_TOKEN_123",
            "OUR_GIT_TOKEN_FF123456789abcdef0123456789abcdef",
        ] {
            assert!(validate(&BTreeMap::from([(invalid.into(), placeholder(invalid))])).is_err());
        }
        assert!(validate(&BTreeMap::from([(first.into(), "real-secret".into())])).is_err());
    }
}
