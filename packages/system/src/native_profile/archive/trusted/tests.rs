use super::*;
use std::{
    cell::Cell,
    io::{Cursor, Write},
    os::unix::fs::symlink,
    process::Stdio,
};

struct Fixture {
    temporary: tempfile::TempDir,
    root: PathBuf,
    artifact: Artifact,
    policy: Policy,
}
impl Fixture {
    fn new() -> Result<Self> {
        let temporary = tempfile::tempdir()?;
        let parent = temporary.path().canonicalize()?;
        let source = parent.join("a.tar.gz");
        let mut tar = tar::Builder::new(Vec::new());
        let body = b"#!/bin/sh\nexit 0\n";
        let mut header = tar::Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        tar.append_data(&mut header, "bin/service", &body[..])?;
        let mut child = Command::new("gzip")
            .arg("-c")
            .stdin(Stdio::piped())
            .stdout(File::create(&source)?)
            .spawn()?;
        child
            .stdin
            .take()
            .context("test gzip input missing")?
            .write_all(&tar.into_inner()?)?;
        ensure!(child.wait()?.success(), "test gzip failed");
        let artifact = Artifact {
            archive: "a.tar.gz".into(),
            sha256: digest(&source)?,
            bytes: fs::metadata(&source)?.len(),
            platform: Platform {
                os: crate::native_profile::host_os().into(),
                architecture: std::env::consts::ARCH.into(),
            },
            source_commit: "a".repeat(40),
        };
        let root = parent.join(&artifact.sha256);
        prepare(&source, &artifact, &parent, &root)?;
        let policy = Policy {
            owner: unsafe { libc::geteuid() },
            boundary: parent,
        };
        Ok(Self {
            temporary,
            root,
            artifact,
            policy,
        })
    }
    fn verify(&self) -> Result<()> {
        verify_with(&self.root, &self.artifact, &self.policy)
    }
}
#[test]
fn legacy_root_receipt_reuse_never_decompresses_or_rehashes_payload() -> Result<()> {
    let fixture = Fixture::new()?;
    reset_decodes();
    fixture.verify()?;
    assert_eq!(decodes(), 0);
    // Root can already replace the launcher and trust key; fast reuse does not
    // pretend to detect an administrator replacing protected bytes in place.
    fs::write(fixture.root.join("bin/service"), b"#!/bin/sh\nexit 1\n")?;
    fixture.verify()?;
    assert!(super::super::verify(&fixture.root, &fixture.artifact).is_err());
    Ok(())
}
#[test]
fn writable_ancestor_receipt_source_directory_or_file_is_never_trusted() -> Result<()> {
    for target in ["", "receipt.json", ".source.tar.gz", "bin", "bin/service"] {
        let fixture = Fixture::new()?;
        let path = fixture.root.join(target);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o777))?;
        assert!(
            fixture.verify().is_err(),
            "writable {target} must fail closed"
        );
        assert_eq!(fs::metadata(path)?.permissions().mode() & 0o777, 0o777);
    }
    let fixture = Fixture::new()?;
    let wrong = Policy {
        owner: fixture.policy.owner.wrapping_add(1),
        boundary: fixture.policy.boundary.clone(),
    };
    assert!(verify_with(&fixture.root, &fixture.artifact, &wrong).is_err());
    Ok(())
}
#[test]
fn malformed_receipt_platform_digest_source_length_and_inventory_are_held() -> Result<()> {
    for mutation in [
        "receipt",
        "digest",
        "platform",
        "source",
        "extra",
        "missing",
        "path",
        "hash",
        "oversize",
        "privileged",
    ] {
        let fixture = Fixture::new()?;
        match mutation {
            "receipt" => fs::write(fixture.root.join("receipt.json"), b"{")?,
            "digest" => {
                // The same bytes rebuilt from a later commit keep their protected preparation.
                let mut artifact = fixture.artifact.clone();
                artifact.source_commit = "b".repeat(40);
                verify_with(&fixture.root, &artifact, &fixture.policy)?;
                let path = fixture.root.join("receipt.json");
                let mut receipt: Receipt = serde_json::from_slice(&fs::read(&path)?)?;
                receipt.artifact.sha256 = "c".repeat(64);
                fs::write(path, serde_json::to_vec(&receipt)?)?;
            }
            "platform" => {
                let mut artifact = fixture.artifact.clone();
                artifact.platform.os = "wrong".into();
                assert!(verify_with(&fixture.root, &artifact, &fixture.policy).is_err());
                continue;
            }
            "source" => fs::write(fixture.root.join(".source.tar.gz"), b"short")?,
            "extra" => fs::write(fixture.root.join("extra"), b"unmeasured")?,
            "missing" => fs::remove_file(fixture.root.join("bin/service"))?,
            "path" | "hash" => {
                let path = fixture.root.join("receipt.json");
                let mut receipt: Receipt = serde_json::from_slice(&fs::read(&path)?)?;
                receipt.files = BTreeMap::from([(
                    if mutation == "path" {
                        "../escape"
                    } else {
                        "bin/service"
                    }
                    .into(),
                    if mutation == "hash" {
                        "invalid".into()
                    } else {
                        "a".repeat(64)
                    },
                )]);
                fs::write(path, serde_json::to_vec(&receipt)?)?;
            }
            "oversize" => {
                File::create(fixture.root.join("receipt.json"))?.set_len(16 * 1024 * 1024 + 1)?
            }
            "privileged" => fs::set_permissions(
                fixture.root.join("bin/service"),
                fs::Permissions::from_mode(0o4755),
            )?,
            _ => unreachable!(),
        }
        assert!(fixture.verify().is_err(), "{mutation} must fail closed");
    }
    let fixture = Fixture::new()?;
    let renamed = fixture
        .temporary
        .path()
        .canonicalize()?
        .join("wrong-digest");
    fs::rename(&fixture.root, &renamed)?;
    assert!(verify_with(&renamed, &fixture.artifact, &fixture.policy).is_err());
    Ok(())
}
#[test]
fn symlinks_and_special_files_cannot_enter_the_root_trust_boundary() -> Result<()> {
    for target in ["receipt.json", ".source.tar.gz", "bin/service"] {
        let fixture = Fixture::new()?;
        fs::remove_file(fixture.root.join(target))?;
        symlink("/etc/passwd", fixture.root.join(target))?;
        assert!(fixture.verify().is_err());
    }
    let fixture = Fixture::new()?;
    let path = std::ffi::CString::new(fixture.root.join("fifo").to_str().unwrap())?;
    // SAFETY: the owned CString is NUL-terminated and lives through this call.
    ensure!(
        unsafe { libc::mkfifo(path.as_ptr(), 0o600) } == 0,
        "test FIFO creation failed"
    );
    assert!(fixture.verify().is_err());
    Ok(())
}

