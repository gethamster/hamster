use super::images::{Recipe, Recipes, hash, validate_image, validate_native};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub(super) trait Backend {
    fn call(&self, program: &str, arguments: &[OsString], stream: bool) -> Result<String>;
}
pub(super) struct Local;
impl Backend for Local {
    fn call(&self, program: &str, arguments: &[OsString], stream: bool) -> Result<String> {
        let mut command = Command::new(program);
        command.args(arguments).env_clear();
        for key in [
            "PATH",
            "HOME",
            "TMPDIR",
            "DOCKER_HOST",
            "DOCKER_CONFIG",
            "DOCKER_BUILDKIT",
            "SSL_CERT_FILE",
        ] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        if stream {
            ensure!(
                command
                    .status()
                    .context("cannot run build command")?
                    .success(),
                "build command failed"
            );
            Ok(String::new())
        } else {
            let output = command
                .stderr(Stdio::null())
                .output()
                .context("cannot run verification command")?;
            ensure!(output.status.success(), "verification command failed");
            Ok(String::from_utf8(output.stdout)
                .context("invalid command output")?
                .trim()
                .into())
        }
    }
}
pub(super) fn command(program: &str, arguments: &[&OsStr], stream: bool) -> Result<String> {
    Local.call(
        program,
        &arguments
            .iter()
            .map(|value| value.to_os_string())
            .collect::<Vec<_>>(),
        stream,
    )
}
fn args(arguments: &[&str]) -> Vec<OsString> {
    arguments.iter().map(OsString::from).collect()
}
fn inspect(backend: &impl Backend, identity: &str) -> Result<Value> {
    let output = backend.call("docker", &args(&["image", "inspect", identity]), false)?;
    let records: Value = serde_json::from_str(&output).context("invalid Docker image metadata")?;
    let records = records
        .as_array()
        .context("Docker image metadata must be an array")?;
    ensure!(records.len() == 1, "image identity is ambiguous");
    Ok(records[0].clone())
}
fn input_tag(backend: &impl Backend, record: &Value) -> Result<String> {
    let identity = record["imageId"]
        .as_str()
        .context("input image identity missing")?;
    ensure!(
        hash(identity, "sha256:", 64),
        "input requires complete immutable image ID"
    );
    validate_image(identity, &inspect(backend, identity)?)?;
    let tag = format!("system-build-input:{}", &identity[7..]);
    backend.call("docker", &args(&["image", "tag", identity, &tag]), false)?;
    validate_image(identity, &inspect(backend, &tag)?)?;
    Ok(tag)
}
struct Candidate {
    root: PathBuf,
    sdk: PathBuf,
    package: PathBuf,
    output: PathBuf,
    commit: String,
    package_hash: String,
    native: Value,
    inputs: Value,
}
fn candidate_inputs(arguments: &[String], backend: &impl Backend) -> Result<Candidate> {
    let values = super::options(
        arguments,
        &[
            "--repository",
            "--inputs",
            "--native-package",
            "--output",
            "--sdk-repository",
        ],
    )?;
    let root = PathBuf::from(&values["--repository"])
        .canonicalize()
        .context("repository missing")?;
    let sdk = PathBuf::from(
        values
            .get("--sdk-repository")
            .context("--sdk-repository <adam checkout> required: Studio links Adam crates")?,
    )
    .canonicalize()
    .context("SDK repository missing")?;
    let output = PathBuf::from(&values["--output"]);
    ensure!(!output.exists(), "candidate output already exists");
    let output_parent = output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    ensure!(
        !output_parent.canonicalize()?.starts_with(&root),
        "candidate image locks must stay outside the checkout"
    );
    let package = PathBuf::from(&values["--native-package"])
        .canonicalize()
        .context("native package missing")?;
    let mut git = args(&["-C"]);
    git.push(root.clone().into_os_string());
    git.extend(args(&["rev-parse", "HEAD"]));
    let commit = backend.call("git", &git, false)?;
    git.truncate(2);
    git.extend(args(&["status", "--porcelain", "--untracked-files=normal"]));
    ensure!(
        backend.call("git", &git, false)?.is_empty(),
        "build candidates require a clean reviewed checkout"
    );
    let bytes =
        fs::read(package.join("manifest.json")).context("native package manifest missing")?;
    ensure!(
        bytes.len() <= 8 * 1024 * 1024,
        "native package manifest exceeds bound"
    );
    let native: Value =
        serde_json::from_slice(&bytes).context("native package manifest invalid")?;
    validate_native(&native, &commit)?;
    let package_hash = format!("{:x}", Sha256::digest(&bytes));
    let verifier = root.join("apps/agent/scripts/native_package.py");
    backend.call(
        "python3",
        &[
            verifier.into_os_string(),
            "verify".into(),
            "--package".into(),
            package.clone().into_os_string(),
            "--manifest-sha256".into(),
            package_hash.clone().into(),
        ],
        false,
    )?;
    let inputs: Value =
        serde_json::from_slice(&fs::read(&values["--inputs"])?).context("image inputs invalid")?;
    ensure!(inputs.is_object(), "image inputs must be an object");
    for recipe in Recipes::all() {
        ensure!(
            root.join(recipe.path).is_file(),
            "declared build recipe missing"
        );
        for (_, name) in recipe.dependencies {
            ensure!(
                inputs.get(*name).is_some(),
                "required upstream image missing: {name}"
            );
        }
    }
    Ok(Candidate {
        root,
        sdk,
        package,
        output,
        commit,
        package_hash,
        native,
        inputs,
    })
}
fn artifact(
    backend: &impl Backend,
    candidate: &Candidate,
    recipe: &Recipe,
    tags: &BTreeMap<String, String>,
    sdk_context: &Path,
) -> Result<Value> {
    let tag = format!("system-host-candidate:{}-{}", recipe.name, candidate.commit);
    let mut build = args(&[
        "build",
        "--platform",
        "linux/arm64",
        "--label",
        &format!("org.opencontainers.image.revision={}", candidate.commit),
        "-t",
        &tag,
        "-f",
    ]);
    build.push(candidate.root.join(recipe.path).into_os_string());
    for (argument, name) in recipe.dependencies {
        build.extend(args(&[
            "--build-arg",
            &format!("{argument}={}", tags[*name]),
        ]));
    }
    if recipe.native_package {
        build.extend(args(&[
            "--build-context",
            &format!("native_package={}", candidate.package.display()),
            "--build-arg",
            &format!("NATIVE_PACKAGE_MANIFEST_SHA256={}", candidate.package_hash),
            "--build-arg",
            &format!("SYSTEM_SOURCE_COMMIT={}", candidate.commit),
        ]));
    }
    if recipe.sdk {
        build.extend(args(&[
            "--build-context",
            &format!("adam-sdk={}", sdk_context.display()),
        ]));
    }
    build.push(candidate.root.clone().into_os_string());
    backend.call("docker", &build, true)?;
    let image = inspect(backend, &tag)?;
    let id = image["Id"]
        .as_str()
        .context("built image identity missing")?;
    validate_image(id, &image)?;
    let inputs: BTreeMap<_, _> = recipe
        .dependencies
        .iter()
        .map(|(argument, name)| (*argument, candidate.inputs[*name]["imageId"].clone()))
        .collect();
    Ok(json!({"imageId":id,"sourceCommit":candidate.commit,"recipe":recipe.path,"inputs":inputs}))
}
pub(super) fn candidate(arguments: &[String]) -> Result<Value> {
    candidate_with(arguments, &Local)
}
pub(super) fn candidate_with(arguments: &[String], backend: &impl Backend) -> Result<Value> {
    let candidate = candidate_inputs(arguments, backend)?;
    let mut tags = BTreeMap::new();
    for (name, record) in candidate
        .inputs
        .as_object()
        .context("image inputs invalid")?
    {
        tags.insert(name.clone(), input_tag(backend, record)?);
    }
    // The Adam SDK is private, so recipes that link it read a bundle, not the network.
    let sdk_context = tempfile::tempdir()?;
    let bundle = sdk_context.path().join("sdk.bundle");
    let mut git = args(&["-C"]);
    git.push(candidate.sdk.clone().into_os_string());
    git.extend(args(&["bundle", "create"]));
    git.push(bundle.into_os_string());
    git.push("--all".into());
    backend.call("git", &git, false)?;
    let mut images = BTreeMap::new();
    for recipe in Recipes::all() {
        images.insert(
            recipe.name,
            artifact(backend, &candidate, &recipe, &tags, sdk_context.path())?,
        );
    }
    let result = json!({"composition_profile":"host-docker","images":images,"nativePackageManifestSha256":candidate.package_hash,"nativeDeploymentId":candidate.native["artifacts"]["nativeDeploymentId"]});
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&candidate.output)
        .context("cannot create new candidate manifest")?;
    use std::io::Write;
    writeln!(file, "{}", serde_json::to_string_pretty(&result)?)?;
    Ok(result)
}
