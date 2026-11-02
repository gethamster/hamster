//! Build the existing owning native package on Linux from actual Git bundles.
use super::build::{Backend, Local};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{ffi::OsString, fs, path::PathBuf};

const RECIPE: &str = "discovery/containers/native-package/Dockerfile";

enum ModelProvider {
    OpenAi,
    ChatGpt,
    OpenRouter,
    Tuara,
}
impl ModelProvider {
    fn name(&self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::ChatGpt => "chatgpt",
            Self::OpenRouter => "openrouter",
            Self::Tuara => "tuara",
        }
    }
}
struct ModelSelection {
    provider: ModelProvider,
    id: String,
}
impl ModelSelection {
    fn parse(provider: &str, id: &str) -> Result<Self> {
        let provider = match provider {
            "openai" => ModelProvider::OpenAi,
            "chatgpt" => ModelProvider::ChatGpt,
            "openrouter" => ModelProvider::OpenRouter,
            "tuara" => ModelProvider::Tuara,
            _ => anyhow::bail!("unsupported native model provider"),
        };
        let segments: Vec<_> = id.split('/').collect();
        ensure!(
            id.len() <= 128
                && segments.len()
                    <= if matches!(provider, ModelProvider::OpenRouter | ModelProvider::Tuara) {
                        2
                    } else {
                        1
                    }
                && segments.iter().all(|segment| !segment.is_empty()
                    && !matches!(*segment, "." | "..")
                    && segment
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric()
                            || matches!(byte, b'-' | b'_' | b'.'))),
            "invalid native model identifier; only OpenRouter and Tuara accept provider/model"
        );
        Ok(Self {
            provider,
            id: id.into(),
        })
    }
}
pub(super) fn package(arguments: &[String]) -> Result<Value> {
    build_with(arguments, &Local)
}
fn git(backend: &impl Backend, root: &std::path::Path, tail: &[&str]) -> Result<String> {
    let mut args = vec![OsString::from("-C"), root.as_os_str().into()];
    args.extend(tail.iter().map(OsString::from));
    backend.call("git", &args, false)
}
struct Paths {
    root: PathBuf,
    sdk: PathBuf,
    output: PathBuf,
    profile: String,
    platform: String,
    backend: String,
    model: ModelSelection,
}
fn paths(arguments: &[String]) -> Result<Paths> {
    let arguments = if arguments.iter().any(|argument| argument == "--platform") {
        arguments.to_vec()
    } else {
        [arguments, &["--platform".into(), "linux/arm64".into()]].concat()
    };
    let arguments = if arguments
        .iter()
        .any(|argument| argument == "--sandbox-backend")
    {
        arguments
    } else {
        [arguments, vec!["--sandbox-backend".into(), "docker".into()]].concat()
    };
    let arguments = if arguments
        .iter()
        .any(|argument| argument == "--model-provider")
    {
        arguments
    } else {
        [arguments, vec!["--model-provider".into(), "chatgpt".into()]].concat()
    };
    let default_model = if arguments
        .windows(2)
        .any(|pair| pair == ["--model-provider", "tuara"])
    {
        "google/gemini-4-argon"
    } else if arguments
        .windows(2)
        .any(|pair| pair == ["--model-provider", "openrouter"])
    {
        "openai/gpt-oss-120b"
    } else {
        "gpt-6.1-sol"
    };
    let arguments = if arguments.iter().any(|argument| argument == "--model-id") {
        arguments
    } else {
        [arguments, vec!["--model-id".into(), default_model.into()]].concat()
    };
    let options = super::options(
        &arguments,
        &[
            "--repository",
            "--sdk-repository",
            "--execution-profile",
            "--output",
            "--platform",
            "--sandbox-backend",
            "--model-provider",
            "--model-id",
        ],
    )?;
    let profile = &options["--execution-profile"];
    let platform = &options["--platform"];
    let backend = &options["--sandbox-backend"];
    let model = ModelSelection::parse(&options["--model-provider"], &options["--model-id"])?;
    ensure!(
        matches!(backend.as_str(), "docker" | "process" | "ax"),
        "unsupported native sandbox backend"
    );
    ensure!(
        matches!(platform.as_str(), "linux/arm64" | "linux/amd64"),
        "unsupported native build platform"
    );
    ensure!(
        matches!(profile.as_str(), "studio" | "local"),
        "unsupported native execution profile"
    );
    let root = PathBuf::from(&options["--repository"]).canonicalize()?;
    let sdk = PathBuf::from(&options["--sdk-repository"]).canonicalize()?;
    let output = PathBuf::from(&options["--output"]);
    ensure!(
        output.symlink_metadata().is_err(),
        "native package output already exists"
    );
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."))
        .canonicalize()?;
    ensure!(
        !parent.starts_with(&root),
        "native package output must stay outside the checkout"
    );
    let output = parent.join(
        output
            .file_name()
            .context("output directory name required")?,
    );
    ensure!(
        !output
            .to_string_lossy()
            .bytes()
            .any(|b| b == b',' || b.is_ascii_control()),
        "native output path contains Docker option separators"
    );
    ensure!(
        root.join(RECIPE).is_file(),
        "declared Linux packaging recipe missing"
    );
    Ok(Paths {
        root,
        sdk,
        output,
        profile: profile.clone(),
        platform: platform.clone(),
        backend: backend.clone(),
        model,
    })
}
fn identities(paths: &Paths, backend: &impl Backend) -> Result<(String, String)> {
    ensure!(
        git(
            backend,
            &paths.root,
            &["status", "--porcelain", "--untracked-files=normal"]
        )?
        .is_empty(),
        "native packages require a clean reviewed checkout"
    );
    let commit = git(backend, &paths.root, &["rev-parse", "HEAD"])?;
    ensure!(
        super::images::hash(&commit, "", 40),
        "invalid native source commit"
    );
    let sdk_commit = locked_sdk(&paths.root)?;
    ensure!(
        git(backend, &paths.sdk, &["rev-parse", &sdk_commit])? == sdk_commit,
        "locked SDK source missing"
    );
    Ok((commit, sdk_commit))
}
fn locked_sdk(root: &std::path::Path) -> Result<String> {
    let lock: toml::Value = fs::read_to_string(root.join("apps/agent/Cargo.lock"))?.parse()?;
    let source = lock
        .get("package")
        .and_then(toml::Value::as_array)
        .context("native dependency lock invalid")?
        .iter()
        .find(|p| p.get("name").and_then(toml::Value::as_str) == Some("adam"))
        .context("locked Adam SDK missing")?
        .get("source")
        .and_then(toml::Value::as_str)
        .context("locked Adam SDK source missing")?;
    let sdk_commit = source
        .strip_prefix("git+https://github.com/gethamster/adam.git?rev=")
        .and_then(|s| s.split_once('#'))
        .filter(|(a, b)| a == b && super::images::hash(a, "", 40))
        .context("SDK source must be exactly pinned")?
        .0;
    Ok(sdk_commit.into())
}
fn bundles(paths: &Paths, backend: &impl Backend) -> Result<tempfile::TempDir> {
    let context = tempfile::tempdir()?;
    for (repository, name, revision) in [
        (&paths.root, "system.bundle", "HEAD"),
        (&paths.sdk, "sdk.bundle", "--all"),
    ] {
        let bundle = context.path().join(name);
        git(
            backend,
            repository,
            &[
                "bundle",
                "create",
                bundle.to_str().context("invalid bundle path")?,
                revision,
            ],
        )?;
    }
    Ok(context)
}
pub(super) fn build_with(arguments: &[String], backend: &impl Backend) -> Result<Value> {
    let paths = paths(arguments)?;
    let (commit, sdk_commit) = identities(&paths, backend)?;
    let context = bundles(&paths, backend)?;
    let args: Vec<OsString> = vec![
        "build".into(),
        "--platform".into(),
        paths.platform.clone().into(),
        "-f".into(),
        paths.root.join(RECIPE).into_os_string(),
        "--build-arg".into(),
        format!("SYSTEM_SOURCE_COMMIT={commit}").into(),
        "--build-arg".into(),
        format!("EXECUTION_PROFILE={}", paths.profile).into(),
        "--build-arg".into(),
        format!("SANDBOX_BACKEND={}", paths.backend).into(),
        "--build-arg".into(),
        format!("MODEL_PROVIDER={}", paths.model.provider.name()).into(),
        "--build-arg".into(),
        format!("MODEL_ID={}", paths.model.id).into(),
        "--output".into(),
        format!("type=local,dest={}", paths.output.display()).into(),
        context.path().as_os_str().into(),
    ];
    backend.call("docker", &args, true)?;
    let manifest = verify_output(backend, &paths, &commit)?;
    Ok(
        json!({"sourceCommit":commit,"sdkCommit":sdk_commit,"executionProfile":paths.profile,"sandboxBackend":paths.backend,"modelProvider":paths.model.provider.name(),"modelId":paths.model.id,"platform":{"os":"linux","architecture":paths.platform.strip_prefix("linux/").context("invalid build platform")?},"output":paths.output,"recipe":RECIPE,"nativeDeploymentId":manifest["artifacts"]["nativeDeploymentId"]}),
    )
}