struct CountedRead<'a> {
    source: Cursor<&'a [u8]>,
    calls: &'a Cell<usize>,
    bytes: &'a Cell<usize>,
}
impl Read for CountedRead<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.calls.set(self.calls.get() + 1);
        let read = self.source.read(buffer)?;
        self.bytes.set(self.bytes.get() + read);
        Ok(read)
    }
}

#[test]
fn large_protected_receipt_amortizes_underlying_reads() -> Result<()> {
    let fixture = Fixture::new()?;
    let receipt = Receipt {
        artifact: fixture.artifact,
        files: (0..50_000)
            .map(|index| {
                (
                    format!("app/node_modules/package-{index:05}/index.js"),
                    "a".repeat(64),
                )
            })
            .collect(),
    };
    let encoded = serde_json::to_vec_pretty(&receipt)?;
    assert!(encoded.len() > 4 * 1024 * 1024);
    let calls = Cell::new(0);
    let bytes = Cell::new(0);
    let decoded = decode_receipt(CountedRead {
        source: Cursor::new(&encoded),
        calls: &calls,
        bytes: &bytes,
    })?;
    assert_eq!(decoded.artifact, receipt.artifact);
    assert_eq!(decoded.files, receipt.files);
    assert_eq!(bytes.get(), encoded.len());
    assert!(
        calls.get() <= encoded.len().div_ceil(8192) + 1,
        "large receipt used {} reads for {} bytes",
        calls.get(),
        encoded.len()
    );
    Ok(())
}

#[test]
fn buffered_receipt_keeps_the_reader_ceiling_and_parse_rejections() {
    let input = vec![b' '; 16 * 1024 * 1024 + 8192];
    let calls = Cell::new(0);
    let bytes = Cell::new(0);
    assert!(
        decode_receipt(CountedRead {
            source: Cursor::new(&input),
            calls: &calls,
            bytes: &bytes,
        })
        .is_err()
    );
    assert_eq!(bytes.get(), 16 * 1024 * 1024 + 1);
    for malformed in [b"{".as_slice(), b"{} trailing", b"not json"] {
        assert!(decode_receipt(malformed).is_err());
    }
}
