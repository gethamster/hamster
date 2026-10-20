//! Elastic APFS storage for local contributor sandboxes, separate from installations.
use anyhow::{Context, Result, ensure};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Record {
    version: u32,
    uid: u32,
    container_uuid: String,
    volume_uuid: Option<String>,
    label: String,
    mountpoint: PathBuf,
    phase: String,
}

fn check_path(path: &Path) -> Result<()> {
    let text = path.to_str().context("development paths must be UTF-8")?;
    ensure!(
        path.is_absolute() && path.parent().is_some(),
        "development state must be an absolute path"
    );
    ensure!(
        text.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/_.-".contains(&b))
            && !text.split('/').any(|part| part == "." || part == "..")
            && !text.contains("//"),
        "development paths must be physical paths without whitespace or traversal"
    );
    for ancestor in path.ancestors() {
        if let Ok(meta) = fs::symlink_metadata(ancestor) {
            ensure!(
                !meta.file_type().is_symlink(),
                "development paths must not traverse symlinks"
            );
        }
        ensure!(
            !ancestor.join(".git").exists(),
            "development state must be outside Git checkouts"
        );
    }
    ensure!(
        !path.components().any(|p| matches!(p, Component::ParentDir)),
        "invalid development path"
    );
    Ok(())
}
fn macos() -> Result<()> {
    ensure!(
        cfg!(target_os = "macos"),
        "development APFS volumes require macOS"
    );
    ensure!(
        unsafe { libc::getuid() } != 0,
        "run as the login user, not root"
    );
    Ok(())
}
fn text(path: &Path) -> &str {
    path.to_str().expect("validated UTF-8 path")
}
fn command(program: &str, args: &[&str]) -> Result<Vec<u8>> {
    let output = Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("cannot execute {program}"))?;
    ensure!(
        output.status.success(),
        "{program} failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(output.stdout)
}
fn sudo(program: &str, args: &[&str]) -> Result<Vec<u8>> {
    command("/usr/bin/sudo", &[&["-n", program][..], args].concat()).context(
        "privileged volume operation failed; authenticate with sudo in your terminal, then retry",
    )
}
fn plist(bytes: &[u8]) -> Result<Value> {
    let mut child = Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .context("missing plist input")?
        .write_all(bytes)?;
    let output = child.wait_with_output()?;
    ensure!(
        output.status.success(),
        "cannot decode diskutil property list"
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}
fn info(target: &str) -> Result<Value> {
    plist(&command("/usr/sbin/diskutil", &["info", "-plist", target])?)
}
fn string<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .with_context(|| format!("diskutil omitted {key}"))
}
fn device(value: &str, volume: bool) -> bool {
    let Some(suffix) = value.strip_prefix("disk") else {
        return false;
    };
    let parts: Vec<_> = suffix.split('s').collect();
    parts.len() == if volume { 2 } else { 1 }
        && parts
            .iter()
            .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}
