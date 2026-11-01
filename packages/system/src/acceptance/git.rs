//! Opt-in atomic promotion proof against a disposable WALGIT repository.
use super::probe_support::{credentials, execute, token, write_receipt};
use anyhow::{Result, anyhow, bail, ensure};
use reqwest::{Method, blocking::Client, redirect::Policy};
use serde_json::{Value, json};
use std::{fs, io::Read, path::Path, process::Command, time::Duration};

const CHECKS: &[&str] = &[
    "atomic_success",
    "changed_run_denied",
    "changed_main_denied",
    "non_fast_forward_denied",
    "fixture_main_preserved_after_denials",
];
const HARNESS: &str = include_str!("git_harness.rs.txt");

trait Backend {
    fn request(
        &self,
        method: Method,
        url: &str,
        token: &str,
        payload: Option<&Value>,
    ) -> Result<Value>;
    fn harness(&self, remote: &str, source: &Path, token: &str) -> Result<Value>;
    fn source_identity(&self, source: &Path) -> Result<String>;
}

struct Native {
    client: Client,
}
impl Backend for Native {
    fn request(
        &self,
        method: Method,
        url: &str,
        token: &str,
        payload: Option<&Value>,
    ) -> Result<Value> {
        let message = self
            .client
            .request(method.clone(), url)
            .bearer_auth(token)
            .header("Content-Type", "application/json");
        let message = if let Some(payload) = payload {
            message.json(payload)
        } else {
            message
        };
        let response = message
            .send()
            .map_err(|_| anyhow!("fixture API request failed"))?;
        ensure!(
            response.status().is_success(),
            "fixture API rejected request: HTTP {}",
            response.status().as_u16()
        );
        let mut bytes = Vec::new();
        response
            .take(1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| anyhow!("cannot read fixture API response"))?;
        ensure!(
            bytes.len() <= 1024 * 1024,
            "fixture API response exceeds limit"
        );
        if method == Method::GET && !bytes.is_empty() {
            serde_json::from_slice(&bytes).map_err(|_| anyhow!("invalid fixture API response"))
        } else {
            Ok(Value::Null)
        }
    }
    fn harness(&self, remote: &str, source: &Path, token: &str) -> Result<Value> {
        ensure!(
            source.join("Cargo.toml").is_file(),
            "Releases source checkout is unavailable"
        );
        let temp = tempfile::Builder::new()
            .prefix("walgit-live-probe-")
            .tempdir()?;
        fs::create_dir(temp.path().join("src"))?;
        fs::write(temp.path().join("src/main.rs"), HARNESS)?;
        let source_string = source
            .to_str()
            .ok_or_else(|| anyhow!("Releases source path must be UTF-8"))?;
        let quoted = serde_json::to_string(source_string)?;
        let manifest = temp.path().join("Cargo.toml");
        fs::write(
            &manifest,
            format!(
                "[package]\nname=\"walgit-live-probe\"\nversion=\"0.0.0\"\nedition=\"2024\"\n[dependencies]\nreleases={{path={quoted}}}\nserde_json=\"1\"\ntempfile=\"3\"\n"
            ),
        )?;
        fs::copy(source.join("Cargo.lock"), temp.path().join("Cargo.lock"))?;
        execute(
            harness_command(source, &manifest, remote, token, false),
            Duration::from_secs(180),
        )?;
        let output = execute(
            harness_command(source, &manifest, remote, token, true),
            Duration::from_secs(180),
        )?;
        serde_json::from_slice(&output)
            .map_err(|_| anyhow!("invalid Releases atomic harness result"))
    }
    fn source_identity(&self, source: &Path) -> Result<String> {
        let mut command = Command::new("git");
        command.arg("-C").arg(source).args(["rev-parse", "HEAD"]);
        let bytes = execute(command, Duration::from_secs(30))?;
        let value =
            String::from_utf8(bytes).map_err(|_| anyhow!("invalid Releases source identity"))?;
        let value = value.trim();
        ensure!(
            [40, 64].contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "invalid Releases source identity"
        );
        Ok(value.into())
    }
}

