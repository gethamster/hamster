//! Install the established publication policy for canonical starter projects.
use super::{PreparedInstall, archive};
use anyhow::{Result, ensure};
use serde_json::Value;
use std::fs;

pub(super) fn configure(p: &PreparedInstall) -> Result<()> {
    let path = p.options.state.join("config/preview-pipeline.json");
    let current: Value = serde_json::from_slice(&fs::read(&path)?)?;
    ensure!(
        current["scope"] == p.options.scope,
        "preview policy scope mismatch"
    );
    if current["projects"]
        .as_array()
        .is_some_and(|projects| projects.is_empty())
    {
        archive::private_write(
            &path,
            &serde_json::to_vec_pretty(&defaults(&p.options.scope)?)?,
        )?;
    }
    Ok(())
}
fn defaults(scope: &str) -> Result<Value> {
    let policies: Value = serde_json::from_str(include_str!(
        "../../../../delivery/config/installer-preview.json"
    ))?;
    policies
        .get(scope)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("unknown preview scope"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn empty_policy_is_initialized_and_existing_policy_is_preserved() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("config")).unwrap();
        let path = dir.path().join("config/preview-pipeline.json");
        fs::write(&path, br#"{"scope":"local","projects":[]}"#).unwrap();
        let p = PreparedInstall {
            options: super::super::InstallOptions {
                scope: "local".into(),
                state: dir.path().into(),
                source: super::super::ReleaseSource::Directory(dir.path().into()),
                port_offset: 0,
                config: None,
            },
            manifest: serde_json::json!({}),
            release_root: dir.path().into(),
            studio_root: dir.path().into(),
            agent_root: dir.path().into(),
            resources_root: dir.path().into(),
        };
        configure(&p).unwrap();
        let configured = fs::read(&path).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&configured).unwrap(),
            defaults("local").unwrap()
        );
        configure(&p).unwrap();
        assert_eq!(fs::read(&path).unwrap(), configured);
        fs::write(&path, br#"{"scope":"foundry","projects":[]}"#).unwrap();
        assert!(configure(&p).is_err());
    }
    #[test]
    fn local_policy_uses_canonical_identity_and_pinned_inputs() {
        let policy = defaults("local").unwrap();
        let projects = policy["projects"].as_array().unwrap();
        assert_eq!(projects.len(), 3);
        assert_eq!(
            projects[0]["project_id"],
            "4799c098-902d-5c45-b4b2-c92b1e283c8d"
        );
        assert!(projects.iter().all(|p| p["enabled"] == true
            && p["builder_image"].as_str().unwrap().contains("@sha256:")
            && p["runtime_image"].as_str().unwrap().contains("@sha256:")));
        let foundry = defaults("foundry").unwrap();
        assert_eq!(foundry["projects"][0]["component"], "signals");
        assert_eq!(
            foundry["projects"][0]["project_id"],
            "cf138992-6bec-59f7-bbe8-8218a9ed3312"
        );
        assert!(defaults("other").is_err());
    }
}
