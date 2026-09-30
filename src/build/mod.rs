//! Explicit artifact publication, separate from installation and promotion.
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};
mod logs;
mod publish;
mod registry;
pub(crate) mod source;
pub use publish::publish;
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub repo: PathBuf,
    pub revision: String,
    pub registry: String,
    pub name: String,
    #[serde(default = "dockerfile")]
    pub dockerfile: String,
    pub target: Option<String>,
    pub component: Option<String>,
    #[serde(default)]
    pub build_args: BTreeMap<String, String>,
    pub receipt: PathBuf,
    pub state_dir: PathBuf,
    #[serde(default = "minimum")]
    pub min_free_gib: u64,
}
fn dockerfile() -> String {
    "Dockerfile".into()
}
fn minimum() -> u64 {
    4
}
pub fn run(path: &Path) -> Result<Value> {
    dispatch(path, publish)
}
fn dispatch(path: &Path, publisher: impl Fn(&Request) -> Result<Value>) -> Result<Value> {
    let value = read_json(path)?;
    let mut request: Request = serde_json::from_value(value)
        .map_err(|_| anyhow::anyhow!("invalid artifact build request"))?;
    let base = path.parent().unwrap_or(Path::new("."));
    for value in [
        &mut request.repo,
        &mut request.receipt,
        &mut request.state_dir,
    ] {
        if value.is_relative() {
            *value = base.join(&*value);
        }
    }
    publisher(&request)
}
fn read_json(path: &Path) -> Result<Value> {
    use std::io::Read;
    let file = std::fs::File::open(path).map_err(|_| anyhow::anyhow!("build input unavailable"))?;
    let mut bytes = Vec::new();
    file.take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| anyhow::anyhow!("cannot read build input"))?;
    anyhow::ensure!(bytes.len() <= 1024 * 1024, "build input exceeds limit");
    serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("invalid build input"))
}
#[cfg(test)]
mod tests;

pub mod cloud;