fn uuid(value: &str) -> bool {
    Uuid::parse_str(value).is_ok_and(|u| u.hyphenated().to_string().eq_ignore_ascii_case(value))
}
fn container() -> Result<(String, String)> {
    let data = info("/System/Volumes/Data")?;
    ensure!(
        data["FilesystemType"] == "apfs" && data["MountPoint"] == "/System/Volumes/Data",
        "cannot identify startup APFS Data volume"
    );
    let reference = string(&data, "APFSContainerReference")?;
    ensure!(device(reference, false), "invalid startup container device");
    let list = plist(&command(
        "/usr/sbin/diskutil",
        &["apfs", "list", "-plist", reference],
    )?)?;
    let items = list["Containers"]
        .as_array()
        .context("missing APFS containers")?;
    ensure!(
        items.len() == 1 && items[0]["ContainerReference"] == reference,
        "startup container lookup disagrees"
    );
    let id = string(&items[0], "APFSContainerUUID")?;
    ensure!(uuid(id), "invalid startup container UUID");
    Ok((reference.into(), id.into()))
}
fn validate_record(record: &Record) -> Result<()> {
    check_path(&record.mountpoint)?;
    ensure!(
        record.version == 1
            && record.uid > 0
            && uuid(&record.container_uuid)
            && record.mountpoint.file_name().is_some_and(|n| n == "volume")
            && record
                .label
                .starts_with(&format!("system-dev-{}-", record.uid))
            && record
                .label
                .strip_prefix(&format!("system-dev-{}-", record.uid))
                .is_some_and(uuid)
            && ["creating", "created", "configured", "ready"].contains(&record.phase.as_str())
            && record.volume_uuid.as_deref().is_none_or(uuid),
        "invalid development volume record"
    );
    ensure!(
        record.phase == "creating" || record.volume_uuid.is_some(),
        "incomplete development volume identity"
    );
    Ok(())
}
fn regular(path: &Path, owner: u32) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_file() && meta.uid() == owner && meta.mode() & 0o077 == 0,
        "unsafe development volume record"
    );
    Ok(())
}
fn load(state: &Path) -> Result<Record> {
    check_path(state)?;
    private_state(state)?;
    let path = state.join("volume.json");
    regular(&path, unsafe { libc::getuid() })?;
    let record: Record = serde_json::from_slice(&fs::read(path)?)?;
    validate_record(&record)?;
    ensure!(
        record.uid == unsafe { libc::getuid() } && record.mountpoint == state.join("volume"),
        "development volume belongs to a different owner/path"
    );
    Ok(record)
}
fn private_state(state: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(state)?;
    ensure!(
        meta.is_dir() && meta.uid() == unsafe { libc::getuid() } && meta.mode() & 0o077 == 0,
        "development state must be a private directory owned by the login user"
    );
    Ok(())
}
fn save(state: &Path, record: &Record, initial: bool) -> Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(state)?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    serde_json::to_writer_pretty(&mut temp, record)?;
    temp.as_file().sync_all()?;
    if initial {
        temp.persist_noclobber(state.join("volume.json"))?;
    } else {
        regular(&state.join("volume.json"), record.uid)?;
        temp.persist(state.join("volume.json"))?;
    }
    Ok(())
}
fn lock(state: &Path, create: bool) -> Result<File> {
    check_path(state)?;
    if !state.exists() {
        ensure!(create, "create the development volume first");
        fs::create_dir(state)
            .context("create the parent of the development state directory first")?;
        fs::set_permissions(state, fs::Permissions::from_mode(0o700))?;
    }
    private_state(state)?;
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(state.join(".volume.lock"))?;
    file.try_lock_exclusive()
        .context("another development volume operation is running")?;
    Ok(file)
}
fn verify_volume(value: &Value, record: &Record, reference: &str) -> Result<()> {
    ensure!(
        value["VolumeUUID"].as_str() == record.volume_uuid.as_deref()
            && value["FilesystemType"] == "apfs"
            && value["VolumeName"] == record.label
            && value["APFSContainerReference"] == reference,
        "recorded volume identity or container differs; refusing to adopt it"
    );
    ensure!(
        device(string(value, "DeviceIdentifier")?, true),
        "invalid APFS volume device"
    );
    Ok(())
}
fn recorded_info(record: &Record) -> Result<Value> {
    ensure!(
        record.phase != "creating",
        "volume creation was interrupted; inspect the recorded label and APFS volumes manually before retrying"
    );
    let (reference, id) = container()?;
    ensure!(
        id == record.container_uuid,
        "startup APFS container changed"
    );
    let value = info(
        record
            .volume_uuid
            .as_deref()
            .context("missing volume UUID")?,
    )?;
    verify_volume(&value, record, &reference)?;
    Ok(value)
}
fn verify_mount(record: &Record, value: &Value) -> Result<()> {
    ensure!(
        value["MountPoint"].as_str() == Some(text(&record.mountpoint))
            && value["GlobalPermissionsEnabled"] == true
            && value["WritableVolume"] == true,
        "development volume must be mounted at its recorded path, writable, with ownership enabled"
    );
    let by_path = info(text(&record.mountpoint))?;
    ensure!(
        by_path["VolumeUUID"] == value["VolumeUUID"]
            && by_path["MountPoint"] == value["MountPoint"],
        "mountpoint resolves to a different volume"
    );
    let mounts = String::from_utf8(command("/sbin/mount", &[])?)?;
    let prefix = format!(
        "/dev/{} on {} (apfs, ",
        string(value, "DeviceIdentifier")?,
        text(&record.mountpoint)
    );
    ensure!(
        mounts.lines().any(|line| line.starts_with(&prefix)
            && line
                .trim_end_matches(')')
                .split(", ")
                .any(|part| part == "nobrowse")),
        "development mount is missing nobrowse"
    );
    Ok(())
}
fn verify_marker(record: &Record) -> Result<()> {
    let marker = record.mountpoint.join(".system-dev-volume.json");
    regular(&marker, record.uid)?;
    ensure!(
        serde_json::from_slice::<Record>(&fs::read(marker)?)?
            == Record {
                phase: "ready".into(),
                ..record.clone()
            },
        "development volume ownership marker differs"
    );
    Ok(())
}
fn report(record: &Record, value: &Value) -> Value {
    let mounted = value["MountPoint"].as_str() == Some(text(&record.mountpoint));
    json!({"state":record.phase,"volume":record.mountpoint,"volumeUuid":record.volume_uuid,
        "containerUuid":record.container_uuid,"mounted":mounted,
        "encrypted":value["FileVault"],"elastic":true,"quota":null,"optimizations":optimization_status(record,mounted)})
}

