//! Compose only independently signed, compatible component pins.
use super::{model::SchemaRange, plan::validate_catalog, stage::Resolved};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
fn mentions(value: &Value, id: &str) -> bool {
    match value {
        Value::String(s) => s.contains(&format!("{{artifact:{id}}}")),
        Value::Array(a) => a.iter().any(|v| mentions(v, id)),
        Value::Object(o) => o.values().any(|v| mentions(v, id)),
        _ => false,
    }
}
pub fn compose(mut base: Resolved, pins: &BTreeMap<String, Resolved>) -> Result<Resolved> {
    let mut changed = false;
    for (id, pinned) in pins {
        validate_catalog(&pinned.catalog, &pinned.release)?;
        ensure!(
            base.release.platform == pinned.release.platform,
            "pinned release has a different native platform"
        );
        let artifact = pinned
            .release
            .artifacts
            .get(id)
            .context("pinned release omits selected artifact")?;
        ensure!(
            base.release.artifacts.contains_key(id),
            "pin is not part of this catalog"
        );
        if base.release.artifacts[id] == *artifact {
            continue;
        }
        changed = true;
        ensure!(
            base.catalog["files"] == pinned.catalog["files"]
                && base.catalog["initialise"] == pinned.catalog["initialise"],
            "pinned release requires incompatible global configuration"
        );
        ensure!(
            base.catalog["order"] == pinned.catalog["order"],
            "pinned release changes native dependency order"
        );
        base.release.compatibility.backward_compatible &=
            pinned.release.compatibility.backward_compatible;
        if let Some(owner) = &pinned.release.compatibility.authored_owner_revision {
            ensure!(
                base.release
                    .compatibility
                    .authored_owner_revision
                    .as_ref()
                    .is_none_or(|o| o == owner),
                "pinned release has a different authored owner"
            );
            base.release.compatibility.authored_owner_revision = Some(owner.clone());
        }
        for (name, range) in &pinned.release.compatibility.store_schema_ranges {
            let compatible = base
                .release
                .compatibility
                .store_schema_ranges
                .get(name)
                .map_or_else(
                    || range.clone(),
                    |old| SchemaRange {
                        min: old.min.max(range.min),
                        max: old.max.min(range.max),
                    },
                );
            ensure!(
                compatible.min <= compatible.max,
                "pinned schema ranges do not intersect"
            );
            base.release
                .compatibility
                .store_schema_ranges
                .insert(name.clone(), compatible);
        }
        let services = base.catalog["profile"]["services"]
            .as_object()
            .context("service map missing")?
            .clone();
        for (name, service) in services {
            if service["artifact"] == *id
                || (base.release.artifacts[id].sha256 != artifact.sha256 && mentions(&service, id))
            {
                let old = pinned.catalog["profile"]["services"]
                    .get(&name)
                    .context("pinned release omits a dependent service")?;
                base.catalog["profile"]["services"][&name] = old.clone();
                if let Some(ready) = pinned.catalog["readiness"].get(&name) {
                    base.catalog["readiness"][&name] = ready.clone();
                } else if let Some(readiness) = base.catalog["readiness"].as_object_mut() {
                    readiness.remove(&name);
                }
            }
        }
        super::plan::merge_application(&mut base.catalog, &pinned.catalog, id);
        base.catalog["profile"]["artifacts"][id] =
            pinned.catalog["profile"]["artifacts"][id].clone();
        base.release.artifacts.insert(id.clone(), artifact.clone());
    }
    if changed {
        super::plan::refresh_assets(&mut base.catalog)?;
    }
    let bytes = serde_json::to_vec(&base.catalog)?;
    // A composed catalog is locally derived from signed inputs, never advertised as a signed channel object.
    if changed {
        base.release.catalog.sha256 = format!("{:x}", Sha256::digest(&bytes));
        base.release.catalog.bytes = bytes.len() as u64;
    }
    validate_catalog(&base.catalog, &base.release)?;
    Ok(base)
}
pub fn immutable_manifest(release: &str, configured: &str) -> Result<String> {
    ensure!(
        super::model::identifier(release),
        "invalid pinned release identity"
    );
    let (bucket, _) = super::model::object_uri(configured)?;
    Ok(format!("gs://{bucket}/releases/{release}/manifest.json"))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn immutable_pin_paths_cannot_escape() {
        assert_eq!(
            immutable_manifest("r1", "gs://system-test-artifacts/channels/stable.json")
                .expect("uri"),
            "gs://system-test-artifacts/releases/r1/manifest.json"
        );
        for invalid in ["../x", "a/b", "", "r?x"] {
            assert!(
                immutable_manifest(invalid, "gs://system-test-artifacts/channels/stable.json")
                    .is_err()
            );
        }
    }
}
