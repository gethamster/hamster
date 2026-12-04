//! Compose leaves for verified retained owners which cannot execute on the host.
use super::{Environment, PreparedInstall, RetainedNative, Runtime, directory};
use crate::{
    bootstrap::runtime,
    install::{archive, container},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    io::Read,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

#[path = "apps_retained_docker_v2.rs"]
mod v2;

const ENTRY: &str = "native_uid=$(stat -c %u \"$1\"); native_gid=$(stat -c %g \"$1\"); socket_group=$(stat -c %g /var/run/docker.sock); exec /usr/local/bin/system runtime exec raw:/private/owner.env -- setpriv --reuid=\"$native_uid\" --regid=\"$native_gid\" --groups=\"$socket_group\" python3 \"$2/bin/native_package.py\" launch --package \"$2\" -- --bind 0.0.0.0:17510";

#[derive(PartialEq, Eq)]
pub(super) enum Lifecycle {
    Process,
    Compose,
}

fn manifest(owner: &RetainedNative) -> Result<Value> {
    let path = owner.package_root.join("manifest.json");
    let metadata = fs::symlink_metadata(&path)?;
    ensure!(
        metadata.is_file() && metadata.len() <= 8 * 1024 * 1024,
        "invalid retained native manifest"
    );
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}
fn lifecycle_on(
    p: &PreparedInstall,
    owner: &RetainedNative,
    host: &str,
    arch: &str,
) -> Result<Lifecycle> {
    let native = manifest(owner)?;
    let (os, cpu) = (
        native["platform"]["os"].as_str(),
        native["platform"]["architecture"].as_str(),
    );
    if matches!(
        (host, arch, os, cpu),
        ("macos", "aarch64", Some("Darwin"), Some("arm64"))
            | ("linux", "aarch64", Some("Linux"), Some("aarch64"))
    ) {
        return Ok(Lifecycle::Process);
    }
    ensure!(
        host == "macos"
            && arch == "aarch64"
            && os == Some("Linux")
            && cpu == Some("aarch64")
            && container::enabled(p),
        "retained package platform is incompatible with this installation"
    );
    Ok(Lifecycle::Compose)
}
pub(super) fn lifecycle(p: &PreparedInstall, owner: &RetainedNative) -> Result<Lifecycle> {
    lifecycle_on(p, owner, std::env::consts::OS, std::env::consts::ARCH)
}

/// Validate the old owner before configuration commits replacement routes or state.
pub(super) fn validate_owner_update(p: &PreparedInstall, runtime: &Runtime) -> Result<()> {
    validate_owner_update_on(p, runtime, std::env::consts::OS, std::env::consts::ARCH)
}
fn validate_owner_update_on(
    p: &PreparedInstall,
    runtime: &Runtime,
    host: &str,
    arch: &str,
) -> Result<()> {
    let owner = RetainedNative {
        package_root: super::recorded_package(p, runtime)?,
        deployment_id: runtime.native_deployment_id.clone(),
        url: runtime.native_url.clone(),
        environment: runtime.native_env.clone(),
    };
    // Only an owner that runs in a container has a composition to validate. A Mac
    // owner runs as a native process, and its package is not laid out under a release's
    // native directory, so planning a container for it refused every Mac update with
    // "retained package has no owning release".
    if lifecycle_on(p, &owner, host, arch)? == Lifecycle::Process {
        return Ok(());
    }
    plan(p, &owner)?;
    Ok(())
}

struct Plan {
    name: String,
    project: String,
    image: String,
    image_archive: PathBuf,
    env_file: PathBuf,
    environment: Environment,
    service: Value,
}
fn hash(value: &str, prefix: &str, length: usize) -> bool {
    value.strip_prefix(prefix).is_some_and(|s| {
        s.len() == length
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}
fn digest(mut input: impl Read) -> Result<String> {
    let mut hash = Sha256::new();
    let mut bytes = [0u8; 65536];
    loop {
        let n = input.read(&mut bytes)?;
        if n == 0 {
            break;
        }
        hash.update(&bytes[..n]);
    }
    Ok(format!("{:x}", hash.finalize()))
}
fn canonical(path: &Path) -> Result<PathBuf> {
    let actual = path.canonicalize()?;
    ensure!(
        path.is_absolute()
            && actual == path
            && path.to_str().is_some()
            && !path.to_string_lossy().chars().any(char::is_control),
        "retained paths must be canonical absolute paths"
    );
    Ok(actual)
}
fn state_root(p: &PreparedInstall, owner: &RetainedNative, key: &str) -> Result<PathBuf> {
    let path = canonical(Path::new(
        owner
            .environment
            .get(key)
            .context("retained owner state path missing")?,
    ))?;
    let metadata = fs::symlink_metadata(&path)?;
    ensure!(
        metadata.is_dir()
            && metadata.permissions().mode() & 0o077 == 0
            && path.starts_with(p.options.state.join("apps")),
        "retained state must remain in its private installation applications"
    );
    Ok(path)
}
fn project(p: &PreparedInstall) -> String {
    if p.options.port_offset == 0 {
        format!("hamster-{}", p.options.scope)
    } else {
        format!(
            "hamster-{}-install-{}",
            p.options.scope, p.options.port_offset
        )
    }
}
fn asset(root: &Path, name: &Value, prior: &Value) -> Result<PathBuf> {
    let name = name.as_str().context("retained release asset is missing")?;
    ensure!(
        !name.is_empty()
            && Path::new(name).components().count() == 1
            && matches!(
                Path::new(name).components().next(),
                Some(Component::Normal(_))
            ),
        "invalid retained release asset name"
    );
    let path = root.join(name);
    archive::verify(&path, &prior["assets"][name])?;
    Ok(path)
}

fn exact_members(package: &Path, expected: &BTreeSet<PathBuf>) -> Result<()> {
    let root = package.parent().context("retained package has no parent")?;
    let mut pending = vec![package.to_path_buf()];
    let mut actual = BTreeSet::new();
    while let Some(path) = pending.pop() {
        canonical(&path)?;
        let metadata = fs::symlink_metadata(&path)?;
        ensure!(
            metadata.is_file() || metadata.is_dir(),
            "retained package contains special files"
        );
        actual.insert(path.strip_prefix(root)?.to_path_buf());
        if metadata.is_dir() {
            for entry in fs::read_dir(path)? {
                pending.push(entry?.path());
            }
        }
    }
    ensure!(
        &actual == expected,
        "retained installed payload has unarchived members"
    );
    Ok(())
}

/// Compare the installed payload to the pinned archive before executing its own verifier.
fn verify_payload(archive_path: &Path, package: &Path) -> Result<()> {
    let mut child = Command::new("gzip")
        .args(["-dc"])
        .arg(archive_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let result = (|| {
        let mut tar = tar::Archive::new(
            child
                .stdout
                .take()
                .context("cannot read retained archive")?,
        );
        let root = Path::new(
            package
                .file_name()
                .context("invalid retained package root")?,
        );
        let mut seen = BTreeSet::new();
        for entry in tar.entries()? {
            let mut entry = entry?;
            let path = entry.path()?.into_owned();
            ensure!(
                path.components().all(|c| matches!(c, Component::Normal(_)))
                    && seen.insert(path.clone()),
                "invalid retained archive member"
            );
            let relative = path
                .strip_prefix(root)
                .context("retained archive has a different package root")?;
            let target = package.join(relative);
            ensure!(
                canonical(&target)? == target,
                "retained package cannot contain links"
            );
            if entry.header().entry_type().is_dir() {
                ensure!(target.is_dir(), "retained package directory differs");
            } else {
                ensure!(
                    entry.header().entry_type().is_file()
                        && fs::symlink_metadata(&target)?.is_file(),
                    "retained archive cannot contain special files"
                );
                ensure!(
                    digest(&mut entry)? == digest(fs::File::open(target)?)?,
                    "retained installed payload differs from its archive"
                );
            }
        }
        ensure!(!seen.is_empty(), "retained archive is empty");
        exact_members(package, &seen)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    result?;
    ensure!(status.success(), "cannot verify retained archive");
    let output = Command::new("python3")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .arg(package.join("bin/native_package.py"))
        .args(["verify", "--package"])
        .arg(package)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    ensure!(output.success(), "retained package verification failed");
    Ok(())
}

fn published_carrier(prior: &Value, image: &Value, native: &Value) -> bool {
    let Some(row) = image.as_object() else {
        return false;
    };
    let Some(registry) = image["registryManifestDigest"].as_str() else {
        return false;
    };
    let Some((repository, pinned)) = image["image"].as_str().and_then(|s| s.rsplit_once('@'))
    else {
        return false;
    };
    row.len() == 7
        && [
            "image",
            "imageId",
            "platform",
            "registryManifestDigest",
            "sourceCommit",
            "sourceRepository",
            "sourceTree",
        ]
        .iter()
        .all(|key| row.contains_key(*key))
        && image.get("nativePackageManifestSha256").is_none()
        && image.get("keyByteHashesRechecked").is_none()
        && image.get("nativeDeploymentId").is_none()
        && image["imageId"]
            .as_str()
            .is_some_and(|id| hash(id, "sha256:", 64) && id != registry)
        && hash(registry, "sha256:", 64)
        && !repository.is_empty()
        && !repository.contains('@')
        && !repository
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
        && pinned == registry
        && image["platform"] == "linux/arm64"
        && image["sourceRepository"] == "gethamster/system"
        && image["sourceRepository"] == prior["repository"]
        && image["sourceCommit"]
            .as_str()
            .is_some_and(|s| hash(s, "", 40))
        && image["sourceCommit"] == prior["sourceCommit"]
        && image["sourceCommit"] == native["source"]["gitCommit"]
        && image["sourceTree"]
            .as_str()
            .is_some_and(|s| hash(s, "", 40))
        && image["sourceTree"] == prior["sourceTree"]
}

fn plan(p: &PreparedInstall, owner: &RetainedNative) -> Result<Plan> {
    let state = canonical(&p.options.state)?;
    let package = canonical(&owner.package_root)?;
    let release = package
        .parent()
        .filter(|d| d.file_name().is_some_and(|s| s == "native"))
        .and_then(Path::parent)
        .context("retained package has no owning release")?;
    ensure!(
        release.parent() == Some(state.join("releases").as_path()),
        "retained package must belong to an installed release"
    );
    let prior: Value =
        serde_json::from_slice(&fs::read(release.join("distribution-manifest.json"))?)?;
    ensure!(
        prior["schemaVersion"] == 1
            && prior["repository"] == "gethamster/system"
            && prior["compositionProfile"] == "host-docker",
        "retained release has no host Docker provenance"
    );
    let native = manifest(owner)?;
    ensure!(
        native["platform"]["os"] == "Linux" && native["platform"]["architecture"] == "aarch64",
        "retained container requires a Linux ARM64 package"
    );
    let app = &prior["applications"]["agent"][&p.options.scope];
    let image = &prior["images"][format!("{}/core/discover", p.options.scope)];
    let manifest_sha = digest(fs::File::open(package.join("manifest.json"))?)?;
    let v2 = v2::verify(release, &prior, &p.options.scope, &package, &native)?;
    let legacy_manifest = image.get("nativePackageManifestSha256");
    let checked_hashes = image.get("keyByteHashesRechecked");
    let modern_manifest =
        checked_hashes.and_then(|hashes| hashes.get("/opt/system-agent/manifest.json"));
    ensure!(
        (v2 || published_carrier(&prior, image, &native)
            || ((legacy_manifest.is_some() || modern_manifest.is_some())
                && legacy_manifest
                    .is_none_or(|value| value.as_str() == Some(manifest_sha.as_str()))
                && checked_hashes.is_none_or(|_| {
                    modern_manifest
                        .is_some_and(|value| value.as_str() == Some(manifest_sha.as_str()))
                })
                && image.get("nativeDeploymentId").map_or_else(
                    || modern_manifest.is_some(),
                    |value| value.as_str() == Some(owner.deployment_id.as_str())
                )))
            && app["nativeDeploymentId"] == owner.deployment_id
            && native["artifacts"]["nativeDeploymentId"] == owner.deployment_id
            && hash(&owner.deployment_id, "build:", 32),
        "retained package deployment provenance differs"
    );
    for (app_key, native_key) in [
        ("binarySha256", "binarySha256"),
        ("compiledManifestSha256", "compiledManifestSha256"),
        ("sourceGraphSha256", "sourceGraphSha256"),
    ] {
        ensure!(
            app[app_key] == native["artifacts"][native_key]
                && app[app_key].as_str().is_some_and(|s| hash(s, "", 64)),
            "retained package artifact identity differs"
        );
    }
    ensure!(
        app["sourceRevision"] == native["application"]["revision"]
            && app["sourceCommit"] == native["source"]["gitCommit"]
            && app["adamSdk"] == native["adamSdk"],
        "retained package source provenance differs"
    );
    // Validate a canonical view without rewriting the retained executable's protocol.
    let canonical_environment = super::environment_migration::canonical(&owner.environment)?;
    let routes: Value = serde_json::from_str(
        canonical_environment
            .get("ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON")
            .context("retained owner routes missing")?,
    )?;
    ensure!(
        routes
            .as_object()
            .is_some_and(|r| !r.is_empty()
                && r.values().all(|v| v["applicationId"] == "system-agent"
                    && v["revision"] == app["sourceRevision"])),
        "retained logical revision differs from package"
    );
    let package_archive = asset(release, &app["asset"], &prior)?;
    verify_payload(&package_archive, &package)?;
    let image_id = image["imageId"]
        .as_str()
        .filter(|s| hash(s, "sha256:", 64))
        .context("retained release image identity missing")?
        .to_owned();
    let binding = prior["imageArchives"]
        .as_array()
        .context("retained image archive provenance missing")?
        .iter()
        .find(|v| {
            v["imageIds"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|id| id == &image_id))
        })
        .context("retained image has no pinned archive")?;
    let image_archive = asset(release, &binding["asset"], &prior)?;
    let url = url::Url::parse(&owner.url)?;
    ensure!(
        url.scheme() == "http"
            && url.host_str() == Some("127.0.0.1")
            && url.port().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url.path() == "/",
        "retained listener must remain canonical loopback HTTP"
    );
    let native_state = state_root(p, owner, "SYSTEM_AGENT_STATE_DIR")?;
    let observations = state_root(p, owner, "SYSTEM_OBSERVATION_SPOOL")?;
    ensure!(
        native_state != observations,
        "retained state and observation roots must be distinct"
    );
    let socket = container::docker_configuration(p)?["socket"]
        .as_str()
        .context("configured Docker socket missing")?
        .to_owned();
    let suffix = &owner.deployment_id[6..];
    let install_hash = format!("{:x}", Sha256::digest(state.to_string_lossy().as_bytes()));
    let name = format!("native-retained-{suffix}");
    let container_name = format!("system-retained-{}-{suffix}", &install_hash[..12]);
    let env_file = directory(p).join(format!("{name}.env"));
    let mut environment = owner.environment.clone();
    let old_tools = "ADAM_FOUNDRY_TOOLS_URL";
    let tools = "ADAM_STUDIO_TOOLS_URL";
    // The transport address changes inside Docker; its key remains the one the
    // retained package already consumes. Equal dual spellings receive the same URL.
    if !environment.contains_key(old_tools) || environment.contains_key(tools) {
        environment.insert(
            tools.into(),
            "http://studio.system.svc.cluster.local:8080".into(),
        );
    }
    if environment.contains_key(old_tools) {
        environment.insert(
            old_tools.into(),
            "http://studio.system.svc.cluster.local:8080".into(),
        );
    }
    environment.insert(
        "HOME".into(),
        native_state.join("home").to_string_lossy().into_owned(),
    );
    environment.insert("DOCKER_HOST".into(), "unix:///var/run/docker.sock".into());
    environment.insert(
        "SYSTEM_AGENT_EXPECTED_DEPLOYMENT_ID".into(),
        owner.deployment_id.clone(),
    );
    container::raw_environment(&environment)?;
    let bind = |source: Value, target: Value, read_only: bool| json!({"type":"bind","source":source,"target":target,"read_only":read_only,"bind":{"create_host_path":false}});
    let mut mounts = vec![
        bind(json!(package), json!(package), true),
        bind(json!(native_state), json!(native_state), false),
        bind(json!(observations), json!(observations), false),
        bind(json!(env_file), json!("/private/owner.env"), true),
        bind(json!(socket), json!("/var/run/docker.sock"), false),
    ];
    if let Some(credential) = environment.get("SYSTEM_AGENT_CHATGPT_ACCESS_FILE") {
        let path = canonical(Path::new(credential))?;
        let metadata = fs::symlink_metadata(&path)?;
        ensure!(
            metadata.is_file()
                && metadata.permissions().mode() & 0o077 == 0
                && metadata.nlink() == 1
                && metadata.len() <= 64 * 1024,
            "retained credential must remain a private regular file"
        );
        mounts.push(bind(json!(path), json!(path), true));
    }
    let service = json!({"container_name":container_name,"image":image_id,"pull_policy":"never","restart":"unless-stopped","user":"0:0","read_only":true,"tmpfs":["/tmp"],"security_opt":["no-new-privileges:true"],
        "entrypoint":["/bin/sh","-eu","-c",ENTRY,"retained-native",native_state,package],"command":[],"networks":["control"],"depends_on":{"discover":{"condition":"service_started"}},
        "ports":[{"host_ip":"127.0.0.1","published":url.port().unwrap().to_string(),"target":17510,"protocol":"tcp"}],"volumes":mounts,
        "healthcheck":{"test":["CMD","curl","--fail","--silent","http://127.0.0.1:17510/"],"interval":"2s","timeout":"2s","retries":3},
        "labels":{"hamster.system.install-state":state,"hamster.system.retained-deployment":owner.deployment_id,"hamster.system.retained-package":manifest_sha,"hamster.system.retained-image":image_id}});
    Ok(Plan {
        name,
        project: project(p),
        image: image_id,
        image_archive,
        env_file,
        environment,
        service,
    })
}

fn docker(p: &PreparedInstall, args: Vec<String>) -> Result<String> {
    let timeout = if args.starts_with(&["image".into(), "load".into()]) {
        Duration::from_secs(1800)
    } else {
        Duration::from_secs(30)
    };
    runtime::process("docker", &container::docker_arguments(p, args)?, timeout)
}
fn existing(p: &PreparedInstall, plan: &Plan) -> Result<Option<Value>> {
    let name = plan.service["container_name"]
        .as_str()
        .expect("generated name");
    let ids = docker(
        p,
        vec![
            "container".into(),
            "ls".into(),
            "--all".into(),
            "--filter".into(),
            format!("name=^/{name}$"),
            "--format".into(),
            "{{.ID}}".into(),
        ],
    )?;
    if ids.is_empty() {
        return Ok(None);
    }
    ensure!(
        ids.lines().count() == 1 && ids.bytes().all(|b| b.is_ascii_hexdigit()),
        "ambiguous retained container identity"
    );
    Ok(Some(serde_json::from_str(&docker(
        p,
        vec![
            "container".into(),
            "inspect".into(),
            "--format".into(),
            "{{json .}}".into(),
            ids,
        ],
    )?)?))
}
fn check_owned(plan: &Plan, inspected: &Value) -> Result<bool> {
    let service = &plan.service;
    ensure!(
        inspected["Image"] == plan.image
            && inspected["Name"] == format!("/{}", service["container_name"].as_str().unwrap())
            && inspected["Config"]["Labels"]["com.docker.compose.project"] == plan.project,
        "retained container belongs to a different owner"
    );
    for (key, value) in service["labels"].as_object().unwrap() {
        ensure!(
            inspected["Config"]["Labels"][key] == *value,
            "retained container ownership labels differ"
        );
    }
    ensure!(
        inspected["Config"]["Entrypoint"] == service["entrypoint"]
            && inspected["Config"]["User"] == "0:0"
            && inspected["HostConfig"]["ReadonlyRootfs"] == true
            && (inspected["Config"]["Cmd"].is_null() || inspected["Config"]["Cmd"] == json!([])),
        "retained container launch contract differs"
    );
    let mounts = inspected["Mounts"]
        .as_array()
        .context("retained container mounts missing")?;
    ensure!(
        mounts.len() == service["volumes"].as_array().unwrap().len(),
        "retained container mount set differs"
    );
    for expected in service["volumes"].as_array().unwrap() {
        ensure!(
            mounts.iter().any(|m| m["Type"] == "bind"
                && m["Source"] == expected["source"]
                && m["Destination"] == expected["target"]
                && m["RW"] == (expected["read_only"] != true)),
            "retained container mount ownership differs"
        );
    }
    let ports = inspected["HostConfig"]["PortBindings"]
        .as_object()
        .context("retained listener binding missing")?;
    let binding = json!([{"HostIp":"127.0.0.1","HostPort":service["ports"][0]["published"]}]);
    ensure!(
        ports.len() == 1 && ports.get("17510/tcp") == Some(&binding),
        "retained container publishes a different listener"
    );
    if inspected["State"]["Running"] == true {
        let active = inspected["NetworkSettings"]["Ports"]
            .as_object()
            .context("retained active listener missing")?;
        ensure!(
            active.get("17510/tcp") == Some(&binding)
                && active
                    .iter()
                    .all(|(key, value)| key == "17510/tcp" || value.is_null()),
            "retained active listener differs"
        );
    }
    let networks = inspected["NetworkSettings"]["Networks"]
        .as_object()
        .context("retained network missing")?;
    ensure!(
        networks.len() == 1 && networks.contains_key(&format!("{}_control", plan.project)),
        "retained container network differs"
    );
    Ok(inspected["State"]["Running"] == true)
}
fn plans(p: &PreparedInstall, r: &Runtime) -> Result<Vec<Plan>> {
    let mut result = Vec::new();
    let mut names = BTreeSet::new();
    for owner in &r.retained_native {
        if lifecycle(p, owner)? == Lifecycle::Compose {
            let plan = plan(p, owner)?;
            ensure!(
                names.insert(plan.name.clone()),
                "duplicate retained deployment owner"
            );
            result.push(plan);
        }
    }
    Ok(result)
}
fn validate_template(p: &PreparedInstall, template: &Value, plans: &[Plan]) -> Result<()> {
    if plans.is_empty() {
        return Ok(());
    }
    ensure!(
        template["name"] == project(p),
        "retained composition project differs"
    );
    let services = template["services"]
        .as_object()
        .context("composition services missing")?;
    ensure!(
        services.contains_key("discover") && template["networks"]["control"].is_object(),
        "retained composition requires Discovery and its control network"
    );
    for plan in plans {
        ensure!(
            !services.contains_key(&plan.name),
            "retained composition service collides with existing service"
        );
    }
    Ok(())
}
fn compose_service(service: &Value) -> Value {
    match service {
        Value::String(value) => Value::String(value.replace('$', "$$")),
        Value::Array(values) => Value::Array(values.iter().map(compose_service).collect()),
        Value::Object(values) => Value::Object(
            values
                .iter()
                .map(|(key, value)| (key.clone(), compose_service(value)))
                .collect(),
        ),
        value => value.clone(),
    }
}
pub(super) fn augment(p: &PreparedInstall, template: &mut Value) -> Result<()> {
    if !container::enabled(p) {
        return Ok(());
    }
    let r = super::read(p)?;
    let plans = plans(p, &r)?;
    validate_template(p, template, &plans)?;
    for plan in &plans {
        if let Some(container) = existing(p, plan)? {
            check_owned(plan, &container)?;
        }
    }
    for plan in plans {
        let identity = docker(
            p,
            vec![
                "image".into(),
                "inspect".into(),
                "--format".into(),
                "{{.Id}} {{.Os}}/{{.Architecture}}".into(),
                plan.image.clone(),
            ],
        );
        if identity.is_err() {
            docker(
                p,
                vec![
                    "image".into(),
                    "load".into(),
                    "--input".into(),
                    plan.image_archive.to_string_lossy().into_owned(),
                ],
            )?;
        }
        ensure!(
            docker(
                p,
                vec![
                    "image".into(),
                    "inspect".into(),
                    "--format".into(),
                    "{{.Id}} {{.Os}}/{{.Architecture}}".into(),
                    plan.image.clone()
                ]
            )? == format!("{} linux/arm64", plan.image),
            "retained image identity or architecture differs"
        );
        let home = Path::new(&plan.environment["HOME"]);
        super::private_directory(home)?;
        if let Ok(metadata) = fs::symlink_metadata(&plan.env_file) {
            ensure!(
                metadata.is_file()
                    && metadata.nlink() == 1
                    && metadata.permissions().mode() & 0o077 == 0,
                "retained environment must be a private regular file"
            );
        }
        archive::private_write(
            &plan.env_file,
            container::raw_environment(&plan.environment)?.as_bytes(),
        )?;
        let services = template["services"]
            .as_object_mut()
            .context("composition services missing")?;
        ensure!(
            !services.contains_key(&plan.name),
            "retained composition service collides with existing service"
        );
        services.insert(plan.name, compose_service(&plan.service));
    }
    Ok(())
}
pub(super) fn running(p: &PreparedInstall, owner: &RetainedNative) -> Result<bool> {
    let plan = plan(p, owner)?;
    let Some(container) = existing(p, &plan)? else {
        return Ok(false);
    };
    if !check_owned(&plan, &container)? {
        return Ok(false);
    }
    Ok(reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()?
        .get(format!("{}/", owner.url.trim_end_matches('/')))
        .send()
        .is_ok_and(|r| r.status().is_success()))
}
fn wait_until(timeout: Duration, mut check: impl FnMut() -> Result<bool>) -> Result<()> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if check()? {
            return Ok(());
        }
        ensure!(
            std::time::Instant::now() < deadline,
            "retained native container did not become ready; inspect its owning composition"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}
pub(super) fn ready(p: &PreparedInstall, owner: &RetainedNative) -> Result<()> {
    wait_until(Duration::from_secs(60), || running(p, owner))
}
pub(super) fn validate_stop(p: &PreparedInstall) -> Result<()> {
    if !container::enabled(p) {
        return Ok(());
    }
    for plan in plans(p, &super::read(p)?)? {
        if let Some(container) = existing(p, &plan)? {
            check_owned(&plan, &container)?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "apps_retained_docker_tests.rs"]
mod tests;
