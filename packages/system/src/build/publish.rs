use super::{Request, registry, source};
use anyhow::{Result, anyhow, ensure};
use fs2::FileExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::Instant,
};

const COMPONENTS: &[&str] = &[
    "discover",
    "discover-runs",
    "deliver",
    "deliver-bridge",
    "release",
    "signals",
    "walgit",
];
pub(super) fn recipe_identity(request: &Request) -> Result<String> {
    if let Some(component) = &request.component {
        ensure!(
            COMPONENTS.contains(&component.as_str()),
            "component is not allowlisted"
        );
    }
    let mut payload = json!({"recipe":request.dockerfile,"target":request.target,"build_args":request.build_args,"platform":"linux/arm64"});
    if let Some(component) = &request.component {
        payload["component"] = json!(component);
    }
    // Preserve the existing canonical JSON hash, including its ASCII escaping.
    let encoded = serde_json::to_string(&payload)?;
    let mut canonical = String::new();
    for character in encoded.chars() {
        if character.is_ascii() {
            canonical.push(character);
        } else {
            for unit in character.encode_utf16(&mut [0; 2]) {
                canonical.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    Ok(format!("{:x}", Sha256::digest(canonical.as_bytes())))
}
pub(super) fn verify(request: &Request, image: &Value, tree: &str, recipe: &str) -> Result<()> {
    let labels = image
        .pointer("/Config/Labels")
        .filter(|v| v.is_object() && !v.as_object().unwrap().is_empty())
        .or_else(|| image.pointer("/config/Labels"));
    let labels = labels.ok_or_else(|| anyhow!("artifact has no provenance labels"))?;
    ensure!(
        image
            .get("Architecture")
            .or_else(|| image.get("architecture"))
            == Some(&json!("arm64"))
            && image.get("Os").or_else(|| image.get("os")) == Some(&json!("linux"))
            && labels["org.opencontainers.image.revision"] == request.revision
            && labels["sh.horde.tree"] == tree
            && labels["sh.horde.recipe"] == recipe,
        "artifact source, tree, recipe, or platform mismatch"
    );
    if let Some(component) = &request.component {
        ensure!(
            labels["sh.horde.component"] == *component,
            "artifact component mismatch"
        );
    }
    Ok(())
}
pub(super) fn validate(request: &Request) -> Result<()> {
    registry::scope(&request.registry)?;
    registry::name(&request.name)?;
    source::relative(&request.dockerfile)?;
    source::revision(&request.revision)?;
    recipe_identity(request)?;
    ensure!(
        request.min_free_gib >= 4 && request.min_free_gib.checked_mul(1 << 30).is_some(),
        "minimum free space must be at least 4 GiB and bounded"
    );
    if let Some(target) = &request.target {
        ensure!(
            !target.is_empty()
                && target
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c)),
            "invalid build target"
        );
    }
    for (key, value) in &request.build_args {
        ensure!(
            key.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
                && key
                    .bytes()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
                && key != "SOURCE_DATE_EPOCH"
                && !value.contains('\0'),
            "invalid build argument"
        );
    }
    ensure!(
        !request.receipt.exists(),
        "receipt already exists; inspect it instead of overwriting"
    );
    Ok(())
}
pub(super) fn build_command(
    request: &Request,
    tag: &str,
    tree: &str,
    epoch: u64,
) -> Result<Vec<String>> {
    let mut args = vec![
        "buildx".into(),
        "build".into(),
        "--platform".into(),
        "linux/arm64".into(),
        "--load".into(),
        "--progress".into(),
        "plain".into(),
        "--file".into(),
        request.dockerfile.clone(),
        "--tag".into(),
        tag.into(),
        "--label".into(),
        format!("org.opencontainers.image.revision={}", request.revision),
        "--label".into(),
        format!("sh.horde.tree={tree}"),
        "--label".into(),
        format!("sh.horde.recipe={}", recipe_identity(request)?),
        "--build-arg".into(),
        format!("SOURCE_DATE_EPOCH={epoch}"),
    ];
    if let Some(component) = &request.component {
        args.extend(["--label".into(), format!("sh.horde.component={component}")]);
    }
    if let Some(target) = &request.target {
        args.extend(["--target".into(), target.clone()]);
    }
    for (key, value) in &request.build_args {
        args.extend(["--build-arg".into(), format!("{key}={value}")]);
    }
    args.push(".".into());
    Ok(args)
}
pub(super) trait Backend {
    fn inspect(&self, request: &Request, tag: &str) -> Result<Option<(Value, String)>>;
    fn admit(&self, scope: &str, state: &Path) -> Result<()>;
    fn available(&self, path: &Path) -> Result<u64>;
    fn docker(&self, args: &[String], cwd: Option<&Path>) -> Result<()>;
}
struct Local<'a> {
    receipt: &'a Path,
}
impl Backend for Local<'_> {
    fn inspect(&self, r: &Request, tag: &str) -> Result<Option<(Value, String)>> {
        registry::inspect(&r.registry, &r.name, tag)
    }
    fn admit(&self, scope: &str, state: &Path) -> Result<()> {
        ensure!(
            crate::promotion::artifact_admission(scope, state)?["admitted"] == true,
            "scoped registry publication paused at artifact admission threshold"
        );
        Ok(())
    }
    fn available(&self, path: &Path) -> Result<u64> {
        Ok(fs2::available_space(path)?)
    }
    fn docker(&self, args: &[String], cwd: Option<&Path>) -> Result<()> {
        super::logs::run(
            "docker",
            args,
            cwd,
            self.receipt,
            std::time::Duration::from_secs(3600),
            args.first().is_some_and(|s| s == "push"),
        )
    }
}
pub fn publish(request: &Request) -> Result<Value> {
    publish_with(
        request,
        &Local {
            receipt: &request.receipt,
        },
    )
}
pub(super) fn publish_with(request: &Request, backend: &impl Backend) -> Result<Value> {
    validate(request)?;
    let scope = registry::scope(&request.registry)?;
    let credentials = super::read_json(&request.state_dir.join("credentials.json"))?;
    ensure!(
        credentials["scope"] == scope,
        "state directory belongs to another scope"
    );
    let lease = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(request.state_dir.join(".native-build.lock"))
        .map_err(|_| anyhow!("cannot open native build lease"))?;
    lease
        .try_lock_exclusive()
        .map_err(|_| anyhow!("another native build holds this installation lease"))?;
    let started = Instant::now();
    let tmp = tempfile::tempdir()?;
    let (tree, epoch) = source::archive(&request.repo, &request.revision, tmp.path())?;
    ensure!(
        tmp.path().join(&request.dockerfile).is_file(),
        "recipe is not present at the source checkpoint"
    );
    let recipe = recipe_identity(request)?;
    let tag = format!("git-{}-{}", request.revision, &recipe[..16]);
    let reference = format!("{}/{}:{tag}", request.registry, request.name);
    let existing = backend.inspect(request, &tag)?;
    let reused = existing.is_some();
    let (image, digest) = if let Some(image) = existing {
        image
    } else {
        ensure!(
            backend.available(tmp.path())? >= request.min_free_gib * (1 << 30),
            "disk pressure: build admission paused"
        );
        backend.admit(scope, &request.state_dir)?;
        backend.docker(
            &build_command(request, &reference, &tree, epoch)?,
            Some(tmp.path()),
        )?;
        // Recheck admission immediately before publication; never prune to make room.
        backend.admit(scope, &request.state_dir)?;
        backend.docker(&["push".into(), reference], None)?;
        backend.inspect(request, &tag)?.ok_or_else(|| {
            anyhow!("publication did not produce an artifact; reconcile before retrying")
        })?
    };
    ensure!(
        registry::digest(&digest),
        "registry returned invalid artifact digest"
    );
    verify(request, &image, &tree, &recipe)?;
    let mut receipt = json!({"schema_version":1,"built_commit":request.revision,"tree_sha":tree,"image":format!("{}/{}@{digest}",request.registry,request.name),"artifact_digest":digest,"platform":"linux/arm64","recipe_hash":recipe,"reused":reused,"wall_seconds":started.elapsed().as_secs_f64()});
    if let Some(component) = &request.component {
        receipt["component"] = json!(component);
    }
    save(&request.receipt, &receipt)?;
    Ok(receipt)
}
fn save(path: &Path, value: &Value) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|_| anyhow!("cannot create receipt directory"))?;
    }
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|_| anyhow!("cannot create receipt; existing files are never overwritten"))?;
    serde_json::to_writer_pretty(&mut output, value)?;
    output.write_all(b"\n")?;
    output.sync_all()?;
    Ok(())
}
