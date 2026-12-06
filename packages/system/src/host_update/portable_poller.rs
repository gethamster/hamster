//! Installation-owned macOS reconciliation independent of the Studio process.
use super::{engine::Engine, portable_launcher};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

// launchd does not inherit the installing shell's PATH. Include the standard
// Apple Silicon and Intel Homebrew locations for authenticated GitHub downloads.
const UPDATER_PATH: &str = "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin";

fn xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn definition(
    state: &Path,
    scope: &str,
    launcher: &Path,
    config: Option<&Path>,
) -> Result<(String, String)> {
    ensure!(
        state.is_absolute() && launcher.is_absolute(),
        "updater paths must be absolute"
    );
    ensure!(
        ["local", "standalone"].contains(&scope),
        "invalid updater scope"
    );
    let identity = format!("{:x}", Sha256::digest(state.as_os_str().as_encoded_bytes()));
    let label = format!("dev.hamster.system.updates.{}", &identity[..16]);
    let mut arguments = vec![
        launcher.to_string_lossy().into_owned(),
        "update".into(),
        "--poll".into(),
        "--scope".into(),
        scope.into(),
        "--state-dir".into(),
        state.to_string_lossy().into_owned(),
    ];
    if let Some(config) = config {
        ensure!(
            config.is_absolute(),
            "private updater configuration must be absolute"
        );
        arguments.extend(["--config".into(), config.to_string_lossy().into_owned()]);
    }
    let arguments = arguments
        .iter()
        .map(|arg| format!("<string>{}</string>", xml(arg)))
        .collect::<String>();
    Ok((
        label.clone(),
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict><key>Label</key><string>{label}</string><key>ProgramArguments</key><array>{arguments}</array><key>EnvironmentVariables</key><dict><key>PATH</key><string>{UPDATER_PATH}</string></dict><key>RunAtLoad</key><true/><key>StartInterval</key><integer>60</integer><key>ProcessType</key><string>Standard</string><key>LimitLoadToSessionType</key><array><string>Aqua</string><string>Background</string></array><key>StandardOutPath</key><string>/dev/null</string><key>StandardErrorPath</key><string>/dev/null</string></dict></plist>\n"
        ),
    ))
}

/// Read only this installation's existing launchd definition for GC retention.
pub(super) fn registered_launcher_digest(state: &Path) -> Result<Option<String>> {
    use std::os::unix::fs::MetadataExt;
    let Some(home) = std::env::var_os("HOME") else {
        return Ok(None);
    };
    let identity = format!("{:x}", Sha256::digest(state.as_os_str().as_encoded_bytes()));
    let path = PathBuf::from(home)
        .join("Library/LaunchAgents")
        .join(format!(
            "dev.hamster.system.updates.{}.plist",
            &identity[..16]
        ));
    let metadata = match fs::symlink_metadata(&path) {
        Ok(value) => value,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        metadata.is_file()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o022 == 0
            && metadata.len() <= 64 * 1024,
        "untrusted updater definition; cleanup held"
    );
    registered_digest(&fs::read_to_string(path)?, state).map(Some)
}
fn registered_digest(plist: &str, state: &Path) -> Result<String> {
    let prefix = format!(
        "<key>ProgramArguments</key><array><string>{}/",
        xml(&state.join("updates/launchers").to_string_lossy())
    );
    let remainder = plist
        .split_once(&prefix)
        .context("unrecognized updater definition; cleanup held")?
        .1;
    let (digest, suffix) = remainder
        .split_once("/system</string>")
        .context("invalid updater launcher; cleanup held")?;
    ensure!(
        super::model::hex(digest, 64)
            && suffix.starts_with("<string>update</string><string>--poll</string>"),
        "invalid updater launcher; cleanup held"
    );
    Ok(digest.into())
}

pub(super) fn register(engine: &Engine<'_>, scope: &str, config: Option<&Path>) -> Result<()> {
    if !cfg!(target_os = "macos") {
        return Ok(());
    }
    let _lease = super::state::MaintenanceLease::acquire(&engine.config.state_dir)?;
    let selected = engine.controller_catalog_locked()?;
    if cfg!(test) {
        return Ok(());
    }
    let launcher = portable_launcher::stage_selected(&engine.config.state_dir, &selected)?
        .context("automatic updates require a verified System helper")?;
    let digest = selected["profile"]["artifacts"]["system-helper"]["sha256"]
        .as_str()
        .context("selected helper digest missing")?;
    register_launcher(&engine.config.state_dir, scope, config, &launcher, digest)
}

// A headless login has a user domain without a GUI login domain. Keep this
// installation's existing registration when a GUI login later appears, so
// the same poller is not loaded into both domains.
fn registration_domain(
    uid: u32,
    label: &str,
    mut exists: impl FnMut(&str) -> Result<bool>,
) -> Result<String> {
    let domains = [format!("gui/{uid}"), format!("user/{uid}")];
    for domain in &domains {
        if exists(&format!("{domain}/{label}"))? {
            return Ok(domain.clone());
        }
    }
    for domain in domains {
        if exists(&domain)? {
            return Ok(domain);
        }
    }
    anyhow::bail!(
        "launchd user domain unavailable; sign in again before installing automatic updates"
    )
}

