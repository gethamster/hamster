//! Adapt the existing user-owned native runtime to the shared update transaction.
use super::{
    Catalog, Receipt, configure, native_profile, paths, read_receipt, recorded_offset, runtime,
    studio_snapshot, validate, validate_historical, write_json,
};
use crate::install::{InstallOptions, ReleaseSource};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const INPUT_FILE: &str = "native-install-input.json";
const SIGN_IN_HOLD: &str = "updates/sign-in-hold.json";
/// Studio's provider sign-in lifetime, which also bounds the hold it advertises. A copy of
/// `LIFETIME` in Studio's `providers/oauth.rs`: the updater reads only that the hold header is
/// present, not the seconds it carries.
const LONGEST_SIGN_IN_HOLD: u64 = 600;

/// When a release first and last waited for a provider sign-in pending in Studio.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SignInHold {
    catalog_sha256: String,
    since: u64,
    seen: u64,
}

fn catalog(path: &Path, historical: bool) -> Result<Catalog> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file() && metadata.len() <= 4 * 1024 * 1024,
        "invalid native update catalog"
    );
    let catalog: Catalog = serde_json::from_slice(&fs::read(path)?)?;
    if historical {
        validate_historical(&catalog)?;
    } else {
        validate(&catalog)?;
    }
    catalog.profile.validate()?;
    Ok(catalog)
}

/// Return the authoritative installed catalog without disclosing unrelated private inputs.
pub(crate) fn installed(state: &Path, scope: &str) -> Result<Value> {
    let state = paths::state(state, false)?;
    let receipt = read_receipt(&state, scope)?;
    recorded_offset(&receipt)?;
    Ok(serde_json::to_value(receipt.catalog)?)
}

