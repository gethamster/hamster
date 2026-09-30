use anyhow::{Result, anyhow, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    foundry_state: PathBuf,
    local_state: PathBuf,
    component: String,
    release_key: String,
    build_receipt: PathBuf,
    expected_manifest_hash: String,
    promotion_key: String,
}
fn read(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|_| anyhow!("promotion input unavailable"))?
        .take(4 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| anyhow!("cannot read promotion input"))?;
    ensure!(
        bytes.len() <= 4 * 1024 * 1024,
        "promotion input exceeds limit"
    );
    Ok(bytes)
}
pub fn run(path: &Path) -> Result<Value> {
    let mut request: Request =
        serde_json::from_slice(&read(path)?).map_err(|_| anyhow!("invalid promotion request"))?;
    let base = path.parent().unwrap_or(Path::new("."));
    for path in [
        &mut request.foundry_state,
        &mut request.local_state,
        &mut request.build_receipt,
    ] {
        if path.is_relative() {
            *path = base.join(&*path);
        }
    }
    let build: Value = serde_json::from_slice(&read(&request.build_receipt)?)
        .map_err(|_| anyhow!("invalid build receipt"))?;
    super::promote(
        &request.foundry_state,
        &request.local_state,
        &request.component,
        &request.release_key,
        &build,
        &request.expected_manifest_hash,
        &request.promotion_key,
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_unknown_and_secret_fields_without_echo() {
        let t = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(t.path(), br#"{"private-secret":"value"}"#).unwrap();
        let e = run(t.path()).unwrap_err().to_string();
        assert_eq!(e, "invalid promotion request");
    }
    #[test]
    fn resolves_relative_receipt_before_validating_request_identity() {
        let root = tempfile::tempdir().unwrap();
        let build = root.path().join("build.json");
        std::fs::write(&build, "{}").unwrap();
        let path = root.path().join("request.json");
        for receipt in [PathBuf::from("build.json"), build] {
            let value = serde_json::json!({"foundry_state":"foundry","local_state":"local","component":"signals","release_key":"release-1","build_receipt":receipt,"expected_manifest_hash":"invalid","promotion_key":"promotion-1"});
            std::fs::write(&path, value.to_string()).unwrap();
            assert_eq!(
                run(&path).unwrap_err().to_string(),
                "invalid promotion key or manifest hash"
            );
        }
    }
    #[test]
    fn bounds_file_inputs_and_redacts_invalid_receipt() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("large");
        std::fs::write(&path, vec![b'x'; 4 * 1024 * 1024 + 1]).unwrap();
        assert_eq!(
            read(&path).unwrap_err().to_string(),
            "promotion input exceeds limit"
        );
        assert!(read(&root.path().join("missing")).is_err());
    }
}
