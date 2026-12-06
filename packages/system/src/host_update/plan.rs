//! Pure update selection, catalog binding and compatibility admission.
use super::{
    model::{ArtifactKind, ReleaseManifest, hex, identifier},
    state::{Applied, Selection},
};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Services of the dropped Discovery/Run composition (Runs, Horde, its bridge and the
/// Adam conversation host that drove them). A complete signed release may omit them
/// without an operator retirement; any other removed service still requires one.
pub(super) const DROPPED_SERVICES: [&str; 5] =
    ["bridge", "discovery", "horde", "horde-setup", "runs"];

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
    pub retired: BTreeSet<String>,
    pub catalog: Value,
    pub no_change: bool,
    /// The authored Agent owner this update replaces in place, when it changes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_migration: Option<OwnerMigration>,
}
/// An in-place replacement of the authored Agent owner. The host stops the previous
/// owner, renders the new revision into Studio's and the Agent's routes, and starts it;
/// Studio moves conversations to the new owner, and the update journal rolls the whole
/// transition back if the new owner does not become ready.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct OwnerMigration {
    pub from: String,
    pub to: String,
}

pub fn validate_catalog(catalog: &Value, release: &ReleaseManifest) -> Result<()> {
    ensure!(
        catalog["completeSystem"] == true,
        "updates require a complete native System catalog"
    );
    let (os, architecture) = super::model::platform_parts(&release.platform)?;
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
            item["platform"]["os"] == os
                && item["platform"]["architecture"]
                    .as_str()
                    .is_some_and(|actual| {
                        actual == architecture
                            || (architecture == "x86_64" && actual == "amd64")
                            || (architecture == "arm64" && actual == "aarch64")
                    }),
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
/// The one-time sandbox key migration cannot be undone by selecting an older catalog.
/// Keep its signed initializer as the compatibility witness for the retained key format.
pub(super) fn admit_sandbox_key_migration(current: &Value, next: &Value) -> Result<()> {
    let migrates_keys = |catalog: &Value| {
        catalog["initialise"]
            .as_array()
            .is_some_and(|initializers| {
                initializers.iter().any(|item| {
                    item["service"] == "sandbox-owner"
                        && item["artifact"] == "system-helper"
                        && item["executable"] == "bin/system"
                        && item["arguments"].as_array().is_some_and(|args| {
                            args.len() >= 2 && args[0] == "sandbox" && args[1] == "migrate-keys"
                        })
                })
            })
    };
    ensure!(
        !migrates_keys(current) || migrates_keys(next),
        "sandbox key migration forbids selecting a pre-migration catalog; current release retained"
    );
    Ok(())
}
fn artifact_sha<'a>(catalog: &'a Value, id: &str) -> Option<&'a str> {
    catalog["profile"]["artifacts"][id]["sha256"].as_str()
}
fn authored_source(catalog: &Value) -> Option<&str> {
    let agent = &catalog["applications"]["manifest"]["applications"]["agent"];
    let mut sources = agent
        .as_object()?
        .values()
        .filter_map(|scope| scope["sourceRevision"].as_str());
    let source = sources.next()?;
    sources.all(|other| other == source).then_some(source)
}
fn owner(catalog: &Value) -> Option<&str> {
    catalog["authored_owner_revision"]
        .as_str()
        .or_else(|| authored_source(catalog))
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
    build_with_retirement(
        release,
        next,
        selection,
        installed,
        request,
        &BTreeSet::new(),
    )
}

