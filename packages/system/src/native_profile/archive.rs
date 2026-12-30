use super::{Artifact, Platform, architecture, paths};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
    process::{Command, Stdio},
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    artifact: Artifact,
    files: BTreeMap<String, String>,
}
#[cfg(test)]
thread_local! { static DECODES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) }; }
#[cfg(test)]
thread_local! { static VERIFIED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) }; }
/// The checksum of each package this thread compared since the last call, in order.
#[cfg(test)]
pub(crate) fn take_verified() -> Vec<String> {
    VERIFIED.with(std::cell::RefCell::take)
}
#[cfg(test)]
pub(super) fn reset_decodes() {
    DECODES.with(|value| value.set(0));
}
#[cfg(test)]
pub(super) fn decodes() -> u64 {
    DECODES.with(std::cell::Cell::get)
}
pub(super) fn digest(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0; 65536];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    Ok(format!("{:x}", digest.finalize()))
}
fn verify_archive(path: &Path, artifact: &Artifact) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file()
            && artifact.bytes <= Limits::DEFAULT.stream_bytes
            && metadata.len() == artifact.bytes
            && digest(path)? == artifact.sha256,
        "native archive length or SHA-256 differs"
    );
    Ok(())
}
fn binary(header: &[u8], expected: &Platform) -> Result<()> {
    ensure!(
        ![
            b"\xca\xfe\xba\xbe",
            b"\xca\xfe\xba\xbf",
            b"\xbe\xba\xfe\xca",
            b"\xbf\xba\xfe\xca"
        ]
        .iter()
        .any(|magic| header.starts_with(*magic)),
        "universal binaries require a qualified architecture-specific package"
    );
    let actual = if header.starts_with(b"\x7fELF") {
        ensure!(
            header.len() >= 20 && [1, 2].contains(&header[5]),
            "invalid native ELF header"
        );
        let bytes = [header[18], header[19]];
        let machine = if header[5] == 1 {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        };
        Some((
            "linux",
            match machine {
                62 => "x86_64",
                183 => "arm64",
                _ => "unsupported",
            },
        ))
    } else if header.starts_with(b"\xcf\xfa\xed\xfe") || header.starts_with(b"\xfe\xed\xfa\xcf") {
        ensure!(header.len() >= 8, "invalid native Mach-O header");
        let bytes = [header[4], header[5], header[6], header[7]];
        let machine = if header[0] == 0xcf {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        };
        Some((
            "darwin",
            match machine {
                0x01000007 => "x86_64",
                0x0100000c => "arm64",
                _ => "unsupported",
            },
        ))
    } else {
        None
    };
    if let Some((os, arch)) = actual {
        ensure!(
            os == expected.os && arch == architecture(&expected.architecture),
            "native archive binary does not match declared platform"
        );
    }
    Ok(())
}
fn files(root: &Path) -> Result<BTreeMap<String, String>> {
    fn walk(root: &Path, directory: &Path, output: &mut BTreeMap<String, String>) -> Result<()> {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path)?;
            ensure!(
                !metadata.file_type().is_symlink(),
                "native artifacts must not contain symlinks"
            );
            if metadata.is_dir() {
                walk(root, &path, output)?;
            } else {
                ensure!(
                    metadata.is_file(),
                    "native artifacts must contain only regular files"
                );
                let relative = path
                    .strip_prefix(root)?
                    .to_str()
                    .ok_or_else(|| anyhow::anyhow!("invalid native file name"))?;
                if !["receipt.json", ".source.tar.gz"].contains(&relative) {
                    output.insert(relative.to_owned(), digest(&path)?);
                }
            }
        }
        Ok(())
    }
    let mut output = BTreeMap::new();
    walk(root, root, &mut output)?;
    Ok(output)
}
const DISK_RESERVE: u64 = 512 * 1024 * 1024;
struct Bounded<R> {
    inner: R,
    remaining: u64,
}
impl<R: Read> Read for Bounded<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            let mut probe = [0];
            return match self.inner.read(&mut probe)? {
                0 => Ok(0),
                _ => Err(std::io::Error::other(
                    "native decompressed stream exceeds limit",
                )),
            };
        }
        let count = buffer
            .len()
            .min(usize::try_from(self.remaining).unwrap_or(usize::MAX));
        let n = self.inner.read(&mut buffer[..count])?;
        self.remaining -= n as u64;
        Ok(n)
    }
}
fn padding(reader: &mut impl Read, limit: u64) -> Result<()> {
    let mut remaining = limit;
    let mut buffer = [0u8; 65536];
    loop {
        let capacity = buffer
            .len()
            .min(usize::try_from(remaining.saturating_add(1)).unwrap_or(usize::MAX));
        let n = reader.read(&mut buffer[..capacity])?;
        if n == 0 {
            return Ok(());
        }
        ensure!(
            n as u64 <= remaining,
            "native trailing tar padding exceeds limit"
        );
        remaining -= n as u64;
        ensure!(
            buffer[..n].iter().all(|b| *b == 0),
            "native archive contains data after its tar end"
        );
    }
}
fn decode<T>(
    path: &Path,
    limits: Limits,
    consume: impl FnOnce(&mut Bounded<std::process::ChildStdout>) -> Result<T>,
) -> Result<T> {
    #[cfg(test)]
    DECODES.with(|value| value.set(value.get() + 1));
    let mut child = Command::new("gzip")
        .arg("-dc")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let Some(output) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        anyhow::bail!("native archive stream missing")
    };
    let mut output = Bounded {
        inner: output,
        remaining: limits.stream_bytes,
    };
    let result = consume(&mut output).and_then(|value| {
        padding(&mut output, limits.padding_bytes)?;
        Ok(value)
    });
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let result = result?;
    ensure!(status.success(), "native archive decompression failed");
    Ok(result)
}
fn reserve(root: &Path, bytes: u64, available: &dyn Fn(&Path) -> Result<u64>) -> Result<()> {
    ensure!(
        available(root)?
            >= bytes
                .checked_add(DISK_RESERVE)
                .context("native disk requirement overflow")?,
        "native extraction would exhaust its disk safety reserve"
    );
    Ok(())
}
fn metadata(entry: &mut tar::Entry<'_, impl Read>, limits: Limits) -> Result<Option<u64>> {
    let mut size = None;
    if let Some(extensions) = entry.pax_extensions()? {
        for extension in extensions {
            let extension = extension?;
            let key = extension.key()?;
            ensure!(
                !key.starts_with("GNU.sparse.") && key != "linkpath",
                "unsupported native sparse or link metadata"
            );
            if key == "size" {
                let value = extension.value()?.parse::<u64>()?;
                ensure!(
                    value <= limits.file_bytes && size.is_none(),
                    "invalid native PAX size"
                );
                size = Some(value);
            }
        }
    }
    Ok(size)
}
fn preflight(reader: &mut impl Read, limits: Limits) -> Result<u64> {
    let mut archive = tar::Archive::new(reader);
    let mut count = 0u64;
    let mut filesystem_entries = 0u64;
    let mut extension_entries = 0u64;
    let mut declared = 0u64;
    let mut metadata_bytes = 0u64;
    let mut pending_size = None;
    for entry in archive.entries()?.raw(true) {
        let mut entry = entry?;
        count = count
            .checked_add(1)
            .context("native entry count overflow")?;
        ensure!(
            count <= limits.raw_entries,
            "native archive has too many raw headers"
        );
        let kind = entry.header().entry_type();
        let size = entry.size();
        declared = declared
            .checked_add(size)
            .context("native declared archive size overflow")?;
        ensure!(
            declared <= limits.file_bytes,
            "native declared archive payload exceeds limit"
        );
        let extension = kind.is_gnu_longname()
            || kind.is_pax_local_extensions()
            || kind.is_pax_global_extensions();
        ensure!(
            kind.is_file() || kind.is_dir() || extension,
            "native archives permit only directories, regular files and bounded name metadata"
        );
        if extension {
            extension_entries = extension_entries
                .checked_add(1)
                .context("native metadata entry count overflow")?;
            ensure!(
                extension_entries <= limits.extension_entries,
                "native archive has too many metadata entries"
            );
            ensure!(
                size <= limits.entry_metadata_bytes,
                "native archive metadata entry exceeds limit"
            );
            metadata_bytes = metadata_bytes
                .checked_add(size)
                .context("native metadata size overflow")?;
            ensure!(
                metadata_bytes <= limits.metadata_bytes,
                "native archive metadata aggregate exceeds limit"
            );
            if !kind.is_gnu_longname() {
                let size = metadata(&mut entry, limits)?;
                ensure!(
                    !kind.is_pax_global_extensions() || size.is_none(),
                    "global native PAX size is unsupported"
                );
                if let Some(size) = size {
                    pending_size = Some(size);
                }
            }
        } else {
            filesystem_entries = filesystem_entries
                .checked_add(1)
                .context("native filesystem entry count overflow")?;
            ensure!(
                filesystem_entries <= limits.entries,
                "native archive has too many filesystem entries"
            );
            ensure!(
                pending_size.take().is_none_or(|pax| pax == size),
                "native PAX and tar file sizes disagree"
            );
            ensure!(
                !kind.is_dir() || size == 0,
                "native directory carries unexpected payload"
            );
        }
    }
    // Include one allocation block per entry for small files and directory metadata.
    declared
        .checked_add(
            count
                .checked_mul(4096)
                .context("native allocation estimate overflow")?,
        )
        .context("native extraction estimate overflow")
}
fn stream(
    path: &Path,
    expected: &Platform,
    extraction: Option<&Path>,
) -> Result<BTreeMap<String, String>> {
    bounded_stream(
        path,
        expected,
        extraction,
        Limits::for_platform(expected),
        &|path| Ok(fs2::available_space(path)?),
    )
}
fn entries(
    reader: impl Read,
    expected: &Platform,
    extraction: Option<&Path>,
    limits: Limits,
    available: &dyn Fn(&Path) -> Result<u64>,
) -> Result<BTreeMap<String, String>> {
    let mut archive = tar::Archive::new(reader);
    let mut names = BTreeSet::new();
    let mut files = BTreeMap::new();
    let mut total_names = 0usize;
    for entry in archive.entries()? {
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        if kind.is_pax_global_extensions() {
            continue;
        }
        ensure!(
            kind.is_file() || kind.is_dir(),
            "native archives permit only directories and regular files"
        );
        let entry_path = entry.path()?.into_owned();
        let name = entry_path
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("invalid native archive path"))?
            .trim_end_matches('/');
        paths::relative(name)?;
        total_names = total_names
            .checked_add(name.len())
            .context("native path accounting overflow")?;
        ensure!(
            name.len() <= limits.path_bytes
                && total_names <= limits.path_total_bytes
                && Path::new(name).components().count() <= 64,
            "native archive path budget exceeded"
        );
        ensure!(
            names.insert(name.to_owned())
                && !["receipt.json", ".source.tar.gz"]
                    .contains(&name.split('/').next().unwrap_or("")),
            "duplicate or reserved native archive path"
        );
        if kind.is_dir() {
            if let Some(root) = extraction {
                paths::private_directory(&paths::under(root, name)?)?;
            }
            continue;
        }
        ensure!(
            entry.size() <= limits.file_bytes,
            "native extracted entry exceeds limit"
        );
        if let Some(root) = extraction {
            reserve(root, entry.size().saturating_add(4096), available)?;
        }
        let mut header = Vec::new();
        (&mut entry).take(64).read_to_end(&mut header)?;
        binary(&header, expected)?;
        let mut writer = if let Some(root) = extraction {
            let path = paths::under(root, name)?;
            paths::private_directory(path.parent().unwrap())?;
            let file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(path)?;
            file.set_permissions(fs::Permissions::from_mode(
                if entry.header().mode()? & 0o111 != 0 {
                    0o700
                } else {
                    0o600
                },
            ))?;
            Some(file)
        } else {
            None
        };
        let mut hash = Sha256::new();
        hash.update(&header);
        if let Some(writer) = &mut writer {
            reserve(
                extraction.context("native extraction root missing")?,
                header.len() as u64,
                available,
            )?;
            writer.write_all(&header)?;
        }
        let mut buffer = [0; 65536];
        loop {
            let count = entry.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            hash.update(&buffer[..count]);
            if let Some(writer) = &mut writer {
                reserve(
                    extraction.context("native extraction root missing")?,
                    count as u64,
                    available,
                )?;
                writer.write_all(&buffer[..count])?;
            }
        }
        files.insert(name.to_owned(), format!("{:x}", hash.finalize()));
    }
    ensure!(!files.is_empty(), "native archive is empty");
    Ok(files)
}
pub(super) fn verify(root: &Path, artifact: &Artifact) -> Result<()> {
    #[cfg(test)]
    VERIFIED.with(|value| value.borrow_mut().push(artifact.sha256.clone()));
    ensure!(
        root.is_dir() && !fs::symlink_metadata(root)?.file_type().is_symlink(),
        "prepare this native archive first"
    );
    let source = paths::under(root, ".source.tar.gz")?;
    verify_archive(&source, artifact)?;
    let expected = stream(&source, &artifact.platform, None)?;
    let receipt_path = paths::under(root, "receipt.json")?;
    ensure!(
        fs::metadata(&receipt_path)?.len() <= 16 * 1024 * 1024,
        "native receipt exceeds size limit"
    );
    let receipt: Receipt = serde_json::from_slice(&fs::read(receipt_path)?)
        .map_err(|_| anyhow::anyhow!("invalid native preparation receipt"))?;
    let actual = files(root)?;
    ensure!(
        receipt.artifact.same_content(artifact) && receipt.files == expected && actual == expected,
        "prepared native archive identity or file contents changed: {}",
        drift(artifact, &receipt, &expected, &actual)
    );
    Ok(())
}
/// Name the artifact and the first files that differ, so a refused start says what changed.
fn drift(
    artifact: &Artifact,
    receipt: &Receipt,
    expected: &BTreeMap<String, String>,
    actual: &BTreeMap<String, String>,
) -> String {
    let mut found = Vec::new();
    if !receipt.artifact.same_content(artifact) {
        found.push("its receipt names another artifact".to_owned());
    }
    if receipt.files != *expected {
        found.push("its receipt lists other files than the archive".to_owned());
    }
    let paths = |kind: &str, names: Vec<&String>| {
        (!names.is_empty()).then(|| {
            let shown: Vec<_> = names.iter().take(3).map(|name| name.as_str()).collect();
            let more = names.len().saturating_sub(shown.len());
            let suffix = if more > 0 {
                format!(" and {more} more")
            } else {
                String::new()
            };
            format!("{kind} {}{suffix}", shown.join(", "))
        })
    };
    found.extend(paths(
        "added",
        actual
            .keys()
            .filter(|name| !expected.contains_key(*name))
            .collect(),
    ));
    found.extend(paths(
        "removed",
        expected
            .keys()
            .filter(|name| !actual.contains_key(*name))
            .collect(),
    ));
    found.extend(paths(
        "changed",
        expected
            .iter()
            .filter(|(name, digest)| actual.get(*name).is_some_and(|other| other != *digest))
            .map(|(name, _)| name)
            .collect(),
    ));
    format!("{} ({})", artifact.archive, found.join("; "))
}
/// Keeps the archive a prepared artifact is verified against. An archive already in the
/// installation's private state (the catalog keeps every download there) is hard-linked,
/// so the artifact does not hold a second full copy of its download; only its owner can
/// change it, and downloads replace catalog files by rename, never in place. Any other
/// input, or one on another filesystem, is copied as before.
fn keep_source(source: &Path, state: &Path, private: &Path) -> Result<()> {
    if source.canonicalize()?.starts_with(state.canonicalize()?)
        && fs::hard_link(source, private).is_ok()
    {
        return Ok(());
    }
    fs::copy(source, private)?;
    Ok(())
}
pub(super) fn prepare(
    source: &Path,
    artifact: &Artifact,
    state: &Path,
    destination: &Path,
) -> Result<()> {
    verify_archive(source, artifact)?;
    if destination.exists() {
        return verify(destination, artifact);
    }
    reserve(state, artifact.bytes, &|path| {
        Ok(fs2::available_space(path)?)
    })?;
    let staging = tempfile::tempdir_in(state)?;
    keep_source(source, state, &staging.path().join(".source.tar.gz"))?;
    fs::set_permissions(
        staging.path().join(".source.tar.gz"),
        fs::Permissions::from_mode(0o600),
    )?;
    verify_archive(&staging.path().join(".source.tar.gz"), artifact)?;
    // Extract only the private verified copy; the external input may change after hashing.
    let files = stream(
        &staging.path().join(".source.tar.gz"),
        &artifact.platform,
        Some(staging.path()),
    )?;
    let receipt = Receipt {
        artifact: artifact.clone(),
        files,
    };
    let receipt = serde_json::to_vec_pretty(&receipt)?;
    ensure!(
        receipt.len() <= 16 * 1024 * 1024,
        "native receipt exceeds size limit"
    );
    reserve(staging.path(), receipt.len() as u64, &|path| {
        Ok(fs2::available_space(path)?)
    })?;
    let mut writer = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(staging.path().join("receipt.json"))?;
    writer.write_all(&receipt)?;
    paths::private_directory(destination.parent().unwrap())?;
    ensure!(
        !destination.exists(),
        "native archive appeared during preparation; retry to verify it"
    );
    fs::rename(staging.path(), destination)?;
    Ok(())
}

