//! Publish native build outputs from the exact committed source into the installation's archive store.
use crate::build::source;
use anyhow::{Context, Result, ensure};
use fs2::FileExt;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::Read,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    schema_version: u32,
    artifact_protocol_version: u32,
    scope: String,
    project_id: String,
    project_slug: String,
    component: Option<String>,
    run_id: String,
    build_id: String,
    built_commit: String,
    tree_sha: String,
    native_recipe: Value,
    recipe_hash: String,
    registry_admission: Option<Value>,
    mode: String,
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 200
        && !matches!(value, "." | "..")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}
fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn digest(path: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    let mut file = File::open(path)?;
    let mut buffer = [0; 65536];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hash.finalize()))
}
fn regular(path: &Path) -> Result<u64> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file()
            && !metadata.file_type().is_symlink()
            && metadata.len() > 0
            && metadata.len() <= 256 * 1024 * 1024,
        "native artifact must be a bounded regular archive"
    );
    Ok(metadata.len())
}
fn validate(request: &Request) -> Result<()> {
    ensure!(
        request.schema_version == 2 && request.artifact_protocol_version == 1,
        "unsupported native publication protocol"
    );
    ensure!(
        identifier(&request.scope)
            && identifier(&request.project_slug)
            && identifier(&request.run_id)
            && identifier(&request.build_id)
            && request.component.as_deref().is_none_or(identifier)
            && uuid::Uuid::parse_str(&request.project_id).is_ok_and(|id| !id.is_nil())
            && matches!(request.mode.as_str(), "probe" | "automated"),
        "invalid native publication identity"
    );
    source::revision(&request.built_commit)?;
    source::revision(&request.tree_sha)?;
    ensure!(
        request.built_commit.len() == 40 && request.tree_sha.len() == 40,
        "native source identities must be full Git SHA-1 IDs"
    );
    ensure!(
        request.recipe_hash == sha256(&serde_json::to_vec(&request.native_recipe)?),
        "native recipe differs from its policy identity"
    );
    let recipe = request
        .native_recipe
        .as_object()
        .context("native recipe must be an object")?;
    ensure!(
        recipe.len() == 4
            && ["build", "archive", "platform", "entrypoint"]
                .iter()
                .all(|key| recipe.contains_key(*key)),
        "unsupported native recipe fields"
    );
    source::relative(
        request.native_recipe["archive"]
            .as_str()
            .context("native archive path missing")?,
    )?;
    let platform = &request.native_recipe["platform"];
    ensure!(
        platform.as_object().is_some_and(|object| object.len() == 2
            && object.contains_key("os")
            && object.contains_key("architecture")),
        "unsupported native platform fields"
    );
    let os = if cfg!(target_os = "macos") {
        "darwin"
    } else {
        std::env::consts::OS
    };
    let arch = if std::env::consts::ARCH == "aarch64" {
        "arm64"
    } else {
        std::env::consts::ARCH
    };
    ensure!(
        platform["os"] == os && platform["architecture"] == arch,
        "native recipe platform must match the build host"
    );
    let entrypoint = strings(&request.native_recipe["entrypoint"])?;
    source::relative(&entrypoint[0])?;
    ensure!(
        entrypoint.len() <= 32
            && entrypoint
                .iter()
                .all(|arg| arg.len() <= 4096 && !arg.chars().any(char::is_control)),
        "invalid native entrypoint"
    );
    strings(&request.native_recipe["build"])?;
    // Admission is reconciled by Horde before and after the publisher. Never inherit its token.
    if let Some(admission) = &request.registry_admission {
        ensure!(admission.is_object(), "invalid native admission receipt");
    }
    Ok(())
}
fn strings(value: &Value) -> Result<Vec<String>> {
    let values = value
        .as_array()
        .context("native command must be an argv array")?;
    ensure!(
        !values.is_empty() && values.len() <= 128,
        "native command is empty or too large"
    );
    values
        .iter()
        .map(|value| {
            let value = value
                .as_str()
                .context("native command arguments must be strings")?;
            ensure!(
                !value.contains('\0') && value.len() <= 65536,
                "invalid native command argument"
            );
            Ok(value.to_owned())
        })
        .collect()
}
fn native_binary(header: &[u8; 64], platform: &Value) -> Result<()> {
    let architecture = match platform["os"].as_str() {
        Some("linux")
            if header[..4] == [0x7f, b'E', b'L', b'F'] && header[4] == 2 && header[5] == 1 =>
        {
            match u16::from_le_bytes([header[18], header[19]]) {
                183 => "arm64",
                62 => "x86_64",
                _ => "unsupported",
            }
        }
        Some("darwin") if header[..4] == [0xcf, 0xfa, 0xed, 0xfe] => {
            match u32::from_le_bytes(header[4..8].try_into()?) {
                0x0100000c => "arm64",
                0x01000007 => "x86_64",
                _ => "unsupported",
            }
        }
        _ => anyhow::bail!(
            "native entrypoint must be an ELF or Mach-O binary for its declared platform"
        ),
    };
    ensure!(
        platform["architecture"] == architecture,
        "native binary architecture differs from recipe"
    );
    Ok(())
}

