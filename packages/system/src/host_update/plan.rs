//! Pure update selection, catalog binding and compatibility admission.
use super::{
    model::{ArtifactKind, ReleaseManifest, hex, identifier},
    state::{Applied, Selection},
};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Default)]
pub struct Request {
    pub artifact: Option<(String, ArtifactKind)>,
}
#[derive(Clone, Debug, Serialize)]
pub struct Plan {
    pub release_id: String,
    pub selected: Vec<String>,
    pub catalog_sha256: String,
    pub artifacts: Vec<String>,
    pub services: Vec<String>,
    pub catalog: Value,
    pub no_change: bool,
}

pub fn validate_catalog(catalog: &Value, release: &ReleaseManifest) -> Result<()> {
    ensure!(
        catalog["completeSystem"] == true,
        "updates require a complete native System catalog"
    );
    let artifacts = catalog["profile"]["artifacts"]
        .as_object()
        .context("native catalog artifacts missing")?;
    ensure!(
        artifacts.len() == release.artifacts.len(),
        "signed and native artifact sets differ"
    );
    let mut archives = BTreeSet::new();
    for (id, pin) in &release.artifacts {
        let item = artifacts
            .get(id)
            .context("signed artifact omitted by native catalog")?;
        let archive = item["archive"]
            .as_str()
            .context("native archive filename missing")?;
        crate::native_profile::paths::relative(archive)?;
        ensure!(
            archives.insert(archive),
            "native archive filenames must be unique"
        );
        ensure!(
            item["sha256"] == pin.sha256
                && item["bytes"].as_u64() == Some(pin.bytes)
                && item["sourceCommit"] == pin.source_commit,
            "signed and native artifact identities differ"
        );
        ensure!(
            item["platform"]["os"] == "linux"
                && [Some("x86_64"), Some("amd64")]
                    .contains(&item["platform"]["architecture"].as_str()),
            "native catalog platform mismatch"
        );
    }
    let services = catalog["profile"]["services"]
        .as_object()
        .context("native catalog services missing")?;
    ensure!(
        !services.is_empty() && services.len() <= 64,
        "invalid native service count"
    );
    for (id, service) in services {
        ensure!(
            identifier(id)
                && service["artifact"]
                    .as_str()
                    .is_some_and(|a| artifacts.contains_key(a)),
            "service references an unsigned artifact"
        );
    }
    Ok(())
}
fn artifact_sha<'a>(catalog: &'a Value, id: &str) -> Option<&'a str> {
    catalog["profile"]["artifacts"][id]["sha256"].as_str()
}
fn authored_source(catalog: &Value) -> Option<&str> {
    catalog["applications"]["manifest"]["applications"]["agent"]["local"]["sourceRevision"].as_str()
}
fn owner(catalog: &Value) -> Option<&str> {
    catalog["authored_owner_revision"].as_str().or_else(|| {
        catalog["applications"]["manifest"]["applications"]["agent"]["local"]["sourceRevision"]
            .as_str()
    })
}
fn schemas(catalog: &Value) -> BTreeMap<String, u64> {
    catalog["store_schemas"]
        .as_object()
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_u64().map(|n| (k.clone(), n)))
                .collect()
        })
        .unwrap_or_default()
}
fn reference(value: &Value, id: &str, sha: Option<&str>) -> bool {
    match value {
        Value::String(s) => {
            s.contains(&format!("{{artifact:{id}}}")) || sha.is_some_and(|sha| s.contains(sha))
        }
        Value::Array(a) => a.iter().any(|v| reference(v, id, sha)),
        Value::Object(o) => o.values().any(|v| reference(v, id, sha)),
        _ => false,
    }
}
pub fn build(
    release: &ReleaseManifest,
    next: &Value,
    selection: &Selection,
    installed: &Value,
    request: &Request,
) -> Result<Plan> {
    release.validate()?;
    validate_catalog(next, release)?;
    let baseline = selection.current.as_ref().map_or(installed, |a| &a.catalog);
    let selected: BTreeSet<String> = if let Some((id, kind)) = &request.artifact {
        let pin = release
            .artifacts
            .get(id)
            .context("selected artifact is not in this release")?;
        ensure!(&pin.kind == kind, "selected artifact has a different kind");
        BTreeSet::from([id.clone()])
    } else {
        release.artifacts.keys().cloned().collect()
    };
    if selected.contains("agent") {
        let retained = authored_source(installed)
            .or_else(|| {
                selection
                    .current
                    .as_ref()
                    .and_then(|state| state.authored_owner_revision.as_deref())
            })
            .or_else(|| owner(installed));
        ensure!(
            authored_source(next) == retained,
            "authored agent owner changes require an explicit migration; omitted compatibility metadata cannot authorize replacement"
        );
    }
    let changed: BTreeSet<String> = selected
        .iter()
        .filter(|id| artifact_sha(baseline, id) != Some(release.artifacts[*id].sha256.as_str()))
        .cloned()
        .collect();
    let highest = selection
        .highest_generation
        .max(selection.current.as_ref().map_or(0, |c| c.generation));
    ensure!(
        release.generation >= highest,
        "automatic release generation cannot go backwards"
    );
    let configuration_changed = selection.current.is_some()
        && if request.artifact.is_none() {
            [
                "profile",
                "files",
                "initialise",
                "applications",
                "readiness",
                "order",
            ]
            .iter()
            .any(|key| next[*key] != baseline[*key])
        } else {
            selected
                .iter()
                .any(|id| application_changed(next, baseline, id))
                || next["profile"]["services"]
                    .as_object()
                    .is_some_and(|services| {
                        services.iter().any(|(name, service)| {
                            service["artifact"]
                                .as_str()
                                .is_some_and(|id| selected.contains(id))
                                && (service != &baseline["profile"]["services"][name]
                                    || next["readiness"][name] != baseline["readiness"][name])
                        })
                    })
        };
    if !changed.is_empty() || configuration_changed {
        ensure!(
            release.compatibility.backward_compatible,
            "release requires an explicit incompatible migration"
        );
        let observed = selection
            .current
            .as_ref()
            .map_or_else(|| schemas(installed), |a| a.store_schemas.clone());
        for (name, range) in &release.compatibility.store_schema_ranges {
            let actual = observed
                .get(name)
                .context("current store schema is unverified; migration held")?;
            ensure!(
                *actual >= range.min && *actual <= range.max,
                "current store schema is incompatible"
            );
        }
        if let Some(expected) = &release.compatibility.authored_owner_revision {
            let actual = selection
                .current
                .as_ref()
                .and_then(|a| a.authored_owner_revision.as_deref())
                .or_else(|| owner(installed));
            ensure!(
                actual == Some(expected),
                "authored agent owner migration is required"
            );
        }
    }
    if request.artifact.is_some() {
        ensure!(
            next["files"] == baseline["files"]
                && next["initialise"] == baseline["initialise"]
                && next["order"] == baseline["order"],
            "targeted update requires compatible global native configuration"
        );
    }
    let mut merged = next.clone();
    if request.artifact.is_some() {
        for id in release
            .artifacts
            .keys()
            .filter(|id| !selected.contains(*id))
        {
            merged["profile"]["artifacts"][id] = baseline["profile"]["artifacts"][id].clone();
            merge_application(&mut merged, baseline, id);
        }
    }
    let services = next["profile"]["services"]
        .as_object()
        .context("native services missing")?;
    if selection.current.is_some() {
        ensure!(
            baseline["profile"]["services"]
                .as_object()
                .is_some_and(|old| old.keys().all(|name| services.contains_key(name))),
            "automatic updates cannot silently remove catalog services"
        );
    }
    let mut affected = BTreeSet::new();
    for (name, service) in services {
        let direct = service["artifact"]
            .as_str()
            .is_some_and(|id| changed.contains(id));
        let dependency = changed
            .iter()
            .any(|id| reference(service, id, artifact_sha(baseline, id)));
        let selected_service = service["artifact"]
            .as_str()
            .is_some_and(|id| selected.contains(id));
        let application_changed = service["artifact"]
            .as_str()
            .is_some_and(|id| selected.contains(id) && application_changed(next, baseline, id));
        let command_changed = selection.current.is_some()
            && (request.artifact.is_none() || selected_service)
            && service != &baseline["profile"]["services"][name];
        let readiness_changed = selection.current.is_some()
            && (request.artifact.is_none() || selected_service)
            && next["readiness"][name] != baseline["readiness"][name];
        if direct || dependency || command_changed || application_changed || readiness_changed {
            affected.insert(name.clone());
            merged["profile"]["services"][name] = service.clone();
        }
    }
    if selection.current.is_some()
        && request.artifact.is_none()
        && (["files", "initialise", "order"]
            .iter()
            .any(|key| next[*key] != baseline[*key]))
    {
        affected.extend(services.keys().cloned());
    }
    if request.artifact.is_some() {
        for name in services.keys().filter(|name| !affected.contains(*name)) {
            merged["profile"]["services"][name] = baseline["profile"]["services"][name].clone();
            if let Some(readiness) = baseline["readiness"].get(name) {
                merged["readiness"][name] = readiness.clone();
            } else if let Some(readiness) = merged["readiness"].as_object_mut() {
                readiness.remove(name);
            }
        }
        refresh_assets(&mut merged)?;
    }
    // Artifact bindings of untouched services remain those of the actual installed catalog.
    if request.artifact.is_some() {
        ensure!(
            merged["profile"]["artifacts"].as_object().is_some(),
            "installed native catalog is missing"
        );
    }
    let no_change = changed.is_empty() && affected.is_empty();
    let catalog_sha256 = if request.artifact.is_some() {
        use sha2::{Digest, Sha256};
        format!("{:x}", Sha256::digest(serde_json::to_vec(&merged)?))
    } else {
        release.catalog.sha256.clone()
    };
    Ok(Plan {
        release_id: release.release_id.clone(),
        selected: selected.into_iter().collect(),
        catalog_sha256,
        artifacts: changed.into_iter().collect(),
        services: affected.into_iter().collect(),
        catalog: merged,
        no_change,
    })
}
fn application_changed(next: &Value, baseline: &Value, id: &str) -> bool {
    ["studio", "agent"].contains(&id)
        && (["Artifact", "Path"].iter().any(|suffix| {
            let key = format!("{id}{suffix}");
            next["applications"][&key] != baseline["applications"][&key]
        }) || next["applications"]["manifest"]["applications"][id]
            != baseline["applications"]["manifest"]["applications"][id])
}
pub(super) fn merge_application(merged: &mut Value, next: &Value, id: &str) {
    if !["studio", "agent"].contains(&id) {
        return;
    }
    for suffix in ["Artifact", "Path"] {
        let key = format!("{id}{suffix}");
        if let Some(value) = next["applications"].get(&key) {
            merged["applications"][&key] = value.clone();
        }
    }
    if let Some(value) = next["applications"]["manifest"]["applications"].get(id) {
        merged["applications"]["manifest"]["applications"][id] = value.clone();
    }
}
pub(super) fn refresh_assets(catalog: &mut Value) -> Result<()> {
    if catalog["applications"]["manifest"].is_null() {
        return Ok(());
    }
    let mut assets = serde_json::Map::new();
    for artifact in catalog["profile"]["artifacts"]
        .as_object()
        .context("native artifact map missing")?
        .values()
    {
        let name = artifact["archive"]
            .as_str()
            .context("artifact archive missing")?;
        assets.insert(
            name.into(),
            serde_json::json!({"sha256":artifact["sha256"],"bytes":artifact["bytes"]}),
        );
    }
    catalog["applications"]["manifest"]["assets"] = Value::Object(assets);
    Ok(())
}
pub fn applied(
    release: &ReleaseManifest,
    plan: &Plan,
    current: &Option<Applied>,
    installed: &Value,
) -> Applied {
    let mut out = Applied::from_release(release, plan.catalog.clone());
    out.catalog_sha256 = plan.catalog_sha256.clone();
    if let Some(previous) = current {
        for (id, pin) in &mut out.artifacts {
            if !plan.selected.contains(id)
                && let Some(old) = previous.artifacts.get(id)
            {
                *pin = old.clone();
            }
        }
        out.store_schemas = previous.store_schemas.clone();
    } else {
        out.store_schemas = schemas(installed);
    }
    if out.authored_owner_revision.is_none() {
        out.authored_owner_revision = owner(installed).map(str::to_owned);
    }
    out
}
pub fn validate_selection(selection: &Selection) -> Result<()> {
    ensure!(
        selection.schema_version == 1
            && selection
                .pins
                .iter()
                .all(|(id, r)| identifier(id) && identifier(r)),
        "invalid private update selection"
    );
    for state in [&selection.current, &selection.previous]
        .into_iter()
        .flatten()
    {
        ensure!(
            state.schema_version == 1
                && identifier(&state.release_id)
                && hex(&state.catalog_sha256, 64),
            "invalid applied update identity"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn release() -> (ReleaseManifest, Value, Value) {
        let catalog = json!({"completeSystem":true,"profile":{"artifacts":{"studio":{"archive":"studio.tar.gz","sha256":"b".repeat(64),"bytes":3,"sourceCommit":"c".repeat(40),"platform":{"os":"linux","architecture":"x86_64"}},"postgresql":{"archive":"pg.tar.gz","sha256":"d".repeat(64),"bytes":4,"sourceCommit":"e".repeat(40),"platform":{"os":"linux","architecture":"x86_64"}}},"services":{"studio":{"artifact":"studio","arguments":[]},"postgres":{"artifact":"postgresql","arguments":[]}}},"files":[],"initialise":[]});
        let manifest=serde_json::from_value(json!({"schema_version":1,"generation":2,"release_id":"r2","system_version":"0.1.12","platform":"linux-x86_64","catalog":{"uri":"gs://oss-foundry-system-artifacts/r2/catalog.json","sha256":"a".repeat(64),"bytes":12},"artifacts":{"studio":{"kind":"application","version":"2","uri":"gs://oss-foundry-system-artifacts/r2/studio.tar.gz","sha256":"b".repeat(64),"bytes":3,"source_commit":"c".repeat(40)},"postgresql":{"kind":"dependency","version":"17.11","uri":"gs://oss-foundry-system-artifacts/r2/pg.tar.gz","sha256":"d".repeat(64),"bytes":4,"source_commit":"e".repeat(40)}},"compatibility":{"host_protocol_min":1,"host_protocol_max":1,"backward_compatible":true,"store_schema_ranges":{}}})).expect("manifest");
        let mut old = catalog.clone();
        old["profile"]["artifacts"]["studio"]["sha256"] = "f".repeat(64).into();
        (manifest, catalog, old)
    }
    #[test]
    fn targeted_update_preserves_dependencies_and_restarts_affected_service() {
        let (r, c, old) = release();
        let p = build(
            &r,
            &c,
            &Selection {
                schema_version: 1,
                ..Selection::default()
            },
            &old,
            &Request {
                artifact: Some(("studio".into(), ArtifactKind::Application)),
            },
        )
        .expect("plan");
        assert_eq!(p.services, vec!["studio"]);
        assert_eq!(p.artifacts, vec!["studio"]);
        assert_eq!(
            p.catalog["profile"]["artifacts"]["postgresql"],
            old["profile"]["artifacts"]["postgresql"]
        );
    }
    #[test]
    fn rejects_unsigned_catalog_identity_and_incompatible_migration() {
        let (mut r, mut c, old) = release();
        c["profile"]["artifacts"]["studio"]["sha256"] = "0".repeat(64).into();
        assert!(
            build(
                &r,
                &c,
                &Selection {
                    schema_version: 1,
                    ..Selection::default()
                },
                &old,
                &Request::default()
            )
            .is_err()
        );
        let (_, c, old) = release();
        r.compatibility.backward_compatible = false;
        assert!(
            build(
                &r,
                &c,
                &Selection {
                    schema_version: 1,
                    ..Selection::default()
                },
                &old,
                &Request::default()
            )
            .is_err()
        );
    }
    #[test]
    fn unknown_schema_and_owner_hold_before_services_are_touched() {
        let (mut r, c, old) = release();
        r.compatibility.store_schema_ranges.insert(
            "horde".into(),
            super::super::model::SchemaRange { min: 2, max: 11 },
        );
        assert!(
            build(
                &r,
                &c,
                &Selection {
                    schema_version: 1,
                    ..Selection::default()
                },
                &old,
                &Request::default()
            )
            .is_err()
        );
        r.compatibility.store_schema_ranges.clear();
        r.compatibility.authored_owner_revision = Some("new-owner".into());
        assert!(
            build(
                &r,
                &c,
                &Selection {
                    schema_version: 1,
                    ..Selection::default()
                },
                &old,
                &Request::default()
            )
            .is_err()
        );
    }
    #[test]
    fn same_artifacts_are_noop_even_when_schema_is_not_yet_observed() {
        let (mut r, c, _) = release();
        r.compatibility.store_schema_ranges.insert(
            "horde".into(),
            super::super::model::SchemaRange { min: 2, max: 11 },
        );
        let p = build(
            &r,
            &c,
            &Selection {
                schema_version: 1,
                ..Selection::default()
            },
            &c,
            &Request::default(),
        )
        .expect("noop");
        assert!(p.no_change);
    }
    #[test]
    fn targeted_application_paths_and_manifests_preserve_other_application() {
        let (mut release, mut next, mut old) = release();
        let mut agent = release.artifacts["studio"].clone();
        agent.uri = "gs://oss-foundry-system-artifacts/r2/agent.tgz".into();
        release.artifacts.insert("agent".into(), agent);
        next["profile"]["artifacts"]["agent"] = next["profile"]["artifacts"]["studio"].clone();
        next["profile"]["artifacts"]["agent"]["archive"] = "agent.tgz".into();
        next["profile"]["services"]["agent"] = json!({"artifact":"agent","arguments":[]});
        old["profile"]["artifacts"]["agent"] = next["profile"]["artifacts"]["agent"].clone();
        old["profile"]["artifacts"]["agent"]["sha256"] = "e".repeat(64).into();
        old["profile"]["services"]["agent"] = next["profile"]["services"]["agent"].clone();
        next["applications"] = json!({"studioArtifact":"studio","studioPath":"studio/v2","agentArtifact":"agent","agentPath":"agent/v2","manifest":{"applications":{"studio":{"asset":"studio-v2"},"agent":{"local":{"sourceRevision":"owner-v2"}}}}});
        old["applications"] = json!({"studioArtifact":"studio","studioPath":"studio/v1","agentArtifact":"agent","agentPath":"agent/v1","manifest":{"applications":{"studio":{"asset":"studio-v1"},"agent":{"local":{"sourceRevision":"owner-v1"}}}}});
        let selection = Selection {
            schema_version: 1,
            ..Selection::default()
        };
        let studio = build(
            &release,
            &next,
            &selection,
            &old,
            &Request {
                artifact: Some(("studio".into(), ArtifactKind::Application)),
            },
        )
        .expect("studio");
        assert_eq!(studio.catalog["applications"]["studioPath"], "studio/v2");
        assert_eq!(studio.catalog["applications"]["agentPath"], "agent/v1");
        assert_eq!(
            studio.catalog["applications"]["manifest"]["applications"]["agent"],
            old["applications"]["manifest"]["applications"]["agent"]
        );
        next["applications"]["manifest"]["applications"]["agent"]["local"]["sourceRevision"] =
            "owner-v1".into();
        let agent = build(
            &release,
            &next,
            &selection,
            &old,
            &Request {
                artifact: Some(("agent".into(), ArtifactKind::Application)),
            },
        )
        .expect("agent");
        assert_eq!(agent.catalog["applications"]["studioPath"], "studio/v1");
        assert_eq!(agent.catalog["applications"]["agentPath"], "agent/v2");
        assert_eq!(
            agent.catalog["applications"]["manifest"]["applications"]["studio"],
            old["applications"]["manifest"]["applications"]["studio"]
        );
    }
    #[test]
    fn dependency_runtime_and_application_payload_update_independently() {
        let (mut release, mut next, mut old) = release();
        let mut node = release.artifacts["postgresql"].clone();
        node.uri = "gs://oss-foundry-system-artifacts/r2/node.tgz".into();
        node.sha256 = "c".repeat(64);
        release.artifacts.insert("node".into(), node);
        next["profile"]["artifacts"]["node"] = next["profile"]["artifacts"]["postgresql"].clone();
        next["profile"]["artifacts"]["node"]["archive"] = "node.tgz".into();
        next["profile"]["artifacts"]["node"]["sha256"] = "c".repeat(64).into();
        old["profile"]["artifacts"]["node"] = next["profile"]["artifacts"]["node"].clone();
        old["profile"]["artifacts"]["node"]["sha256"] = "e".repeat(64).into();
        for name in ["collect", "ingest"] {
            let service = json!({"artifact":"node","executable":"bin/node","arguments":[format!("{{artifact:studio}}/{name}.js")]});
            next["profile"]["services"][name] = service.clone();
            old["profile"]["services"][name] = service;
        }
        let selection = Selection {
            schema_version: 1,
            ..Selection::default()
        };
        let runtime = build(
            &release,
            &next,
            &selection,
            &old,
            &Request {
                artifact: Some(("node".into(), ArtifactKind::Dependency)),
            },
        )
        .expect("runtime");
        assert_eq!(runtime.services, vec!["collect", "ingest"]);
        let payload = build(
            &release,
            &next,
            &selection,
            &old,
            &Request {
                artifact: Some(("studio".into(), ArtifactKind::Application)),
            },
        )
        .expect("payload");
        assert_eq!(payload.services, vec!["collect", "ingest", "studio"]);
        assert_eq!(
            runtime.catalog["profile"]["artifacts"]["studio"],
            old["profile"]["artifacts"]["studio"]
        );
        assert_eq!(
            payload.catalog["profile"]["artifacts"]["node"],
            old["profile"]["artifacts"]["node"]
        );
    }
    #[test]
    fn readiness_and_order_changes_are_applied_and_service_removal_is_held() {
        let (release, catalog, _) = release();
        let mut next = catalog.clone();
        next["readiness"] = json!({"studio":{"http":"http://127.0.0.1:8080/ready"}});
        let selected = Selection {
            schema_version: 1,
            current: Some(Applied::from_release(&release, catalog.clone())),
            ..Selection::default()
        };
        let plan =
            build(&release, &next, &selected, &catalog, &Request::default()).expect("readiness");
        assert_eq!(plan.services, vec!["studio"]);
        assert!(!plan.no_change);
        let mut order = catalog.clone();
        order["order"] = json!(["postgres", "studio"]);
        assert_eq!(
            build(&release, &order, &selected, &catalog, &Request::default())
                .expect("order")
                .services,
            vec!["postgres", "studio"]
        );
        let mut removed = catalog.clone();
        removed["profile"]["services"]
            .as_object_mut()
            .expect("services")
            .remove("postgres");
        assert!(build(&release, &removed, &selected, &catalog, &Request::default()).is_err());
    }
    #[test]
    fn omitted_owner_metadata_cannot_authorize_agent_owner_migration() {
        let (mut release, mut next, mut installed) = release();
        let mut agent = release.artifacts["studio"].clone();
        agent.uri = "gs://oss-foundry-system-artifacts/r2/agent.tgz".into();
        release.artifacts.insert("agent".into(), agent);
        next["profile"]["artifacts"]["agent"] = next["profile"]["artifacts"]["studio"].clone();
        next["profile"]["artifacts"]["agent"]["archive"] = "agent.tgz".into();
        next["profile"]["services"]["agent"] = json!({"artifact":"agent","arguments":[]});
        installed["profile"]["artifacts"]["agent"] = next["profile"]["artifacts"]["agent"].clone();
        installed["profile"]["artifacts"]["agent"]["sha256"] = "e".repeat(64).into();
        installed["profile"]["services"]["agent"] = next["profile"]["services"]["agent"].clone();
        installed["applications"] = json!({"manifest":{"applications":{"agent":{"local":{"sourceRevision":"retained-owner"}}}}});
        next["applications"] =
            json!({"manifest":{"applications":{"agent":{"local":{"sourceRevision":"new-owner"}}}}});
        assert!(release.compatibility.authored_owner_revision.is_none());
        let selection = Selection {
            schema_version: 1,
            ..Selection::default()
        };
        for request in [
            Request::default(),
            Request {
                artifact: Some(("agent".into(), ArtifactKind::Application)),
            },
        ] {
            assert!(build(&release, &next, &selection, &installed, &request).is_err());
        }
        next["authored_owner_revision"] = "retained-owner".into();
        assert!(
            build(
                &release,
                &next,
                &selection,
                &installed,
                &Request {
                    artifact: Some(("agent".into(), ArtifactKind::Application))
                }
            )
            .is_err()
        );
        let studio = build(
            &release,
            &next,
            &selection,
            &installed,
            &Request {
                artifact: Some(("studio".into(), ArtifactKind::Application)),
            },
        )
        .expect("unrelated studio update");
        assert_eq!(
            studio.catalog["applications"]["manifest"]["applications"]["agent"],
            installed["applications"]["manifest"]["applications"]["agent"]
        );
    }
}