pub fn plan(state: &Path) -> Result<Value> {
    macos()?;
    check_path(state)?;
    let (reference, id) = container()?;
    Ok(
        json!({"stateDirectory":state,"volume":state.join("volume"),"container":reference,
        "containerUuid":id,"filesystem":"APFS","elastic":true,"quota":null,"encrypted":false,
        "mountOptions":["rw","nobrowse","owners"],"disableSpotlight":true,"disablePersistentFSEvents":true,
        "requiresSudo":true,"existingRecord":state.join("volume.json").exists()}),
    )
}
pub fn create(state: &Path) -> Result<Value> {
    macos()?;
    check_path(state)?;
    sudo("/usr/bin/true", &[])?;
    let _lock = lock(state, true)?;
    if state.join("volume.json").symlink_metadata().is_ok() {
        return mount_record(state, &load(state)?);
    }
    ensure!(
        fs::read_dir(state)?.all(|entry| entry.is_ok_and(|e| e.file_name() == ".volume.lock")),
        "refusing to adopt a populated development state directory"
    );
    let (reference, id) = container()?;
    let uid = unsafe { libc::getuid() };
    let record = Record {
        version: 1,
        uid,
        container_uuid: id,
        volume_uuid: None,
        label: format!("system-dev-{uid}-{}", Uuid::new_v4()),
        mountpoint: state.join("volume"),
        phase: "creating".into(),
    };
    save(state, &record, true)?;
    eprintln!(
        "Creating an UNENCRYPTED elastic APFS volume; startup FileVault does not encrypt this separate volume."
    );
    sudo(
        "/usr/sbin/diskutil",
        &[
            "apfs",
            "addVolume",
            &reference,
            "APFS",
            &record.label,
            "-nomount",
        ],
    )?;
    let list = plist(&command(
        "/usr/sbin/diskutil",
        &["apfs", "list", "-plist", &reference],
    )?)?;
    let id = created_uuid(&list, &reference, &record.label)?;
    let created = Record {
        volume_uuid: Some(id),
        phase: "created".into(),
        ..record
    };
    verify_volume(
        &info(created.volume_uuid.as_deref().unwrap())?,
        &created,
        &reference,
    )?;
    save(state, &created, false)?;
    mount_record(state, &created)
}
fn created_uuid(list: &Value, reference: &str, label: &str) -> Result<String> {
    let containers = list["Containers"]
        .as_array()
        .context("missing APFS container list")?;
    ensure!(
        containers.len() == 1 && containers[0]["ContainerReference"] == reference,
        "APFS creation container differs"
    );
    let volumes = containers[0]["Volumes"]
        .as_array()
        .context("missing APFS volumes")?;
    let matches: Vec<_> = volumes.iter().filter(|v| v["Name"] == label).collect();
    ensure!(
        matches.len() == 1,
        "cannot identify the newly created volume; inspect recorded label manually"
    );
    let id = string(matches[0], "APFSVolumeUUID")?;
    ensure!(uuid(id), "invalid newly created volume UUID");
    Ok(id.into())
}
pub fn mount(state: &Path) -> Result<Value> {
    macos()?;
    let _lock = lock(state, false)?;
    sudo("/usr/bin/true", &[])?;
    mount_record(state, &load(state)?)
}
fn empty_mountpoint(path: &Path) -> Result<()> {
    if !path.exists() {
        fs::create_dir(path)?;
    }
    ensure!(
        fs::symlink_metadata(path)?.is_dir(),
        "unexpected volume mountpoint"
    );
    let output = command("/bin/df", &["-P", text(path)])?;
    let output = String::from_utf8(output)?;
    let source = output
        .lines()
        .nth(1)
        .and_then(|line| line.split_whitespace().next())
        .context("cannot identify underlying mount")?;
    ensure!(
        source
            .strip_prefix("/dev/")
            .is_some_and(|d| d.starts_with("disk")
                && d[4..].bytes().all(|b| b.is_ascii_digit() || b == b's')),
        "invalid underlying device"
    );
    ensure!(
        info(source)?["MountPoint"].as_str() != Some(text(path)),
        "an unexpected filesystem occupies the mountpoint"
    );
    ensure!(
        sudo(
            "/usr/bin/find",
            &[
                text(path),
                "-mindepth",
                "1",
                "-maxdepth",
                "1",
                "-print",
                "-quit"
            ]
        )?
        .is_empty(),
        "mountpoint contains files; refusing to hide them"
    );
    Ok(())
}
fn write_fstab(record: &Record, device: &str) -> Result<()> {
    let exe = std::env::current_exe()?;
    sudo(
        "/usr/bin/env",
        &[
            &format!("EDITOR={}", text(&exe)),
            "SYSTEM_DEV_VOLUME_EDITOR=1",
            &format!(
                "SYSTEM_DEV_VOLUME_RECORD={}",
                serde_json::to_string(record)?
            ),
            &format!("SYSTEM_DEV_VOLUME_DEVICE={device}"),
            "/usr/sbin/vifs",
        ],
    )?;
    let existing = fs::read_to_string("/etc/fstab")?;
    ensure!(
        fstab_update(&existing, record, device)? == existing,
        "fstab entry was not installed"
    );
    Ok(())
}
fn mount_record(state: &Path, record: &Record) -> Result<Value> {
    let value = recorded_info(record)?;
    let at = value["MountPoint"].as_str().unwrap_or("");
    ensure!(
        at.is_empty() || at == text(&record.mountpoint),
        "recorded volume is mounted elsewhere; close users and unmount it manually"
    );
    write_fstab(record, string(&value, "DeviceIdentifier")?)?;
    if at.is_empty() {
        empty_mountpoint(&record.mountpoint)?;
        sudo("/usr/sbin/chown", &["root:wheel", text(&record.mountpoint)])?;
        sudo("/bin/chmod", &["000", text(&record.mountpoint)])?;
        empty_mountpoint(&record.mountpoint)?;
        sudo(
            "/usr/sbin/diskutil",
            &[
                "mount",
                "nobrowse",
                "-mountOptions",
                "owners",
                "-mountPoint",
                text(&record.mountpoint),
                record.volume_uuid.as_deref().unwrap(),
            ],
        )?;
    }
    let value = recorded_info(record)?;
    verify_mount(record, &value)?;
    let configured = configure_record(state, record)?;
    let ready = Record {
        phase: "ready".into(),
        ..configured.clone()
    };
    if configured.phase == "configured" {
        // Persist configuration before remount so interrupted retries cannot skip activation.
        sudo(
            "/usr/sbin/diskutil",
            &["unmount", ready.volume_uuid.as_deref().unwrap()],
        )?;
        sudo(
            "/usr/sbin/diskutil",
            &[
                "mount",
                "nobrowse",
                "-mountOptions",
                "owners",
                "-mountPoint",
                text(&ready.mountpoint),
                ready.volume_uuid.as_deref().unwrap(),
            ],
        )?;
    }
    let final_info = recorded_info(&ready)?;
    verify_mount(&ready, &final_info)?;
    verify_marker(&ready)?;
    verify_indexing_privileged(&ready)?;
    if configured.phase == "configured" {
        save(state, &ready, false)?;
    }
    Ok(report(&ready, &final_info))
}
fn configure_record(state: &Path, record: &Record) -> Result<Record> {
    let ready = Record {
        phase: "ready".into(),
        ..record.clone()
    };
    if record.phase == "ready" || record.phase == "configured" {
        verify_marker(&ready)?;
        return Ok(record.clone());
    }
    sudo(
        "/usr/sbin/chown",
        &[
            &format!("{}:{}", record.uid, unsafe { libc::getgid() }),
            text(&record.mountpoint),
        ],
    )?;
    sudo("/bin/chmod", &["700", text(&record.mountpoint)])?;
    configure_indexing(record)?;
    let marker = ready.mountpoint.join(".system-dev-volume.json");
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(marker)
        .context("unexpected ownership marker; inspect interrupted initialization")?;
    serde_json::to_writer_pretty(&mut file, &ready)?;
    file.sync_all()?;
    let configured = Record {
        phase: "configured".into(),
        ..record.clone()
    };
    save(state, &configured, false)?;
    Ok(configured)
}
fn sudo_test(flag: &str, path: &Path) -> Result<bool> {
    let output = Command::new("/usr/bin/sudo")
        .args(["-n", "/bin/test", flag, text(path)])
        .output()?;
    ensure!(
        output.stderr.is_empty() && matches!(output.status.code(), Some(0 | 1)),
        "cannot inspect privileged volume path"
    );
    Ok(output.status.success())
}
fn configure_indexing(record: &Record) -> Result<()> {
    let directory = record.mountpoint.join(".fseventsd");
    let marker = directory.join("no_log");
    ensure!(
        !sudo_test("-L", &directory)?,
        "unexpected FSEvents directory symlink"
    );
    if sudo_test("-e", &directory)? {
        ensure!(
            sudo_test("-d", &directory)?,
            "unexpected FSEvents directory"
        );
    } else {
        sudo("/bin/mkdir", &[text(&directory)])?;
    }
    ensure!(
        !sudo_test("-L", &marker)?,
        "unexpected FSEvents no_log symlink"
    );
    if sudo_test("-e", &marker)? {
        ensure!(
            sudo_test("-f", &marker)?
                && sudo("/usr/bin/stat", &["-f", "%z", text(&marker)])? == b"0\n",
            "unexpected FSEvents no_log marker"
        );
    } else {
        sudo("/usr/bin/touch", &[text(&marker)])?;
    }
    sudo("/usr/bin/mdutil", &["-i", "off", text(&record.mountpoint)])?;
    Ok(())
}