fn admission_key(key: &str, build_id: &str) -> bool {
    key == build_id
        || key
            .strip_prefix(&format!("{build_id}-reservation-"))
            .is_some_and(|ordinal| {
                ordinal
                    .parse::<i64>()
                    .is_ok_and(|value| value > 0 && value.to_string() == ordinal)
            })
}

fn live_admission(request: &Request) -> Result<()> {
    if std::env::var("SYSTEM_REGISTRY_ADMISSION_REQUIRED").as_deref() != Ok("1")
        && request.registry_admission.is_none()
    {
        return Ok(());
    }
    let decision = request
        .registry_admission
        .as_ref()
        .context("native publication requires fresh scoped admission")?;
    let endpoint = url::Url::parse(
        decision["endpoint"]
            .as_str()
            .context("native admission endpoint missing")?,
    )?;
    ensure!(
        endpoint.scheme() == "http"
            && matches!(
                endpoint.host_str(),
                Some("127.0.0.1" | "localhost" | "[::1]")
            )
            && endpoint.port().is_some()
            && endpoint.path() == "/"
            && endpoint.username().is_empty()
            && endpoint.password().is_none()
            && endpoint.query().is_none()
            && endpoint.fragment().is_none(),
        "native admission must use the installation's loopback service"
    );
    let id = decision["reservation_id"]
        .as_str()
        .context("native reservation ID missing")?;
    ensure!(
        id.len() == 64
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "invalid native reservation ID"
    );
    let token_file = Path::new(
        decision["token_file"]
            .as_str()
            .context("native admission token file missing")?,
    );
    let metadata = fs::symlink_metadata(token_file)?;
    ensure!(
        token_file.is_absolute()
            && metadata.is_file()
            && !metadata.file_type().is_symlink()
            && metadata.permissions().mode() & 0o077 == 0,
        "native admission token must be a private regular file"
    );
    let token = crate::registry_admission::read_token(token_file)?;
    let response = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(10))
        .build()?
        .get(endpoint.join(&format!("v1/reservations/{id}"))?)
        .bearer_auth(token)
        .send()?;
    ensure!(
        response.status().is_success(),
        "native admission reservation unavailable"
    );
    let mut bytes = Vec::new();
    response.take(16385).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 16384,
        "native admission response exceeds limit"
    );
    let receipt: Value = serde_json::from_slice(&bytes)?;
    let identity = &receipt["identity"];
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs_f64();
    ensure!(
        receipt["schema_version"] == 1
            && receipt["id"] == id
            && receipt["state"] == "admitted"
            && receipt["lease_expiry"]
                .as_f64()
                .is_some_and(|expiry| expiry > now && expiry <= now + 3601.0)
            && identity["schema_version"] == 1
            && identity["scope"] == request.scope
            && identity["project_id"] == request.project_id
            && identity["run_id"] == request.run_id
            && identity["built_commit"] == request.built_commit
            && identity["recipe_hash"] == request.recipe_hash
            && identity["idempotency_key"]
                .as_str()
                .is_some_and(|key| admission_key(key, &request.build_id)),
        "native admission is inactive or differs from publication identity"
    );
    Ok(())
}

