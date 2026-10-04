//! Worker-side artifact publication; JSON request and receipt, no control-plane secrets.
use crate::build::source;
mod recipe;
mod registration;
use anyhow::{Result, anyhow, ensure};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::OpenOptions,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    #[serde(default = "local")]
    scope: String,
    project_slug: String,
    project_id: String,
    component: Option<String>,
    run_id: String,
    built_commit: String,
    tree_sha: String,
    #[serde(default = "dockerfile")]
    dockerfile: String,
    builder_image: String,
    runtime_image: String,
    registry_admission: Option<Value>,
    mode: Option<String>,
}
fn local() -> String {
    "local".into()
}
fn dockerfile() -> String {
    "Dockerfile".into()
}
fn valid_image(value: &str) -> bool {
    value.split_once("@sha256:").is_some_and(|(name, hash)| {
        name.as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"./_:-".contains(&c))
            && hash.len() == 64
            && hash
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    })
}
impl Request {
    fn legacy_scope(&self) -> bool {
        let permitted = (self.scope == "local"
            && ["hello", "calculator", "notes"].contains(&self.project_slug.as_str())
            && self.component.is_none())
            || (self.scope == "foundry"
                && self.project_slug == "system"
                && self.component.as_deref() == Some("signals"));
        let expected = uuid::Uuid::new_v5(
            &uuid::Uuid::NAMESPACE_URL,
            format!(
                "https://horde.sh/installations/{}/projects/{}",
                self.scope, self.project_slug
            )
            .as_bytes(),
        )
        .to_string();
        permitted && self.project_id == expected
    }
    fn validate(&self) -> Result<()> {
        if !self.legacy_scope() {
            registration::authorize(self)?;
        }
        ensure!(
            !self.run_id.is_empty()
                && self.run_id.len() <= 200
                && !matches!(self.run_id.as_str(), "." | "..")
                && self
                    .run_id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c)),
            "invalid Run identity"
        );
        source::relative(&self.dockerfile)?;
        source::revision(&self.built_commit)?;
        source::revision(&self.tree_sha)?;
        ensure!(
            valid_image(&self.builder_image) && valid_image(&self.runtime_image),
            "builder and runtime require immutable digests"
        );
        ensure!(
            self.mode.is_none() || matches!(self.mode.as_deref(), Some("probe" | "automated")),
            "unsupported worker publication mode"
        );
        Ok(())
    }
    fn identity(&self) -> Result<(String, String)> {
        self.validate()?;
        // Preserve Python's sorted-key JSON representation, including spaces.
        let recipe = format!(
            "{{\"builder_image\": {}, \"component\": {}, \"dockerfile\": {}, \"runtime_image\": {}}}",
            json!(self.builder_image),
            json!(self.component),
            json!(self.dockerfile),
            json!(self.runtime_image)
        );
        let mut ascii_recipe = String::new();
        for character in recipe.chars() {
            if character.is_ascii() {
                ascii_recipe.push(character);
            } else {
                for unit in character.encode_utf16(&mut [0; 2]) {
                    ascii_recipe.push_str(&format!("\\u{unit:04x}"));
                }
            }
        }
        let hash = format!("{:x}", Sha256::digest(ascii_recipe.as_bytes()));
        Ok((
            format!(
                "registry:5000/{}/{}:git-{}-{}",
                self.scope,
                self.project_slug,
                self.built_commit,
                &hash[..16]
            ),
            hash,
        ))
    }
}
trait Backend {
    fn execute(
        &self,
        program: &str,
        values: &[String],
        cwd: Option<&Path>,
        quiet: bool,
    ) -> Result<String> {
        source::command_sanitized(program, values, cwd, quiet)
    }
    fn invoke(
        &self,
        program: &str,
        values: &[&str],
        cwd: Option<&Path>,
        quiet: bool,
    ) -> Result<String> {
        self.execute(program, &args(values), cwd, quiet)
    }
    fn archive(&self, repo: &Path, commit: &str, destination: &Path) -> Result<(String, u64)> {
        source::archive_sanitized(repo, commit, destination)
    }
    fn lock_path(&self) -> PathBuf {
        PathBuf::from("/cache/target/.artifact-publish.lock")
    }
    fn available(&self, path: &Path) -> Result<u64> {
        Ok(fs2::available_space(path)?)
    }
    fn origin(&self) -> String {
        "http://registry:5000".into()
    }
    fn docker_host(&self) -> Option<String> {
        std::env::var("DOCKER_HOST").ok()
    }
    fn publish_endpoint(&self) -> Option<String> {
        std::env::var("SYSTEM_REGISTRY_PUBLISH_ENDPOINT").ok()
    }
    fn now(&self) -> Result<f64> {
        Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64())
    }
    fn live_admission_required(&self) -> bool {
        std::env::var("SYSTEM_REGISTRY_ADMISSION_REQUIRED").as_deref() == Ok("1")
    }
    fn reservation(&self, decision: &Value) -> Result<Value> {
        live_reservation(decision)
    }
}
struct Native;
impl Backend for Native {}

fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|s| (*s).into()).collect()
}
fn metadata(backend: &impl Backend, tag: &str) -> Result<Option<Value>> {
    let output = match backend.invoke("docker", &["image", "inspect", tag], None, false) {
        Ok(value) => value,
        Err(_) => return Ok(None),
    };
    let mut images: Vec<Value> =
        serde_json::from_str(&output).map_err(|_| anyhow!("invalid artifact metadata"))?;
    ensure!(images.len() == 1, "ambiguous artifact metadata");
    Ok(images.pop())
}
fn registry_digest(backend: &impl Backend, tag: &str) -> Result<Option<String>> {
    let name = tag
        .strip_prefix("registry:5000/")
        .ok_or_else(|| anyhow!("invalid scoped artifact tag"))?;
    let (repository, version) = name
        .rsplit_once(':')
        .ok_or_else(|| anyhow!("invalid artifact version"))?;
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()?;
    let response=client.head(format!("{}/v2/{repository}/manifests/{version}", backend.origin()))
        .header("Accept","application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json, application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json")
        .send().map_err(|_|anyhow!("scoped registry manifest probe failed"))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    ensure!(
        response.status().is_success(),
        "scoped registry manifest probe failed"
    );
    let digest = response
        .headers()
        .get("Docker-Content-Digest")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| anyhow!("registry omitted manifest digest"))?;
    ensure!(
        valid_image(&format!("image@{digest}")),
        "registry returned invalid manifest digest"
    );
    Ok(Some(digest.into()))
}
fn published_reuse(tag: &str, metadata: Option<&Value>, digest: Option<&str>) -> bool {
    let (Some(metadata), Some(digest)) = (metadata, digest) else {
        return false;
    };
    let Some((repository, _)) = tag.rsplit_once(':') else {
        return false;
    };
    metadata["RepoDigests"]
        .as_array()
        .is_some_and(|values| values.contains(&json!(format!("{repository}@{digest}"))))
}
fn transport_tag(backend: &impl Backend, canonical: &str) -> Result<String> {
    match backend.docker_host().as_deref() {
        Some("tcp://sandbox-docker:2375") => Ok(canonical.into()),
        Some("unix:///var/run/docker.sock") => {
            let endpoint = backend.publish_endpoint().ok_or_else(|| {
                anyhow!("host publication requires an explicit registry publish endpoint")
            })?;
            let (host, port) = endpoint
                .split_once(':')
                .ok_or_else(|| anyhow!("invalid registry publish endpoint"))?;
            ensure!(
                ["127.0.0.1", "localhost"].contains(&host)
                    && port.parse::<u16>().is_ok_and(|port| port > 0)
                    && port.bytes().all(|b| b.is_ascii_digit()),
                "host registry publish endpoint must be an explicit loopback port"
            );
            let suffix = canonical
                .strip_prefix("registry:5000/")
                .ok_or_else(|| anyhow!("invalid canonical registry identity"))?;
            Ok(format!("{endpoint}/{suffix}"))
        }
        _ => Err(anyhow!(
            "publication requires this installation Docker daemon"
        )),
    }
}
fn publication_state(backend: &impl Backend, tag: &str) -> Result<(Option<Value>, Option<String>)> {
    let transport = transport_tag(backend, tag)?;
    reconcile_publication(
        &transport,
        metadata(backend, &transport)?,
        registry_digest(backend, tag)?,
        || {
            backend.invoke("docker", &["pull", &transport], None, true)?;
            metadata(backend, &transport)
        },
    )
}
fn reconcile_publication(
    tag: &str,
    mut local: Option<Value>,
    digest: Option<String>,
    mut pull: impl FnMut() -> Result<Option<Value>>,
) -> Result<(Option<Value>, Option<String>)> {
    if digest.is_some() && !published_reuse(tag, local.as_ref(), digest.as_deref()) {
        local = pull()?;
        ensure!(
            published_reuse(tag, local.as_ref(), digest.as_deref()),
            "scoped registry tag could not be reconciled"
        );
    }
    Ok((local, digest))
}
fn admission(request: &Request, published: bool, now: f64) -> Result<()> {
    if published {
        return Ok(());
    }
    let decision = request
        .registry_admission
        .as_ref()
        .ok_or_else(|| anyhow!("new artifact requires fresh scoped registry admission"))?;
    let checked = decision["checked_at"]
        .as_f64()
        .ok_or_else(|| anyhow!("new artifact requires fresh scoped registry admission"))?;
    ensure!(
        decision["scope"] == request.scope
            && decision["admitted"] == true
            && (0.0..=60.0).contains(&(now - checked)),
        "new artifact requires fresh scoped registry admission"
    );
    Ok(())
}
fn live_reservation(decision: &Value) -> Result<Value> {
    ensure!(
        decision["endpoint"] == "http://registry-admission:8092"
            && decision["token_file"] == "/run/system/admission-token",
        "invalid registry admission authority"
    );
    let id = decision["reservation_id"]
        .as_str()
        .ok_or_else(|| anyhow!("invalid registry reservation"))?;
    ensure!(
        id.len() == 64
            && id
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)),
        "invalid registry reservation"
    );
    let token = crate::registry_admission::read_token(Path::new("/run/system/admission-token"))?;
    let response = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()?
        .get(format!(
            "http://registry-admission:8092/v1/reservations/{id}"
        ))
        .bearer_auth(token)
        .send()
        .map_err(|_| anyhow!("registry admission unavailable"))?;
    ensure!(
        response.status().is_success(),
        "registry reservation unavailable"
    );
    use std::io::Read;
    let mut bytes = Vec::new();
    response
        .take(16385)
        .read_to_end(&mut bytes)
        .map_err(|_| anyhow!("invalid registry reservation response"))?;
    ensure!(
        bytes.len() <= 16384,
        "invalid registry reservation response"
    );
    serde_json::from_slice(&bytes).map_err(|_| anyhow!("invalid registry reservation response"))
}
fn verify_reservation(
    request: &Request,
    recipe: &str,
    id: &Value,
    receipt: &Value,
    now: f64,
) -> Result<()> {
    let identity = &receipt["identity"];
    let expiry = receipt["lease_expiry"].as_f64().unwrap_or(0.0);
    ensure!(
        receipt["schema_version"] == 1
            && receipt["id"] == *id
            && receipt["state"] == "admitted"
            && expiry > now
            && expiry <= now + 3601.0
            && identity["schema_version"] == 1
            && identity["scope"] == request.scope
            && identity["project_id"] == request.project_id
            && identity["run_id"] == request.run_id
            && identity["built_commit"] == request.built_commit
            && identity["recipe_hash"] == recipe,
        "registry reservation is inactive or does not match publication"
    );
    Ok(())
}
fn check_admission(
    backend: &impl Backend,
    request: &Request,
    recipe: &str,
    published: bool,
) -> Result<Option<Value>> {
    if published {
        return Ok(None);
    }
    let automated = !request.legacy_scope()
        || backend.live_admission_required()
        || request.mode.as_deref() == Some("automated");
    let decision = request.registry_admission.as_ref();
    if automated || decision.is_some_and(|value| value.get("reservation_id").is_some()) {
        let decision =
            decision.ok_or_else(|| anyhow!("new artifact requires a live registry reservation"))?;
        let receipt = backend.reservation(decision)?;
        verify_reservation(
            request,
            recipe,
            &decision["reservation_id"],
            &receipt,
            backend.now()?,
        )?;
        Ok(Some(receipt))
    } else {
        admission(request, false, backend.now()?)?;
        Ok(None)
    }
}
fn verify_reserved_size(receipt: &Value, image: &Value) -> Result<()> {
    let reserved = receipt["identity"]["estimated_publish_bytes"]
        .as_u64()
        .ok_or_else(|| anyhow!("invalid publication byte reservation"))?;
    let size = image["Size"]
        .as_u64()
        .ok_or_else(|| anyhow!("artifact byte size is unavailable"))?;
    ensure!(
        reserved > 0 && size <= reserved,
        "artifact exceeds reserved publication bytes"
    );
    Ok(())
}
fn verify(request: &Request, image: &Value, recipe: &str) -> Result<()> {
    let labels = &image["Config"]["Labels"];
    ensure!(
        image["Architecture"] == "arm64"
            && image["Os"] == "linux"
            && labels["org.opencontainers.image.revision"] == request.built_commit
            && labels["sh.horde.tree"] == request.tree_sha
            && labels["sh.horde.recipe"] == recipe,
        "cached artifact provenance mismatch"
    );
    if !request.legacy_scope() {
        ensure!(
            labels["sh.horde.project"] == request.project_id
                && labels["sh.horde.scope"] == request.scope
                && labels["sh.horde.project-slug"] == request.project_slug
                && labels["sh.horde.component"].as_str() == request.component.as_deref(),
            "registered artifact project provenance mismatch"
        );
    }
    if let Some(component) = &request.component {
        ensure!(
            labels["sh.horde.component"] == *component,
            "cached component provenance mismatch"
        )
    }
    Ok(())
}