/// Explain why this installation cannot take a signed catalog, before anything is
/// downloaded or stopped. `None` admits the update.
pub(crate) fn hold(state: &Path, catalog: &Value) -> Result<Option<String>> {
    let state = paths::state(state, false)?;
    let Some(arguments) = catalog["profile"]["services"]["identity"]["arguments"].as_array() else {
        return Ok(None);
    };
    let arguments = arguments
        .iter()
        .map(|argument| argument.as_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()
        .context("invalid identity launch arguments")?;
    Ok(configure::issuer_hold(
        &state,
        configure::recorded_issuer(&state).as_deref(),
        configure::issuer_template(&arguments),
    ))
}

/// Delay an update that restarts Studio while a provider sign-in is pending in it,
/// because the sign-in exists only in Studio's memory. Each wait lasts at most
/// `LONGEST_SIGN_IN_HOLD` seconds from the first hold it saw. A check without a
/// hold ends that wait, so a later sign-in gets its own. `None` admits the update.
pub(crate) fn sign_in_hold(
    state: &Path,
    scope: &str,
    catalog: &Value,
    services: &[String],
) -> Result<Option<String>> {
    if !services.iter().any(|name| name == "studio") {
        return Ok(None);
    }
    let state = paths::state(state, false)?;
    if !runtime::studio_holds_rollout(&read_receipt(&state, scope)?.catalog) {
        clear_sign_in_hold(&state)?;
        return Ok(None);
    }
    let path = paths::under(&state, SIGN_IN_HOLD)?;
    use sha2::{Digest, Sha256};
    let catalog_sha256 = format!("{:x}", Sha256::digest(serde_json::to_vec(catalog)?));
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let previous = match fs::read(&path) {
        Ok(bytes) => Some(
            serde_json::from_slice::<SignInHold>(&bytes).context("invalid sign-in hold record")?,
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    // A hold seen longer than a sign-in lifetime after the last one is a new sign-in.
    let since = match previous {
        Some(hold)
            if hold.catalog_sha256 == catalog_sha256
                && hold.since <= hold.seen
                && hold.seen <= now
                && now - hold.seen <= LONGEST_SIGN_IN_HOLD =>
        {
            hold.since
        }
        _ => now,
    };
    write_json(
        &path,
        &SignInHold {
            catalog_sha256,
            since,
            seen: now,
        },
    )?;
    let waiting = now < since + LONGEST_SIGN_IN_HOLD;
    Ok(waiting.then(|| {
        "A provider sign-in is in progress in Studio, so the update did not start. It can run when the sign-in finishes, or within 10 minutes at the latest.".into()
    }))
}

fn clear_sign_in_hold(state: &Path) -> Result<()> {
    match fs::remove_file(paths::under(state, SIGN_IN_HOLD)?) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

/// Explain why a Mac installation from before local sandbox access cannot move to
/// the current release, which its identity issuer prevents. `None` admits it.
pub(crate) fn legacy_hold(state: &Path, scope: &str) -> Result<Option<String>> {
    if !cfg!(target_os = "macos") {
        return Ok(None);
    }
    let state = paths::state(state, false)?;
    let receipt = read_receipt(&state, scope)?;
    Ok(configure::legacy_issuer_hold(
        &state,
        configure::recorded_issuer(&state).as_deref(),
        &receipt.catalog,
    ))
}

/// Return the existing native process/readiness report with the shared health field.
pub(crate) fn health(state: &Path, scope: &str) -> Result<Value> {
    let state = paths::state(state, false)?;
    let receipt = read_receipt(&state, scope)?;
    let mut report = runtime::status(&receipt.catalog, &state)?;
    report["healthy"] = report["ready"].clone();
    Ok(report)
}

/// Check a signed baseline against the actual installed artifacts before adopting updates.
pub(crate) fn validate_baseline(state: &Path, scope: &str, path: &Path) -> Result<()> {
    let state = paths::state(state, false)?;
    let receipt = read_receipt(&state, scope)?;
    recorded_offset(&receipt)?;
    let baseline = catalog(path, true)?;
    ensure!(
        receipt.catalog.profile.artifacts == baseline.profile.artifacts,
        "installed artifacts differ from the signed baseline; adoption requires the exact installed release"
    );
    ensure!(
        receipt.catalog.order == baseline.order,
        "installed service order differs from signed baseline"
    );
    ensure!(
        receipt
            .catalog
            .profile
            .services
            .keys()
            .eq(baseline.profile.services.keys()),
        "installed service set differs from signed baseline"
    );
    // On a public origin the install sets identity's `--issuer` to that origin, where the
    // signed template names the loopback issuer (configure::render). Only that one value,
    // derived from this installation's own Studio origin, may stand in for the template.
    let configured_issuer = match receipt
        .catalog
        .profile
        .services
        .get("studio")
        .and_then(|studio| studio.environment.get("STUDIO_PUBLIC_ORIGIN"))
    {
        Some(origin) => configure::public_issuer(origin)?.map(str::to_owned),
        None => None,
    };
    let raw = serde_json::to_value(&baseline.profile.services)?;
    let actual = serde_json::to_value(&receipt.catalog.profile.services)?;
    for (name, service) in raw.as_object().context("baseline services missing")? {
        for field in [
            "artifact",
            "role",
            "executable",
            "runtimeExecutable",
            "interpreter",
            "inheritEnvironment",
        ] {
            ensure!(
                service.get(field) == actual[name].get(field),
                "installed launch identity differs from signed baseline: {name}"
            );
        }
        let expected = service["arguments"]
            .as_array()
            .context("baseline arguments missing")?;
        let arguments = actual[name]["arguments"]
            .as_array()
            .context("installed arguments missing")?;
        let issuer = (name == "identity")
            .then(|| {
                expected
                    .iter()
                    .position(|argument| argument.as_str() == Some("--issuer"))
            })
            .flatten()
            .map(|flag| flag + 1);
        ensure!(
            expected.len() == arguments.len()
                && expected
                    .iter()
                    .zip(arguments)
                    .enumerate()
                    .all(|(index, (expected, actual))| {
                        expected
                            .as_str()
                            .zip(actual.as_str())
                            .is_some_and(|(expected, actual)| {
                                matches_template(expected, actual)
                                    || (Some(index) == issuer
                                        && configured_issuer.as_deref() == Some(actual))
                            })
                    }),
            "installed launch arguments differ from signed baseline: {name}"
        );
        for (key, value) in service["environment"]
            .as_object()
            .context("baseline environment missing")?
        {
            ensure!(
                value
                    .as_str()
                    .zip(actual[name]["environment"][key].as_str())
                    .is_some_and(|(expected, actual)| matches_template(expected, actual)),
                "installed launch environment differs from signed baseline: {name}"
            );
        }
    }
    for artifact in baseline.profile.artifacts.values() {
        native_profile::verify_prepared(
            &paths::under(&state, &format!("artifacts/{}", artifact.sha256))?,
            artifact,
        )?;
    }
    Ok(())
}

fn matches_template(expected: &str, actual: &str) -> bool {
    // The signed literal recipe is invariant; tenant-local generated values and
    // installation paths are deliberately permitted only at declared substitutions.
    let tokens = regex::Regex::new(r"\{(?:state|artifact:[a-z0-9_-]+|config:[A-Za-z0-9_.-]+|secret:[a-z0-9_-]+|uuid:[a-z0-9_-]+|credential:[a-z0-9_.-]+|port:[a-z0-9_/-]+)\}").expect("constant native token pattern");
    let mut pattern = String::from("\\A");
    let mut offset = 0;
    for token in tokens.find_iter(expected) {
        pattern.push_str(&regex::escape(&expected[offset..token.start()]));
        pattern.push_str("(?s:.*)");
        offset = token.end();
    }
    pattern.push_str(&regex::escape(&expected[offset..]));
    pattern.push_str("\\z");
    regex::Regex::new(&pattern).is_ok_and(|pattern| pattern.is_match(actual))
}

pub(super) fn retain_input(options: &InstallOptions, state: &Path) -> Result<()> {
    if let Some(path) = &options.config {
        use std::os::unix::fs::PermissionsExt;
        let metadata = fs::symlink_metadata(path)?;
        ensure!(
            metadata.is_file()
                && metadata.len() <= 64 * 1024
                && metadata.permissions().mode() & 0o077 == 0,
            "native input must be a private regular JSON file"
        );
        let input: Value = serde_json::from_slice(&fs::read(path)?)?;
        ensure!(
            input.is_object(),
            "native private configuration must be an object"
        );
        write_json(&paths::under(state, INPUT_FILE)?, &input)?;
    }
    Ok(())
}

fn input(state: &Path, explicit: Option<&Path>) -> Result<tempfile::NamedTempFile> {
    let source = explicit.map(Path::to_owned).or_else(|| {
        let saved = state.join(INPUT_FILE);
        saved.exists().then_some(saved)
    });
    let mut values = if let Some(path) = source {
        use std::os::unix::fs::PermissionsExt;
        let metadata = fs::symlink_metadata(&path)?;
        ensure!(
            metadata.is_file()
                && metadata.len() <= 64 * 1024
                && metadata.permissions().mode() & 0o077 == 0,
            "native update input must be a private regular JSON file"
        );
        serde_json::from_slice::<Value>(&fs::read(path)?)?
    } else {
        serde_json::json!({})
    };
    ensure!(
        values.is_object(),
        "native update input must be a JSON object"
    );
    // The recorded installation and explicit configuration own credentials. An
    // automatic update must not adopt an unrelated shell's provider login.
    values["SYSTEM_CONFIG_INPUT_ONLY"] = serde_json::json!("1");
    let file = tempfile::Builder::new()
        .prefix(".update-input-")
        .tempfile_in(state)?;
    write_json(file.path(), &values)?;
    Ok(file)
}

/// Apply an already verified staged catalog while restarting only the admitted services.
/// The shared update engine owns the maintenance lease and rollback journal.
pub(crate) fn apply(
    state: &Path,
    scope: &str,
    path: &Path,
    services: &[String],
    private_input: Option<&Path>,
) -> Result<Value> {
    transition(
        state,
        scope,
        path,
        services,
        private_input,
        &Value::Null,
        &BTreeSet::new(),
    )
}

pub(crate) fn transition(
    state: &Path,
    scope: &str,
    path: &Path,
    services: &[String],
    private_input: Option<&Path>,
    previous_catalog: &Value,
    retired: &BTreeSet<String>,
) -> Result<Value> {
    let state = paths::state(state, false)?;
    let previous = read_receipt(&state, scope)?;
    let offset = recorded_offset(&previous)?;
    let mut next = catalog(path, false)?;
    let selected: BTreeSet<_> = services.iter().collect();
    ensure!(
        selected.len() == services.len()
            && services
                .iter()
                .all(|name| next.profile.services.contains_key(name)),
        "update service selection is invalid"
    );
    let removed = previous
        .catalog
        .profile
        .services
        .keys()
        .filter(|name| !next.profile.services.contains_key(*name))
        .cloned()
        .collect::<BTreeSet<_>>();
    // A retry may already have installed the next receipt; the journal remains authoritative.
    if !retired.is_empty() {
        let old: Catalog = serde_json::from_value(previous_catalog.clone())?;
        ensure!(
            old.profile
                .services
                .keys()
                .filter(|name| !next.profile.services.contains_key(*name))
                .cloned()
                .collect::<BTreeSet<_>>()
                == *retired,
            "retired service set differs from verified old catalog"
        );
        ensure!(
            previous.catalog.profile.artifacts == old.profile.artifacts
                || previous.catalog.profile.artifacts == next.profile.artifacts,
            "installed services differ from migration journal"
        );
    } else {
        ensure!(
            removed.is_empty(),
            "native update cannot remove installed services"
        );
    }
    let parent = path.parent().context("staged catalog directory missing")?;
    let profile = tempfile::NamedTempFile::new_in(parent)?;
    write_json(profile.path(), &next.profile)?;
    record_staging(&state, &next)?;
    native_profile::prepare(profile.path(), &state)?;
    let private_input = input(&state, private_input)?;
    let options = InstallOptions {
        track: None,
        scope: scope.into(),
        state: state.clone(),
        source: ReleaseSource::Directory(parent.into()),
        port_offset: offset,
        config: Some(private_input.path().to_owned()),
    };
    let original = RenderBackup::capture(&state)?;
    // The services this update restarts: the selected ones, and Studio and the Git service
    // when this update first wires Our Git, so both start with the new settings.
    let mut restart = services.to_vec();
    let rendered = (|| -> Result<()> {
        configure::render(&mut next, &options, &state)?;
        for name in super::our_git::introduced(&previous.catalog, &next) {
            if !restart.iter().any(|selected| selected == name) {
                restart.push((*name).to_owned());
            }
        }
        let selected: BTreeSet<_> = restart.iter().collect();
        // Studio keeps the telemetry settings it started with until an update restarts it.
        if !restart.iter().any(|name| name == "studio")
            && let Some(studio) = next.profile.services.get_mut("studio")
            && let Some(recorded) = previous.catalog.profile.services.get("studio")
        {
            for key in configure::STUDIO_PLATFORM_TELEMETRY {
                match recorded.environment.get(key) {
                    Some(value) => studio.environment.insert(key.into(), value.clone()),
                    None => studio.environment.remove(key),
                };
            }
        }
        for (name, service) in &next.profile.services {
            if !selected.contains(name) {
                ensure!(
                    serde_json::to_value(service)?
                        == serde_json::to_value(previous.catalog.profile.services.get(name))?
                        && serde_json::to_value(next.readiness.get(name))?
                            == serde_json::to_value(previous.catalog.readiness.get(name))?,
                    "update changes an unselected native service: {name}"
                );
            }
        }
        Ok(())
    })();
    // The rollback of an update that copied the Studio database restores the copy below;
    // any other update that replaces Studio copies it first, and refuses before anything
    // stops when the copy would not fit.
    let rollback = studio_snapshot_rollback(&previous.catalog, &next, services, &state);
    let rendered = rendered.and_then(|()| match &rollback {
        Ok(true) => Ok(()),
        Ok(false) => studio_snapshot::admit(&previous.catalog, &next, services, &state),
        Err(error) => Err(anyhow::anyhow!("{error:#}")),
    });
    if let Err(error) = rendered {
        original.restore()?;
        return Err(error);
    }
    let rollback = rollback?;
    if !rollback {
        studio_snapshot::take(&previous.catalog, &next, services, &state)?;
    }
    // Configuration is rendered completely before stopping an owned process. A durable
    // engine journal makes the following transition recoverable after interruption.
    let existing: Vec<_> = restart
        .iter()
        .filter(|name| previous.catalog.profile.services.contains_key(*name))
        .cloned()
        .collect();
    if !retired.is_empty() {
        let old: Catalog = serde_json::from_value(previous_catalog.clone())?;
        for name in retired {
            if let Some(actual) = previous.catalog.profile.services.get(name) {
                let expected = old
                    .profile
                    .services
                    .get(name)
                    .context("retired service missing")?;
                ensure!(
                    actual.artifact == expected.artifact
                        && actual.executable == expected.executable,
                    "retired process identity differs from signed catalog"
                );
            }
        }
        runtime::stop_selected(&old, &state, &retired.iter().cloned().collect::<Vec<_>>())?;
    }
    runtime::stop_selected(&previous.catalog, &state, &existing)?;
    if rollback {
        studio_snapshot::restore(&previous.catalog, &next, &state)?;
    }
    configure::write(&next, &state)?;
    write_json(
        &state.join("installation.json"),
        &Receipt {
            schema_version: 1,
            profile: "native".into(),
            scope: scope.into(),
            port_offset: Some(offset),
            catalog: next.clone(),
        },
    )?;
    let mut report = runtime::start_selected(&next, &state, &restart)?;
    // The replaced Studio took its sign-ins along; a later one gets its own wait.
    if restart.iter().any(|name| name == "studio") {
        clear_sign_in_hold(&state)?;
    }
    report["healthy"] = report["ready"].clone();
    Ok(report)
}

const ARTIFACT_LEDGER: &str = "updates/portable-artifacts.json";

fn artifact_ledger(state: &Path) -> Result<BTreeSet<String>> {
    let path = paths::under(state, ARTIFACT_LEDGER)?;
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(error.into()),
    };
    use std::os::unix::fs::PermissionsExt;
    ensure!(
        metadata.is_file()
            && metadata.len() <= 128 * 1024
            && metadata.permissions().mode() & 0o077 == 0,
        "portable artifact ledger must be a bounded private regular file"
    );
    let ledger: BTreeSet<String> = serde_json::from_slice(&fs::read(&path)?)?;
    ensure!(
        ledger.len() <= 1024 && ledger.iter().all(|id| digest_id(id)),
        "invalid portable artifact ledger"
    );
    Ok(ledger)
}
fn digest_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
fn record_staging(state: &Path, catalog: &Catalog) -> Result<()> {
    let mut ledger = artifact_ledger(state)?;
    for artifact in catalog.profile.artifacts.values() {
        let root = paths::under(state, &format!("artifacts/{}", artifact.sha256))?;
        if !root.exists() {
            ledger.insert(artifact.sha256.clone());
        }
    }
    ensure!(
        ledger.len() <= 1024,
        "portable artifact ledger budget reached; clean unreferenced versions before updating"
    );
    paths::private_directory(&paths::under(state, "updates")?)?;
    // Record ownership before extraction so an interrupted staging directory remains
    // reclaimable. Existing installation caches are never adopted into this ledger.
    write_json(&paths::under(state, ARTIFACT_LEDGER)?, &ledger)
}

/// Reclaim only updater-created extracted artifacts not referenced by the shared engine.
/// The caller holds the installation maintenance lease throughout selection and cleanup.
fn studio_snapshot_rollback(
    current: &Catalog,
    next: &Catalog,
    services: &[String],
    state: &Path,
) -> Result<bool> {
    Ok(services.iter().any(|name| name == "studio")
        && studio_snapshot::rolls_back(current, next, state)?)
}

pub(crate) fn cleanup(state: &Path, retained: &BTreeSet<String>) -> Result<()> {
    let state = paths::state(state, false)?;
    // A committed update no longer needs its copy of the Studio database.
    studio_snapshot::discard(&state)?;
    ensure!(
        retained.iter().all(|id| digest_id(id)),
        "invalid retained artifact identity"
    );
    let ledger = artifact_ledger(&state)?;
    let mut remaining = BTreeSet::new();
    for digest in ledger {
        if retained.contains(&digest) {
            remaining.insert(digest);
            continue;
        }
        let path = paths::under(&state, &format!("artifacts/{digest}"))?;
        match fs::symlink_metadata(&path) {
            Ok(metadata) => {
                ensure!(
                    metadata.is_dir() && !metadata.file_type().is_symlink(),
                    "unexpected portable artifact cache entry"
                );
                fs::remove_dir_all(&path)?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
    }
    if paths::under(&state, ARTIFACT_LEDGER)?.exists() {
        write_json(&paths::under(&state, ARTIFACT_LEDGER)?, &remaining)?;
    }
    Ok(())
}

struct RenderBackup(Vec<(PathBuf, Option<Vec<u8>>)>);
impl RenderBackup {
    fn capture(state: &Path) -> Result<Self> {
        let mut records = Vec::new();
        for name in [
            "native-generated.json",
            "apps/runtime.json",
            "config/native-git-proxy.json",
        ] {
            let path = paths::under(state, name)?;
            let bytes = match fs::read(&path) {
                Ok(bytes) => Some(bytes),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.into()),
            };
            records.push((path, bytes));
        }
        Ok(Self(records))
    }
    fn restore(self) -> Result<()> {
        use std::io::Write;
        for (path, bytes) in self.0 {
            if let Some(bytes) = bytes {
                let parent = path
                    .parent()
                    .context("native configuration parent missing")?;
                let mut file = tempfile::NamedTempFile::new_in(parent)?;
                file.write_all(&bytes)?;
                file.as_file().sync_all()?;
                file.persist(&path).map_err(|error| error.error)?;
                fs::File::open(parent)?.sync_all()?;
            } else {
                match fs::remove_file(&path) {
                    Ok(()) => (),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                    Err(error) => return Err(error.into()),
                }
            }
        }
        Ok(())
    }
}

/// Stop only processes owned by this installation; called with the update lease held.
pub(crate) fn quiesce(state: &Path, scope: &str) -> Result<()> {
    let state = paths::state(state, false)?;
    runtime::stop(&read_receipt(&state, scope)?.catalog, &state)?;
    Ok(())
}

/// Resume the recorded installed selection without reenrolling users or provider accounts.
pub(crate) fn resume(state: &Path, scope: &str) -> Result<Value> {
    let state = paths::state(state, false)?;
    let mut report = runtime::start(&read_receipt(&state, scope)?.catalog, &state)?;
    report["healthy"] = report["ready"].clone();
    Ok(report)
}

/// `retained` is a reinstall that keeps the installed catalog and then updates through the
/// signed track, so it is admitted on an installation that already takes updates.
pub(super) fn admit_lifecycle(action: &str, retained: bool, state: &Path) -> Result<()> {
    for name in ["journal.json", "quiesced.json"] {
        ensure!(
            !paths::under(state, &format!("updates/{name}"))?.exists(),
            "native maintenance is unfinished; recover with system update --rollback"
        );
    }
    ensure!(
        action != "install" || retained || !paths::under(state, "updates/selection.json")?.exists(),
        "this installation uses controlled updates; use system update instead of reinstalling"
    );
    Ok(())
}

#[cfg(test)]
mod tests;