fn check_archive(path: &Path, executable: &str, platform: &Value) -> Result<()> {
    let mut archive = tar::Archive::new(File::open(path)?);
    let mut names = std::collections::HashSet::new();
    let mut found = false;
    let mut bytes = 0u64;
    for entry in archive.entries()? {
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        ensure!(
            kind.is_file() || kind.is_dir(),
            "native archive contains links or special files"
        );
        let name = entry.path()?.into_owned();
        let name = name.to_str().context("native archive path is not UTF-8")?;
        source::relative(name.trim_end_matches('/'))?;
        ensure!(
            names.insert(name.to_owned()) && names.len() <= 10000,
            "native archive contains duplicate paths"
        );
        bytes = bytes
            .checked_add(entry.size())
            .filter(|bytes| *bytes <= 256 * 1024 * 1024)
            .context("native archive expands beyond limit")?;
        if name == executable {
            ensure!(
                kind.is_file() && entry.header().mode()? & 0o111 != 0,
                "native entrypoint is not an executable regular file"
            );
            let mut header = [0u8; 64];
            entry
                .read_exact(&mut header)
                .context("native executable header unavailable")?;
            native_binary(&header, platform)?;
            found = true;
        }
    }
    ensure!(
        found,
        "native archive does not contain the declared entrypoint"
    );
    Ok(())
}
fn receipt(request: &Request, hash: &str, bytes: u64) -> Value {
    let artifact = json!({"kind":"native-archive","digest":format!("sha256:{hash}"),"bytes":bytes,
        "platform":request.native_recipe["platform"],"entrypoint":request.native_recipe["entrypoint"],
        "build_id":request.build_id,"source":{"commit":request.built_commit,"tree":request.tree_sha,"recipe_digest":request.recipe_hash}});
    json!({"schema_version":2,"artifact_protocol_version":1,"scope":request.scope,
        "project_id":request.project_id,"project_slug":request.project_slug,"component":request.component,
        "run_id":request.run_id,"build_id":request.build_id,"built_commit":request.built_commit,
        "tree_sha":request.tree_sha,"recipe_hash":request.recipe_hash,"artifact_digest":artifact["digest"],
        "artifact":artifact,"reused":false})
}

pub fn run(value: Value) -> Result<Value> {
    let request: Request = serde_json::from_value(value)?;
    validate(&request)?;
    let store = PathBuf::from(
        std::env::var_os("SYSTEM_NATIVE_ARTIFACT_STORE")
            .context("native publication requires the installation-owned archive store")?,
    );
    publish(&request, &std::env::current_dir()?, &store)
}
// Keep the publication lease in one owned guard for every return path.
struct PublicationLock(File);

impl Drop for PublicationLock {
    fn drop(&mut self) {
        // A parallel fork can inherit this open-file description until exec.
        // Closing our descriptor alone may therefore leave a completed lease held.
        let _ = FileExt::unlock(&self.0);
    }
}

fn publication_lock(path: &Path) -> Result<PublicationLock> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    file.try_lock_exclusive()
        .context("native publication already in progress")?;
    Ok(PublicationLock(file))
}