#[derive(Clone, Copy)]
struct Limits {
    stream_bytes: u64,
    file_bytes: u64,
    entries: u64,
    raw_entries: u64,
    extension_entries: u64,
    metadata_bytes: u64,
    entry_metadata_bytes: u64,
    path_bytes: usize,
    path_total_bytes: usize,
    padding_bytes: u64,
}
impl Limits {
    const DEFAULT: Self = Self {
        stream_bytes: 4 * 1024 * 1024 * 1024,
        file_bytes: 4 * 1024 * 1024 * 1024,
        entries: 100_000,
        raw_entries: 100_000,
        extension_entries: 100_000,
        metadata_bytes: 16 * 1024 * 1024,
        entry_metadata_bytes: 64 * 1024,
        path_bytes: 4096,
        path_total_bytes: 16 * 1024 * 1024,
        // Retain legacy producer padding (including the existing 2 MiB case), with a hard ceiling.
        padding_bytes: 16 * 1024 * 1024,
    };
    fn for_platform(platform: &Platform) -> Self {
        if platform.os == "darwin" {
            // macOS archives legitimately carry one PAX metadata header per file or
            // directory. Keep the same filesystem and metadata budgets; permit
            // only the separately bounded header overhead. Linux stays unchanged.
            Self {
                raw_entries: 200_000,
                ..Self::DEFAULT
            }
        } else {
            Self::DEFAULT
        }
    }
}
fn bounded_stream(
    path: &Path,
    expected: &Platform,
    extraction: Option<&Path>,
    limits: Limits,
    available: &dyn Fn(&Path) -> Result<u64>,
) -> Result<BTreeMap<String, String>> {
    let required = decode(path, limits, |reader| preflight(reader, limits))?;
    if let Some(root) = extraction {
        reserve(root, required, available)?;
    }
    decode(path, limits, |reader| {
        entries(reader, expected, extraction, limits, available)
    })
}
mod trusted;
pub(super) use trusted::{
    executable as verify_host_executable, parent as verify_host_parent, verify as verify_host,
};
#[cfg(test)]
mod tests;
