use super::*;
use chrono::Timelike;
use fs2::FileExt;
use std::{fs::File, os::unix::fs::OpenOptionsExt, process::Command};
pub(super) struct Lease(File);
impl Drop for Lease {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.0);
    }
}
pub(super) fn lease(config: &Config) -> Result<Lease> {
    let path = config.state_dir.join(".maintenance.lock");
    config::no_symlinks(&path)?;
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    ensure!(
        file.metadata()?.is_file(),
        "host maintenance lease must be a regular file"
    );
    file.try_lock_exclusive()
        .context("another host maintenance operation is active")?;
    Ok(Lease(file))
}
pub(super) fn available(config: &Config) -> Result<()> {
    ensure!(
        !config.state_dir.join("updates/quiesced.json").exists(),
        "tenant is quiesced; an explicit matching resume operation is required"
    );
    Ok(())
}
fn os_available(config: &Config) -> Result<()> {
    available(config)?;
    let resume = config.state_dir.join("updates/resume-pending.json");
    config::no_symlinks(&resume)?;
    ensure!(
        !resume.exists(),
        "an unfinished resume operation requires recovery before OS maintenance"
    );
    let reader = config.state_dir.join("updates/reader-journal.json");
    config::no_symlinks(&reader)?;
    ensure!(
        !reader.exists(),
        "an unfinished reader installation requires recovery before OS maintenance"
    );
    // Every durable journal is unfinished: successful apply/restore removes it.
    // Do not parse or follow it, since malformed entries also require recovery.
    let journal = config.state_dir.join("updates/journal.json");
    config::no_symlinks(&journal)?;
    match fs::symlink_metadata(journal) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).context("cannot verify application update recovery state"),
        Ok(_) => {
            anyhow::bail!("an unfinished application update requires explicit rollback recovery")
        }
    }
}
pub(super) fn in_window(hour: u32) -> bool {
    hour == 3
}
pub(super) fn run(config: &Config) -> Result<Value> {
    lifecycle::root()?;
    maintain(
        config,
        || chrono::Utc::now().hour(),
        |args| {
            if args == ["reboot"] {
                lifecycle::systemctl(args)?;
                return Ok(());
            }
            ensure!(
                Command::new(args[0])
                    .args(&args[1..])
                    .env("DEBIAN_FRONTEND", "noninteractive")
                    .status()?
                    .success(),
                "OS security maintenance command failed"
            );
            Ok(())
        },
        || Path::new("/var/run/reboot-required").exists(),
    )
}
pub(super) fn maintain(
    config: &Config,
    mut hour: impl FnMut() -> u32,
    mut command: impl FnMut(&[&str]) -> Result<()>,
    reboot_required: impl Fn() -> bool,
) -> Result<Value> {
    ensure!(
        in_window(hour()),
        "OS maintenance is restricted to 03:00–04:00 UTC"
    );
    let _lease = lease(config)?;
    os_available(config)?;
    command(&["/usr/bin/apt-get", "update"])?;
    os_available(config)?;
    command(&["/usr/bin/unattended-upgrade"])?;
    let reboot = reboot_required();
    if reboot && in_window(hour()) {
        os_available(config)?;
        command(&["reboot"])?;
        return Ok(json!({"security_updates":"applied","reboot":"requested"}));
    }
    Ok(
        json!({"security_updates":"applied","reboot_required":reboot,"reboot":"next_maintenance_window"}),
    )
}

pub(super) fn configure() -> Result<()> {
    #[cfg(test)]
    if super::mock::enabled() {
        return Ok(());
    }
    configure_under(Path::new("/etc"))
}
pub(super) fn configure_under(etc: &Path) -> Result<()> {
    fs::create_dir_all(etc.join("apt/apt.conf.d"))?;
    fs::write(
        etc.join("apt/apt.conf.d/99system-maintenance"),
        r#"// System owns the maintenance lease and UTC reboot window.
APT::Periodic::Enable "0";
Unattended-Upgrade::Automatic-Reboot "false";
#clear Unattended-Upgrade::Allowed-Origins;
Unattended-Upgrade::Allowed-Origins {
    "${distro_id}:${distro_codename}-security";
    "${distro_id}ESMApps:${distro_codename}-apps-security";
    "${distro_id}ESM:${distro_codename}-infra-security";
};
"#,
    )?;
    for timer in ["apt-daily.timer", "apt-daily-upgrade.timer"] {
        lifecycle::systemctl(&["disable", "--now", timer])?;
    }
    fs::create_dir_all(etc.join("systemd/journald.conf.d"))?;
    fs::write(
        etc.join("systemd/journald.conf.d/system-bounds.conf"),
        "[Journal]\nSystemMaxUse=100M\nRuntimeMaxUse=32M\nMaxFileSec=1day\nMaxRetentionSec=7day\n",
    )?;
    lifecycle::systemctl(&["restart", "systemd-journald.service"])?;
    Ok(())
}