fn publish(request: &Request, workspace: &Path, store: &Path) -> Result<Value> {
    ensure!(
        store.is_absolute(),
        "native artifact store must be absolute"
    );
    for ancestor in store.ancestors() {
        if let Ok(metadata) = fs::symlink_metadata(ancestor) {
            ensure!(
                !metadata.file_type().is_symlink(),
                "native artifact store must not traverse symlinks"
            );
        }
    }
    fs::create_dir_all(store)?;
    fs::set_permissions(store, fs::Permissions::from_mode(0o700))?;
    let store = store.canonicalize()?;
    ensure!(
        !store.starts_with(workspace.canonicalize()?),
        "native artifact store must be outside the worktree"
    );
    let receipts = store.join("receipts");
    fs::create_dir_all(&receipts)?;
    ensure!(
        !fs::symlink_metadata(&receipts)?.file_type().is_symlink(),
        "native receipts must not traverse symlinks"
    );
    fs::set_permissions(&receipts, fs::Permissions::from_mode(0o700))?;
    let identity = sha256(&serde_json::to_vec(&json!([
        request.scope,
        request.project_id,
        request.run_id,
        request.build_id,
        request.built_commit,
        request.tree_sha,
        request.recipe_hash
    ]))?);
    let _lock = publication_lock(&receipts.join(format!("{identity}.lock")))?;
    let receipt_path = receipts.join(format!("{identity}.json"));
    if receipt_path.exists() {
        ensure!(
            !fs::symlink_metadata(&receipt_path)?
                .file_type()
                .is_symlink(),
            "native receipt must be a regular file"
        );
        let mut cached: Value = serde_json::from_slice(&fs::read(&receipt_path)?)?;
        let hash = cached["artifact"]["digest"]
            .as_str()
            .and_then(|value| value.strip_prefix("sha256:"))
            .context("invalid cached native artifact digest")?;
        ensure!(
            hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "invalid cached native digest"
        );
        let path = store.join(format!("{hash}.tar"));
        let bytes = regular(&path)?;
        ensure!(
            digest(&path)? == hash && cached == receipt(request, hash, bytes),
            "cached native publication identity or content changed"
        );
        cached["reused"] = json!(true);
        return Ok(cached);
    }
    if request.mode == "probe" {
        return Ok(json!({"reused":false}));
    }
    live_admission(request)?;
    let build = tempfile::tempdir()?;
    let (tree, _) = source::archive_sanitized(workspace, &request.built_commit, build.path())?;
    ensure!(
        tree == request.tree_sha,
        "native publication source tree differs"
    );
    let command = strings(&request.native_recipe["build"])?
        .into_iter()
        .map(|argument| {
            argument
                .replace("{commit}", &request.built_commit)
                .replace("{tree}", &request.tree_sha)
        })
        .collect::<Vec<_>>();
    source::command_sanitized(&command[0], &command[1..], Some(build.path()), true)?;
    let archive = build.path().join(
        request.native_recipe["archive"]
            .as_str()
            .expect("validated archive"),
    );
    ensure!(
        archive
            .canonicalize()?
            .starts_with(build.path().canonicalize()?),
        "native output escapes the build tree"
    );
    let bytes = regular(&archive)?;
    check_archive(
        &archive,
        request.native_recipe["entrypoint"][0]
            .as_str()
            .expect("validated entrypoint"),
        &request.native_recipe["platform"],
    )?;
    live_admission(request)?;
    let hash = digest(&archive)?;
    let destination = store.join(format!("{hash}.tar"));
    if destination.exists() {
        ensure!(
            regular(&destination)? == bytes && digest(&destination)? == hash,
            "native artifact store content differs from its address"
        );
    } else {
        let mut staging = tempfile::NamedTempFile::new_in(&store)?;
        std::io::copy(&mut File::open(&archive)?, staging.as_file_mut())?;
        staging
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
        ensure!(
            digest(staging.path())? == hash,
            "native artifact changed while copying"
        );
        staging.persist_noclobber(&destination)?;
    }
    let result = receipt(request, &hash, bytes);
    let mut staging = tempfile::NamedTempFile::new_in(&receipts)?;
    use std::io::Write;
    staging.write_all(&serde_json::to_vec(&result)?)?;
    staging
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    staging.persist_noclobber(receipt_path)?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn completed_publication_releases_lock_with_an_inherited_file_description() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("publication.lock");
        let owner = publication_lock(&path).unwrap();
        // dup and fork retain the same open-file description. A parallel process
        // spawn may keep this alive until exec closes its CLOEXEC descriptors.
        let inherited = owner.0.try_clone().unwrap();
        assert!(
            publication_lock(&path).is_err(),
            "live publishers must remain exclusive"
        );
        drop(owner);
        let next = publication_lock(&path).expect(
            "a completed publisher must release its lease before inherited descriptors close",
        );
        drop(inherited);
        assert!(
            publication_lock(&path).is_err(),
            "closing the old description must not unlock the next owner"
        );
        drop(next);
        assert!(publication_lock(&path).is_ok());
    }

    #[test]
    fn admission_reservations_bind_exact_build_and_canonical_retry_ordinal() {
        for key in [
            "job-1",
            "job-1-reservation-1",
            "job-1-reservation-2",
            "job-1-reservation-9223372036854775807",
        ] {
            assert!(admission_key(key, "job-1"), "{key}");
        }
        for key in [
            "other-reservation-1",
            "job-10-reservation-1",
            "job-1-reservation-0",
            "job-1-reservation-01",
            "job-1-reservation-+1",
            "job-1-reservation--1",
            "job-1-reservation-1-extra",
            "job-1-reservation-9223372036854775808",
            "job-1-reservation-",
        ] {
            assert!(!admission_key(key, "job-1"), "{key}");
        }
    }

    #[test]
    fn committed_native_publication_reuses_verified_bytes_and_rejects_changed_content() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let repo = root.join("project");
        let store = root.join("artifacts");
        fs::create_dir_all(repo.join("bin")).unwrap();
        fs::write(
            repo.join("main.rs"),
            "fn main() { println!(\"native\"); }\n",
        )
        .unwrap();
        fs::write(
            repo.join("build.sh"),
            "set -eu\nmkdir -p bin\nrustc main.rs -o bin/application\ntar -cf application.tar bin/application\n",
        )
        .unwrap();
        let git = |args: &[&str]| {
            source::command_sanitized(
                "git",
                &args.iter().map(|value| (*value).into()).collect::<Vec<_>>(),
                Some(&repo),
                false,
            )
            .unwrap()
        };
        git(&["init", "-q"]);
        git(&["add", "."]);
        git(&[
            "-c",
            "user.name=Native fixture",
            "-c",
            "user.email=native@example.invalid",
            "commit",
            "-qm",
            "native app",
        ]);
        let commit = git(&["rev-parse", "HEAD"]);
        let tree = git(&["rev-parse", "HEAD^{tree}"]);
        let os = if cfg!(target_os = "macos") {
            "darwin"
        } else {
            std::env::consts::OS
        };
        let arch = if std::env::consts::ARCH == "aarch64" {
            "arm64"
        } else {
            std::env::consts::ARCH
        };
        let recipe = json!({"build":["sh","build.sh"],
            "archive":"application.tar","platform":{"os":os,"architecture":arch},"entrypoint":["bin/application"]});
        let mut request = Request {
            schema_version: 2,
            artifact_protocol_version: 1,
            scope: "local".into(),
            project_id: uuid::Uuid::new_v4().to_string(),
            project_slug: "native-application".into(),
            component: None,
            run_id: "run-1".into(),
            build_id: "build-1".into(),
            built_commit: commit,
            tree_sha: tree,
            recipe_hash: sha256(&serde_json::to_vec(&recipe).unwrap()),
            native_recipe: recipe,
            registry_admission: None,
            mode: "automated".into(),
        };
        validate(&request).unwrap();
        request.mode = "probe".into();
        assert_eq!(
            publish(&request, &repo, &store).unwrap(),
            json!({"reused":false})
        );
        assert!(!store.join("receipts").read_dir().unwrap().any(|entry| {
            entry
                .unwrap()
                .path()
                .extension()
                .is_some_and(|extension| extension == "json")
        }));
        request.mode = "automated".into();
        let first = publish(&request, &repo, &store).unwrap();
        assert_eq!(first["artifact"]["kind"], "native-archive");
        assert_eq!(first["artifact"]["source"]["commit"], request.built_commit);
        assert!(!first["reused"].as_bool().unwrap());
        fs::write(repo.join("main.rs"), "uncommitted change").unwrap();
        let second = publish(&request, &repo, &store).unwrap();
        assert!(second["reused"].as_bool().unwrap());
        assert_eq!(first["artifact"], second["artifact"]);
        let hash = first["artifact"]["digest"]
            .as_str()
            .unwrap()
            .strip_prefix("sha256:")
            .unwrap();
        fs::write(store.join(format!("{hash}.tar")), "corrupt").unwrap();
        assert!(publish(&request, &repo, &store).is_err());
    }
}