pub fn run(value: Value) -> Result<Value> {
    if value["schema_version"] == 2 && value["artifact_protocol_version"] == 1 {
        return crate::native_publish::run(value);
    }
    run_with(value, &Native)
}
fn run_with(value: Value, backend: &impl Backend) -> Result<Value> {
    let request: Request =
        serde_json::from_value(value).map_err(|_| anyhow!("invalid worker publication request"))?;
    let (tag, recipe) = request.identity()?;
    let transport = transport_tag(backend, &tag)?;
    if request.mode.as_deref() == Some("probe") {
        let (image, digest) = publication_state(backend, &tag)?;
        let reused = published_reuse(&transport, image.as_ref(), digest.as_deref());
        if reused {
            verify(&request, image.as_ref().unwrap(), &recipe)?
        } else {
            let directory = tempfile::Builder::new().prefix("recipe-probe-").tempdir()?;
            validate_committed_recipe(backend, &request, directory.path())?;
        }
        return Ok(json!({"reused":reused}));
    }
    publish(backend, &request, &tag, &recipe)
}
fn integrated_repo(request: &Request) -> PathBuf {
    PathBuf::from("/data/horde/projects")
        .join(&request.project_id)
        .join("workspaces")
        .join(&request.run_id)
        .join("integrated")
}
fn validate_committed_recipe(
    backend: &impl Backend,
    request: &Request,
    directory: &Path,
) -> Result<()> {
    let (tree, _) = backend.archive(&integrated_repo(request), &request.built_commit, directory)?;
    ensure!(
        tree == request.tree_sha && directory.join(&request.dockerfile).is_file(),
        "checkpoint lacks expected tree or committed recipe"
    );
    recipe::validate(
        directory,
        &request.dockerfile,
        &request.builder_image,
        &request.runtime_image,
    )
}
fn publish(backend: &impl Backend, request: &Request, tag: &str, recipe: &str) -> Result<Value> {
    let transport = transport_tag(backend, tag)?;
    let repo = integrated_repo(request);
    ensure!(
        backend.invoke("git", &["rev-parse", "HEAD"], Some(&repo), false)? == request.built_commit,
        "integrated head changed before publication"
    );
    ensure!(
        backend.invoke(
            "git",
            &["rev-parse", &format!("{}^{{tree}}", request.built_commit)],
            Some(&repo),
            false
        )? == request.tree_sha,
        "integrated tree differs from requested checkpoint"
    );
    let started = Instant::now();
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(backend.lock_path())?;
    lock.try_lock_exclusive()
        .map_err(|_| anyhow!("artifact publication lease is held"))?;
    let (existing, digest) = publication_state(backend, tag)?;
    let published = published_reuse(&transport, existing.as_ref(), digest.as_deref());
    let reused = published;
    let directory = tempfile::Builder::new()
        .prefix("local-artifact-")
        .tempdir()?;
    if !published {
        ensure!(
            backend.available(directory.path())? >= 4u64 * 1024 * 1024 * 1024,
            "disk pressure: publication admission paused"
        );
        validate_committed_recipe(backend, request, directory.path())?;
    }
    check_admission(backend, request, recipe, published)?;
    if !reused {
        let mut build = args(&[
            "buildx",
            "build",
            "--load",
            "--platform",
            "linux/arm64",
            "--label",
            &format!("org.opencontainers.image.revision={}", request.built_commit),
            "--label",
            &format!("sh.horde.tree={}", request.tree_sha),
            "--label",
            &format!("sh.horde.recipe={recipe}"),
            "--file",
            &request.dockerfile,
        ]);
        if !request.legacy_scope() {
            for (key, value) in [
                ("sh.horde.project", &request.project_id),
                ("sh.horde.scope", &request.scope),
                ("sh.horde.project-slug", &request.project_slug),
            ] {
                build.extend(args(&["--label", &format!("{key}={value}")]));
            }
        }
        if let Some(component) = &request.component {
            build.extend(args(&[
                "--label",
                &format!("sh.horde.component={component}"),
            ]))
        }
        for (key, value) in [
            ("BUILDER_IMAGE", &request.builder_image),
            ("GO_IMAGE", &request.builder_image),
            ("RUNTIME_IMAGE", &request.runtime_image),
            ("BUILT_COMMIT", &request.built_commit),
            ("SOURCE_TREE", &request.tree_sha),
        ] {
            build.extend(args(&["--build-arg", &format!("{key}={value}")]))
        }
        build.extend(args(&["-t", tag, "."]));
        backend.execute("docker", &build, Some(directory.path()), true)?;
    }
    let image = metadata(backend, if published { &transport } else { tag })?
        .ok_or_else(|| anyhow!("built artifact is missing"))?;
    verify(request, &image, recipe)?;
    if !published {
        if let Some(reservation) = check_admission(backend, request, recipe, false)? {
            verify_reserved_size(&reservation, &image)?;
        }
        if transport != tag {
            backend.invoke("docker", &["image", "tag", tag, &transport], None, true)?;
        }
        backend.invoke("docker", &["push", &transport], None, true)?;
    }
    let image =
        metadata(backend, &transport)?.ok_or_else(|| anyhow!("published artifact is missing"))?;
    verify(request, &image, recipe)?;
    let digest = registry_digest(backend, tag)?
        .ok_or_else(|| anyhow!("published registry digest is missing"))?;
    ensure!(
        published_reuse(&transport, Some(&image), Some(&digest)),
        "published image does not match registry digest"
    );
    let repository = transport.rsplit_once(':').unwrap().0;
    let images: Vec<_> = image["RepoDigests"]
        .as_array()
        .ok_or_else(|| anyhow!("artifact lacks immutable identity"))?
        .iter()
        .filter_map(Value::as_str)
        .filter(|image| image.starts_with(&format!("{repository}@sha256:")))
        .collect();
    ensure!(
        images.len() == 1,
        "published immutable image identity is ambiguous"
    );
    let canonical_repository = tag.rsplit_once(':').unwrap().0;
    let mut receipt = json!({"schema_version":1,"scope":request.scope,"project_id":request.project_id,"project_slug":request.project_slug,"component":request.component,"run_id":request.run_id,"built_commit":request.built_commit,"tree_sha":request.tree_sha,"image":format!("{canonical_repository}@{digest}"),"artifact_digest":digest,"platform":"linux/arm64","recipe_hash":recipe,"reused":reused,"publication_reused":published,"wall_seconds":started.elapsed().as_secs_f64()});
    if transport != tag {
        receipt["publication_image"] = json!(images[0]);
    }
    Ok(receipt)
}

#[cfg(test)]
#[path = "worker_publish/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "worker_publish/pipeline_tests.rs"]
mod pipeline_tests;