pub(super) fn register_launcher(
    state: &Path,
    scope: &str,
    config: Option<&Path>,
    launcher: &Path,
    digest: &str,
) -> Result<()> {
    if !cfg!(target_os = "macos") || cfg!(test) {
        return Ok(());
    }
    use std::os::unix::fs::MetadataExt;
    ensure!(
        super::model::hex(digest, 64)
            && launcher == state.join("updates/launchers").join(digest).join("system"),
        "reader launcher identity differs"
    );
    super::state::State::new(state)?.write(
        "poller-launcher.json",
        &serde_json::json!({"sha256":digest}),
    )?;
    let (label, plist) = definition(state, scope, launcher, config)?;
    let home =
        PathBuf::from(std::env::var_os("HOME").context("installation owner home unavailable")?);
    let agents = home.join("Library/LaunchAgents");
    ensure!(
        home.is_absolute(),
        "installation owner home must be absolute"
    );
    fs::create_dir_all(&agents)?;
    for directory in [&home, &home.join("Library"), &agents] {
        let metadata = fs::symlink_metadata(directory)?;
        ensure!(
            metadata.is_dir()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.mode() & 0o022 == 0,
            "updater LaunchAgents directory must be owner-controlled"
        );
    }
    let path = agents.join(format!("{label}.plist"));
    let domain = registration_domain(unsafe { libc::geteuid() }, &label, |target| {
        Ok(Command::new("launchctl")
            .args(["print", target])
            .output()?
            .status
            .success())
    })?;
    let target = format!("{domain}/{label}");
    let registered = Command::new("launchctl")
        .args(["print", &target])
        .output()?
        .status
        .success();
    let unchanged = fs::read(&path).is_ok_and(|bytes| bytes == plist.as_bytes());
    if registered && unchanged {
        return Ok(());
    }
    if registered {
        ensure!(
            Command::new("launchctl")
                .args(["bootout", &target])
                .status()?
                .success(),
            "cannot replace registered automatic updater"
        );
    }
    super::portable::write_private(&path, plist.as_bytes())?;
    ensure!(
        Command::new("launchctl")
            .args(["bootstrap", &domain])
            .arg(&path)
            .status()?
            .success(),
        "automatic updater registration failed"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn headless_install_uses_existing_user_domain_without_creating_a_gui_login() -> Result<()> {
        let mut probes = Vec::new();
        let domain = registration_domain(502, "owned", |target| {
            probes.push(target.to_owned());
            Ok(target == "user/502")
        })?;
        assert_eq!(domain, "user/502");
        assert_eq!(
            probes,
            ["gui/502/owned", "user/502/owned", "gui/502", "user/502"]
        );
        Ok(())
    }

    #[test]
    fn gui_install_preserves_its_login_domain_and_existing_headless_job_stays_unique() -> Result<()>
    {
        assert_eq!(
            registration_domain(501, "owned", |target| Ok(
                target == "gui/501" || target == "user/501"
            ))?,
            "gui/501"
        );
        assert_eq!(
            registration_domain(502, "owned", |target| Ok(matches!(
                target,
                "gui/502" | "user/502" | "user/502/owned"
            )))?,
            "user/502"
        );
        assert_eq!(
            registration_domain(501, "owned", |target| Ok(target == "gui/501/owned"))?,
            "gui/501"
        );
        assert!(registration_domain(502, "owned", |_| Ok(false)).is_err());
        assert!(
            registration_domain(502, "owned", |_| anyhow::bail!(
                "launchctl could not execute"
            ))
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn legacy_registration_retains_exact_anchor_after_later_helper_updates() -> Result<()> {
        let state = Path::new("/Users/test/state & work");
        let digest = "a".repeat(64);
        let launcher = state.join("updates/launchers").join(&digest).join("system");
        let (_, plist) = definition(state, "local", &launcher, None)?;
        assert_eq!(registered_digest(&plist, state)?, digest);
        assert!(registered_digest(&plist, Path::new("/unrelated")).is_err());
        Ok(())
    }
    #[test]
    fn launchd_uses_verified_installation_helper_without_shell_or_studio() -> Result<()> {
        let (label, plist) = definition(
            Path::new("/Users/test/state & work"),
            "local",
            Path::new("/Users/test/state/updates/launchers/digest/system"),
            Some(Path::new("/Users/test/private config.json")),
        )?;
        assert!(label.starts_with("dev.hamster.system.updates."));
        assert!(plist.contains("<integer>60</integer>"));
        assert!(plist.contains("state &amp; work"));
        assert!(plist.contains("<string>--poll</string>"));
        assert!(plist.contains("<string>/Users/test/private config.json</string>"));
        // A Background job is throttled on CPU and disk whenever the Mac is busy: an
        // update that hashes and unpacks gigabytes then runs for hours, holding the lease.
        assert!(plist.contains("<key>ProcessType</key><string>Standard</string>"));
        assert!(!plist.contains("<key>ProcessType</key><string>Background</string>"));
        assert!(plist.contains("<key>LimitLoadToSessionType</key><array><string>Aqua</string><string>Background</string></array>"));
        assert!(plist.contains(concat!(
            "<key>EnvironmentVariables</key><dict><key>PATH</key>",
            "<string>/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin</string></dict>"
        )));
        assert!(!plist.contains("/bin/sh"));
        assert!(!plist.contains("Studio"));
        assert_ne!(
            label,
            definition(
                Path::new("/Users/test/another"),
                "local",
                Path::new("/bin/system"),
                None
            )?
            .0
        );
        Ok(())
    }
}