fn spotlight_disabled(output: &str) -> Option<bool> {
    if output.contains("Indexing disabled.") || output.contains("Indexing and searching disabled.")
    {
        Some(true)
    } else if output.contains("Indexing enabled.") {
        Some(false)
    } else {
        None
    }
}
fn optimization_status(record: &Record, mounted: bool) -> Value {
    if !mounted {
        return json!({"configuredPersistentFSEventsDisabled":record.phase=="ready",
            "livePersistentFSEventsDisabled":null,"noLogVerification":"not-mounted",
            "spotlightIndexingDisabled":null});
    }
    let directory = record.mountpoint.join(".fseventsd");
    let (live, verification) = if fs::symlink_metadata(&directory).is_ok_and(|meta| !meta.is_dir())
    {
        (Some(false), "verified")
    } else {
        match fs::symlink_metadata(directory.join("no_log")) {
            Ok(meta) => (Some(meta.is_file() && meta.len() == 0), "verified"),
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                (None, "requires-administrator")
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (Some(false), "verified"),
            Err(_) => (None, "unavailable"),
        }
    };
    let spotlight = Command::new("/usr/bin/mdutil")
        .args(["-s", text(&record.mountpoint)])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| spotlight_disabled(&String::from_utf8_lossy(&out.stdout)));
    json!({"configuredPersistentFSEventsDisabled":record.phase=="ready",
        "livePersistentFSEventsDisabled":live,"noLogVerification":verification,
        "spotlightIndexingDisabled":spotlight})
}
fn verify_indexing_privileged(record: &Record) -> Result<()> {
    let directory = record.mountpoint.join(".fseventsd");
    let marker = record.mountpoint.join(".fseventsd/no_log");
    ensure!(
        !sudo_test("-L", &directory)?
            && sudo_test("-d", &directory)?
            && !sudo_test("-L", &marker)?
            && sudo_test("-f", &marker)?
            && sudo("/usr/bin/stat", &["-f", "%z", text(&marker)])? == b"0\n",
        "persistent FSEvents configuration changed; inspect the volume before reuse"
    );
    let output = sudo("/usr/bin/mdutil", &["-s", text(&record.mountpoint)])?;
    ensure!(
        spotlight_disabled(&String::from_utf8_lossy(&output)) == Some(true),
        "Spotlight indexing is not disabled on the development volume"
    );
    Ok(())
}