fn verify_output(backend: &impl Backend, paths: &Paths, commit: &str) -> Result<Value> {
    use sha2::{Digest, Sha256};
    let packages = fs::read_dir(&paths.output)?
        .collect::<std::io::Result<Vec<_>>>()?
        .into_iter()
        .filter(|entry| entry.path().join("manifest.json").is_file())
        .collect::<Vec<_>>();
    ensure!(
        packages.len() == 1,
        "Linux packaging output requires one owning package"
    );
    let package = packages[0].path();
    let bytes = fs::read(package.join("manifest.json"))?;
    ensure!(
        bytes.len() <= 8 * 1024 * 1024,
        "native manifest exceeds bound"
    );
    let manifest: Value = serde_json::from_slice(&bytes)?;
    let architecture = if paths.platform == "linux/arm64" {
        "aarch64"
    } else {
        "x86_64"
    };
    ensure!(
        manifest["platform"]["os"] == "Linux"
            && manifest["platform"]["architecture"] == architecture
            && manifest["source"]["gitCommit"] == commit
            && manifest["source"]["dirty"] == false,
        "native package source or actual platform differs"
    );
    ensure!(
        manifest["artifacts"]["nativeDeploymentId"]
            .as_str()
            .is_some_and(|id| super::images::hash(id, "build:", 32)),
        "native deployment identity missing"
    );
    ensure!(
        manifest["build"]["execution"]["profile"] == paths.profile,
        "native execution profile differs"
    );
    ensure!(
        manifest["build"]["execution"]["sandboxBackend"] == paths.backend,
        "native sandbox backend differs"
    );
    ensure!(
        manifest["build"]["execution"]["modelProvider"] == paths.model.provider.name()
            && manifest["build"]["execution"]["modelId"] == paths.model.id,
        "native model execution identity differs"
    );
    let hash = format!("{:x}", Sha256::digest(&bytes));
    backend.call(
        "python3",
        &[
            paths
                .root
                .join("apps/agent/scripts/native_package.py")
                .into_os_string(),
            "verify".into(),
            "--package".into(),
            package.into_os_string(),
            "--manifest-sha256".into(),
            hash.into(),
        ],
        false,
    )?;
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routers_accept_namespaced_models_without_relaxing_other_providers() {
        for provider in ["openrouter", "tuara"] {
            let selected = ModelSelection::parse(provider, "openai/gpt-oss-120b").unwrap();
            assert_eq!(selected.provider.name(), provider);
            for invalid in [
                "",
                "../model",
                "vendor/..",
                "vendor/model/extra",
                "https://host/model",
                "model?key=secret",
            ] {
                assert!(ModelSelection::parse(provider, invalid).is_err());
            }
        }
        assert!(ModelSelection::parse("openai", "openai/gpt-oss-120b").is_err());
        assert!(ModelSelection::parse("unknown", "model").is_err());
    }
}
