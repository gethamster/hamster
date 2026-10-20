use super::*;

fn decode_field(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut result = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\'
            && index + 3 < bytes.len()
            && bytes[index + 1..index + 4]
                .iter()
                .all(|b| (b'0'..=b'7').contains(b))
        {
            let code = u16::from(bytes[index + 1] - b'0') * 64
                + u16::from(bytes[index + 2] - b'0') * 8
                + u16::from(bytes[index + 3] - b'0');
            if let Ok(byte) = u8::try_from(code) {
                result.push(byte);
            } else {
                result.extend_from_slice(&bytes[index..index + 4]);
            }
            index += 4;
        } else {
            result.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&result).into_owned()
}
fn path_key(value: &str) -> String {
    let decoded = decode_field(value).to_lowercase();
    let mut parts = Vec::new();
    for part in decoded.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    format!("/{}", parts.join("/"))
}
pub(super) fn fstab_update(existing: &str, record: &Record, dev: &str) -> Result<String> {
    validate_record(record)?;
    ensure!(device(dev, true), "invalid fstab device");
    let id = record
        .volume_uuid
        .as_deref()
        .context("missing fstab UUID")?;
    let entry = format!(
        "UUID={id} {} apfs rw,nobrowse,owners 0 0",
        text(&record.mountpoint)
    );
    let mut found = false;
    for line in existing
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
    {
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.is_empty() {
            continue;
        }
        ensure!(
            fields.len() >= 2,
            "malformed fstab entry; inspect with sudo vifs"
        );
        let spec = decode_field(fields[0]);
        if spec.eq_ignore_ascii_case(&format!("UUID={id}"))
            || spec.eq_ignore_ascii_case(&format!("LABEL={}", record.label))
            || spec == dev
            || spec == format!("/dev/{dev}")
            || path_key(fields[1]) == path_key(text(&record.mountpoint))
        {
            ensure!(
                !found && line == entry,
                "conflicting fstab mapping; inspect with sudo vifs"
            );
            found = true;
        }
    }
    if found {
        Ok(existing.into())
    } else {
        Ok(format!(
            "{existing}{}{entry}\n",
            if existing.is_empty() || existing.ends_with('\n') {
                ""
            } else {
                "\n"
            }
        ))
    }
}
/// Internal editor invoked by vifs while it holds the system fstab lock.
pub fn edit_fstab(path: &Path) -> Result<()> {
    ensure!(
        unsafe { libc::getuid() } == 0,
        "fstab editor requires vifs under sudo"
    );
    ensure!(
        path == Path::new("/etc/fstab") || path == Path::new("/private/etc/fstab"),
        "fstab editor received an unexpected file"
    );
    let record: Record = serde_json::from_str(&std::env::var("SYSTEM_DEV_VOLUME_RECORD")?)?;
    let dev = std::env::var("SYSTEM_DEV_VOLUME_DEVICE")?;
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    ensure!(file.metadata()?.is_file(), "fstab must be a regular file");
    let mut existing = String::new();
    file.read_to_string(&mut existing)?;
    let updated = fstab_update(&existing, &record, &dev)?;
    if updated != existing {
        let backup = format!("/etc/fstab.system-dev-backup.{}", Uuid::new_v4());
        let mut saved = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(backup)?;
        saved.write_all(existing.as_bytes())?;
        saved.sync_all()?;
        // Keep the inode locked by vifs and append only after validation and backup.
        file.write_all(&updated.as_bytes()[existing.len()..])?;
        file.sync_all()?;
    }
    Ok(())
}