pub fn unmount(state: &Path) -> Result<Value> {
    macos()?;
    let _lock = lock(state, false)?;
    let record = load(state)?;
    let value = recorded_info(&record)?;
    if value["MountPoint"].as_str().is_some_and(|s| !s.is_empty()) {
        verify_mount(&record, &value)?;
        verify_marker(&record)?;
        sudo(
            "/usr/sbin/diskutil",
            &["unmount", record.volume_uuid.as_deref().unwrap()],
        )?;
    }
    let value = recorded_info(&record)?;
    ensure!(
        value["MountPoint"].as_str().is_none_or(str::is_empty),
        "volume remains mounted"
    );
    Ok(report(&record, &value))
}
pub fn status(state: &Path) -> Result<Value> {
    macos()?;
    let record = load(state)?;
    let value = recorded_info(&record)?;
    if value["MountPoint"].as_str().is_some_and(|s| !s.is_empty()) {
        verify_mount(&record, &value)?;
        verify_marker(&record)?;
    }
    Ok(report(&record, &value))
}
pub fn require_mount(root: &Path) -> Result<()> {
    macos()?;
    check_path(root)?;
    let state = root.parent().context("missing development state parent")?;
    let record = load(state)?;
    ensure!(
        record.phase == "ready" && record.mountpoint == root,
        "development volume is not ready"
    );
    verify_mount(&record, &recorded_info(&record)?)?;
    verify_marker(&record)
}

#[path = "volume_fstab.rs"]
mod fstab;
pub use fstab::edit_fstab;
use fstab::fstab_update;

#[cfg(test)]
#[path = "volume_tests.rs"]
mod tests;
