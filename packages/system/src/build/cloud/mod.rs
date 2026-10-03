//! Explicit, manually invoked private-cluster image publication.
use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::path::{Path, PathBuf};
mod registry;
mod render;
mod runtime;
mod tag;

#[cfg(test)]
mod tests;
const CONTEXT: &str = "gke_horde-fleet_us-central1-a_horde-build";
const NAMESPACE: &str = "adam-publisher";
const REGISTRY: &str = "us-central1-docker.pkg.dev/horde-fleet/hamster-system";
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub mode: String,
    pub profile: String,
    pub repo: PathBuf,
    pub revision: Option<String>,
    pub receipt: PathBuf,
    #[serde(default)]
    pub cache_only: bool,
    pub reuse_receipt: Option<PathBuf>,
}
#[derive(Clone)]
struct Profile {
    name: &'static str,
    source: &'static str,
    revision: Option<&'static str>,
    dockerfile: &'static str,
    images: Vec<(&'static str, String)>,
}
impl Profile {
    fn get(name: &str, revision: Option<&str>) -> Result<Self> {
        let profile = match name {
            "adam" => Self {
                name: "adam",
                source: "https://github.com/gethamster/adam",
                revision: None,
                dockerfile: "examples/branch-agent/Dockerfile",
                images: vec![
                    (
                        "branch-agent",
                        format!("adam-branch-agent:git-{}", revision.unwrap_or_default()),
                    ),
                    (
                        "adam-runs",
                        format!("adam-runs:git-{}", revision.unwrap_or_default()),
                    ),
                ],
            },
            "signals" => Self {
                name: "signals",
                source: "https://github.com/gethamster/signals",
                revision: Some("a6a852e57fb7ee9ded27e91ffa56432011a839d1"),
                dockerfile: "Dockerfile",
                images: vec![("signals", "signals:0.1.4".into())],
            },
            "signals-0.1.5" => Self {
                name: "signals-0.1.5",
                source: "https://github.com/gethamster/signals",
                revision: Some("746992c822b6f252ae51866de89ad66f0e6eb709"),
                dockerfile: "Dockerfile",
                images: vec![("signals", "signals:0.1.5".into())],
            },
            "bridge" => Self {
                name: "bridge",
                source: "https://github.com/gethamster/system",
                revision: Some("3007c93ddd446e1f2456919349baddf0a32e9bed"),
                // This historical profile builds its pinned pre-migration source tree.
                dockerfile: "bridge/Dockerfile",
                images: vec![(
                    "horde-bridge",
                    "horde-bridge:git-3007c93ddd446e1f2456919349baddf0a32e9bed".into(),
                )],
            },
            _ => anyhow::bail!("unsupported cloud publication profile"),
        };
        let commit = revision
            .or(profile.revision)
            .ok_or_else(|| anyhow::anyhow!("cloud source revision required"))?;
        ensure!(
            commit.len() == 40,
            "cloud source requires a complete 40-character commit"
        );
        super::source::revision(commit)?;
        if let Some(approved) = profile.revision {
            ensure!(
                commit == approved,
                "source revision is not the accepted profile commit"
            );
        }
        Ok(profile)
    }
    fn revision<'a>(&self, request: &'a Request) -> &'a str {
        request
            .revision
            .as_deref()
            .or(self.revision)
            .expect("validated revision")
    }
    fn version(&self) -> Option<&'static str> {
        match self.name {
            "signals" => Some("0.1.4"),
            "signals-0.1.5" => Some("0.1.5"),
            _ => None,
        }
    }
}
pub fn run(path: &Path) -> Result<Value> {
    let mut request: Request = serde_json::from_value(super::read_json(path)?)
        .map_err(|_| anyhow::anyhow!("invalid cloud build request"))?;
    let base = path.parent().unwrap_or(Path::new("."));
    for field in [&mut request.repo, &mut request.receipt] {
        if field.is_relative() {
            *field = base.join(&*field);
        }
    }
    if let Some(path) = &mut request.reuse_receipt
        && path.is_relative()
    {
        *path = base.join(&*path);
    }
    ensure!(
        ["render", "publish", "reuse"].contains(&request.mode.as_str()),
        "cloud mode must be render, publish, or reuse"
    );
    ensure!(
        !(request.mode == "reuse" && request.cache_only),
        "receipt reuse cannot build cache"
    );
    let profile = Profile::get(&request.profile, request.revision.as_deref())?;
    runtime::run(&request, &profile)
}