fn harness_command(
    source: &Path,
    manifest: &Path,
    remote: &str,
    token: &str,
    run: bool,
) -> Command {
    let mut command = Command::new("cargo");
    command
        .env("GIT_ACCEPTANCE_TOKEN", token)
        .env("CARGO_TARGET_DIR", source.join("target"));
    if run {
        command.args(["run", "--quiet", "--locked", "--offline"]);
    } else {
        command.args(["generate-lockfile", "--offline"]);
    }
    command.arg("--manifest-path").arg(manifest);
    if run {
        command.arg("--").arg(remote);
    }
    command
}

pub fn run(scope: &str, state: &Path, releases_repo: &Path, receipt: &Path) -> Result<Value> {
    let client = Client::builder()
        .redirect(Policy::none())
        .no_proxy()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| anyhow!("cannot initialize Git acceptance client"))?;
    run_with(scope, state, releases_repo, receipt, &Native { client })
}

fn run_with(
    scope: &str,
    state: &Path,
    releases_repo: &Path,
    receipt: &Path,
    backend: &impl Backend,
) -> Result<Value> {
    let port = match scope {
        "standalone" => 17305,
        "local" => 17405,
        _ => bail!("scope must be standalone or local"),
    };
    ensure!(
        fs::symlink_metadata(receipt).is_err(),
        "acceptance receipt already exists"
    );
    let credentials = credentials(state, scope)?;
    let token = token(&credentials, "git_operator")?;
    let source = releases_repo
        .canonicalize()
        .map_err(|_| anyhow!("Releases source checkout is unavailable"))?;
    let source_commit = backend.source_identity(&source)?;
    let repository = format!("git-acceptance-{}", uuid::Uuid::new_v4().simple());
    let base = format!("http://127.0.0.1:{port}/{scope}/{repository}");
    let api = format!("{base}/api");
    let remote = format!("{base}.git");
    backend.request(Method::PUT, &api, token, None)?;
    let outcome = verify_fixture(backend, &api, &remote, &source, token);
    // Cleanup must succeed before a receipt can assert the disposable fixture is gone.
    let cleanup = backend.request(Method::DELETE, &api, token, None);
    ensure!(
        cleanup.is_ok(),
        "Git acceptance fixture cleanup failed; no passing receipt was written"
    );
    let checks = outcome?;
    let result = json!({"schema_version":1,"scope":scope,"fixture_remote":remote,"fixture_removed":true,
        "release_source_commit":source_commit,"checks":checks,
        "mismatched_tree_gate":"covered by Release signed_tree_mismatch_holds_without_promotion unit test; not exercised against this fixture"});
    write_receipt(receipt, &result, false)?;
    Ok(result)
}

fn verify_fixture(
    backend: &impl Backend,
    api: &str,
    remote: &str,
    source: &Path,
    token: &str,
) -> Result<Value> {
    let policy = fixture_policy();
    let endpoint = format!("{api}/policy");
    backend.request(Method::PUT, &endpoint, token, Some(&policy))?;
    let saved = backend.request(Method::GET, &endpoint, token, None)?;
    ensure!(
        normalize_policy(saved) == policy,
        "fixture policy was not verified"
    );
    let checks = backend.harness(remote, source, token)?;
    ensure!(
        CHECKS
            .iter()
            .all(|check| checks[*check] == Value::Bool(true)),
        "live Git acceptance did not pass"
    );
    Ok(checks)
}

fn fixture_policy() -> Value {
    json!({"version":1,"groups":[],"rules":[
        {"name":"operator-fixture-only","match":{"refs":["refs/**"]},"effect":{"protect":{"restricts":["create","update","delete"],"bypass":["operator"]}}},
        {"name":"no-force-push","match":{"refs":["refs/**"]},"effect":{"protect":{"restricts":["force-push"],"bypass":[]}}}
    ]})
}

fn normalize_policy(value: Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .filter(|(key, value)| {
                    !value.is_null()
                        && !(["principals", "paths"].contains(&key.as_str())
                            && value.as_array().is_some_and(Vec::is_empty))
                })
                .map(|(key, value)| (key, normalize_policy(value)))
                .collect(),
        ),
        Value::Array(values) => Value::Array(values.into_iter().map(normalize_policy).collect()),
        value => value,
    }
}

#[cfg(test)]
#[path = "git_tests.rs"]
mod tests;
