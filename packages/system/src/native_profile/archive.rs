use super::{Artifact, Platform, architecture, paths};
use anyhow::{Result, ensure};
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
        metadata.is_file() && metadata.len() == artifact.bytes && digest(path)? == artifact.sha256,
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
fn stream(
    path: &Path,
    expected: &Platform,
    extraction: Option<&Path>,
) -> Result<BTreeMap<String, String>> {
    let mut child = Command::new("gzip")
        .arg("-dc")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut output = child
        .stdout
        .take()
        .ok_or_else(|| anyhow::anyhow!("native archive stream missing"))?;
    let result = entries(&mut output, expected, extraction).and_then(|files| {
        // tar stops at its logical end before producer block padding ends. Keep stdout
        // open until gzip finishes; dropping it early sends SIGPIPE on small pipes.
        let mut padding = [0u8; 65536];
        loop {
            let count = output.read(&mut padding)?;
            if count == 0 {
                break;
            }
            ensure!(
                padding[..count].iter().all(|byte| *byte == 0),
                "native archive contains data after its tar end"
            );
        }
        Ok(files)
    });
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let files = result?;
    ensure!(status.success(), "native archive decompression failed");
    Ok(files)
}
fn entries(
    reader: impl Read,
    expected: &Platform,
    extraction: Option<&Path>,
) -> Result<BTreeMap<String, String>> {
    let mut archive = tar::Archive::new(reader);
    let mut names = BTreeSet::new();
    let mut files = BTreeMap::new();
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
                writer.write_all(&buffer[..count])?;
            }
        }
        files.insert(name.to_owned(), format!("{:x}", hash.finalize()));
    }
    ensure!(!files.is_empty(), "native archive is empty");
    Ok(files)
}
pub(super) fn verify(root: &Path, artifact: &Artifact) -> Result<()> {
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
    ensure!(
        receipt.artifact == *artifact && receipt.files == expected && files(root)? == expected,
        "prepared native archive identity or file contents changed"
    );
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
    let staging = tempfile::tempdir_in(state)?;
    fs::copy(source, staging.path().join(".source.tar.gz"))?;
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
    let mut writer = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(staging.path().join("receipt.json"))?;
    writer.write_all(&serde_json::to_vec_pretty(&receipt)?)?;
    paths::private_directory(destination.parent().unwrap())?;
    ensure!(
        !destination.exists(),
        "native archive appeared during preparation; retry to verify it"
    );
    fs::rename(staging.path(), destination)?;
    Ok(())
}