pub(super) fn build_with_retirement(
    release: &ReleaseManifest,
    next: &Value,
    selection: &Selection,
    installed: &Value,
    request: &Request,
    retired: &BTreeSet<String>,
) -> Result<Plan> {
    release.validate()?;
    validate_catalog(next, release)?;
    let baseline = selection.current.as_ref().map_or(installed, |a| &a.catalog);
    admit_sandbox_key_migration(baseline, next)?;
    admit_sandbox_key_migration(installed, next)?;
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
    let owner_migration = admit_owner(
        next,
        release.compatibility.authored_owner_revision.as_deref(),
        selection.current.as_ref(),
        installed,
        &selected,
    )?;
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
        admit_requirements(
            release,
            selection.current.as_ref(),
            installed,
            owner_migration.as_ref(),
        )?;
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
    let scope = if selection.current.is_none() {
        ChangeScope::Initial
    } else if request.artifact.is_none() {
        ChangeScope::Complete
    } else {
        ChangeScope::Selected
    };
    let retired = if retired.is_empty() && scope == ChangeScope::Complete {
        dropped_services(baseline, next)
    } else {
        retired.clone()
    };
    let mut affected = affected_services(baseline, next, &changed, &selected, scope, &retired)?;
    restart_owner_routes(&mut affected, next, owner_migration.as_ref());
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
    let no_change = changed.is_empty() && affected.is_empty() && retired.is_empty();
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
        retired,
        catalog: merged,
        no_change,
        owner_migration,
    })
}
/// The removed services when every one of them belongs to the dropped composition.
fn dropped_services(baseline: &Value, next: &Value) -> BTreeSet<String> {
    let removed: BTreeSet<String> = baseline["profile"]["services"]
        .as_object()
        .into_iter()
        .flat_map(|services| services.keys())
        .filter(|name| next["profile"]["services"].get(name.as_str()).is_none())
        .cloned()
        .collect();
    if removed
        .iter()
        .all(|name| DROPPED_SERVICES.contains(&name.as_str()))
    {
        removed
    } else {
        BTreeSet::new()
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum ChangeScope {
    Initial,
    Selected,
    Complete,
}

/// Admit the authored Agent owner `next` would run. An unchanged owner needs nothing.
/// A changed one is an owner migration, admitted only when the Agent itself is selected,
/// both owners are known and unambiguous, and the signed release names the new owner:
/// omitted compatibility metadata never authorizes a replacement.
fn admit_owner(
    next: &Value,
    signed_owner: Option<&str>,
    current: Option<&Applied>,
    installed: &Value,
    selected: &BTreeSet<String>,
) -> Result<Option<OwnerMigration>> {
    if !selected.contains("agent") {
        return Ok(None);
    }
    ensure!(
        next["applications"]["manifest"]["applications"]["agent"].is_null()
            || authored_source(next).is_some(),
        "authored agent scope is missing or ambiguous; explicit migration required"
    );
    let retained = authored_source(installed)
        .or_else(|| current.and_then(|state| state.authored_owner_revision.as_deref()))
        .or_else(|| owner(installed));
    let proposed = authored_source(next);
    if proposed == retained {
        return Ok(None);
    }
    match (retained, proposed) {
        (Some(from), Some(to)) if signed_owner == Some(to) => Ok(Some(OwnerMigration {
            from: from.to_owned(),
            to: to.to_owned(),
        })),
        _ => anyhow::bail!(
            "authored agent owner changes require an explicit migration; omitted compatibility metadata cannot authorize replacement"
        ),
    }
}
fn admit_requirements(
    release: &ReleaseManifest,
    current: Option<&Applied>,
    installed: &Value,
    owner_migration: Option<&OwnerMigration>,
) -> Result<()> {
    let observed = current.map_or_else(|| schemas(installed), |state| state.store_schemas.clone());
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
        let actual = current
            .and_then(|state| state.authored_owner_revision.as_deref())
            .or_else(|| owner(installed));
        ensure!(
            actual == Some(expected)
                || owner_migration.is_some_and(|migration| migration.to == *expected),
            "authored agent owner migration is required"
        );
    }
    Ok(())
}
/// Derive restart scope only; admission and signed provenance stay outside this helper.
fn affected_services(
    baseline: &Value,
    next: &Value,
    changed: &BTreeSet<String>,
    selected: &BTreeSet<String>,
    scope: ChangeScope,
    retired: &BTreeSet<String>,
) -> Result<BTreeSet<String>> {
    let services = next["profile"]["services"]
        .as_object()
        .context("native services missing")?;
    if scope != ChangeScope::Initial {
        ensure!(
            baseline["profile"]["services"]
                .as_object()
                .is_some_and(|old| old
                    .keys()
                    .filter(|name| !services.contains_key(*name))
                    .cloned()
                    .collect::<BTreeSet<_>>()
                    == *retired),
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
        let configuration_changed = scope != ChangeScope::Initial
            && (scope == ChangeScope::Complete || selected_service)
            && (service != &baseline["profile"]["services"][name]
                || next["readiness"][name] != baseline["readiness"][name]);
        if direct || dependency || application_changed || configuration_changed {
            affected.insert(name.clone());
        }
    }
    if scope == ChangeScope::Complete
        && ["files", "initialise", "order"]
            .iter()
            .any(|key| next[*key] != baseline[*key])
    {
        affected.extend(services.keys().cloned());
    }
    Ok(affected)
}
/// Derive an explicit reverse transition without changing the stored generation floor.
/// The caller separately verifies the current release permits backward-compatible rollback.
pub(super) fn rollback_services(
    current: &Applied,
    previous: &Applied,
    target: &ReleaseManifest,
    installed: &Value,
) -> Result<Vec<String>> {
    target.validate()?;
    validate_catalog(&previous.catalog, target)?;
    admit_sandbox_key_migration(&current.catalog, &previous.catalog)?;
    admit_sandbox_key_migration(installed, &previous.catalog)?;
    ensure!(
        installed["profile"]["artifacts"] == current.catalog["profile"]["artifacts"],
        "actual native catalog differs from committed selection; explicit recovery required"
    );
    let selected = target.artifacts.keys().cloned().collect();
    let owner_migration = admit_owner(
        &previous.catalog,
        target.compatibility.authored_owner_revision.as_deref(),
        Some(current),
        installed,
        &selected,
    )?;
    admit_requirements(target, Some(current), installed, owner_migration.as_ref())?;
    let changed = current
        .artifacts
        .keys()
        .chain(previous.artifacts.keys())
        .filter(|id| artifact_sha(&current.catalog, id) != artifact_sha(&previous.catalog, id))
        .cloned()
        .collect();
    let mut affected = affected_services(
        &current.catalog,
        &previous.catalog,
        &changed,
        &selected,
        ChangeScope::Complete,
        &BTreeSet::new(),
    )?;
    restart_owner_routes(&mut affected, &previous.catalog, owner_migration.as_ref());
    Ok(affected.into_iter().collect())
}
/// An owner migration rewrites the organization route in Studio's configuration as well as
/// the Agent's, so Studio restarts with it even when the release leaves Studio unchanged.
/// Without it, an Agent-only release with a new owner changed an unselected Studio, and the
/// update was refused and rolled back.
fn restart_owner_routes(
    affected: &mut BTreeSet<String>,
    next: &Value,
    owner_migration: Option<&OwnerMigration>,
) {
    if owner_migration.is_some() && next["profile"]["services"].get("studio").is_some() {
        affected.insert("studio".into());
    }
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
mod tests;
