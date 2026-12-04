//! Native System installation using verified archives and owned OS processes.
use crate::{
    install::{InstallOptions, ReleaseSource},
    native_profile::{self, Profile, paths},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};
mod configure;
mod deferred;
pub(crate) mod host;
mod our_git;
mod sandbox_bridge;
mod provision;
mod runtime;
mod studio_snapshot;
mod telemetry;
#[cfg(test)]
mod tests;
mod tiny;
pub(crate) mod updates;

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Catalog {
    schema_version: u32,
    #[serde(default)]
    complete_system: bool,
    profile: Profile,
    #[serde(default)]
    applications: Option<ApplicationConfiguration>,
    // Read existing receipts so they can be stopped or upgraded; never apply or emit this retired policy.
    #[serde(default, rename = "previewPipeline", skip_serializing)]
    _retired_preview_pipeline: Option<Value>,
    #[serde(default)]
    source_artifact: Option<String>,
    #[serde(default)]
    source_path: Option<String>,
    order: Vec<String>,
    #[serde(default)]
    files: Vec<Configuration>,
    #[serde(default)]
    initialise: Vec<Initialise>,
    #[serde(default)]
    readiness: BTreeMap<String, Readiness>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ApplicationConfiguration {
    studio_artifact: String,
    studio_path: String,
    agent_artifact: String,
    agent_path: String,
    manifest: Value,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Configuration {
    path: String,
    content: String,
    #[serde(default)]
    overwrite: bool,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Initialise {
    service: String,
    #[serde(default)]
    artifact: Option<String>,
    #[serde(default)]
    environment: BTreeMap<String, String>,
    #[serde(default)]
    executable: Option<String>,
    arguments: Vec<String>,
    unless_exists: String,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Readiness {
    #[serde(default)]
    tcp_port: Option<String>,
    #[serde(default)]
    http: Option<String>,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Receipt {
    schema_version: u32,
    profile: String,
    scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    port_offset: Option<u16>,
    catalog: Catalog,
}

fn recorded_offset(receipt: &Receipt) -> Result<u16> {
    let base: u16 = match receipt.scope.as_str() {
        "local" => 17407,
        "standalone" => 17307,
        _ => bail!("invalid native installation scope"),
    };
    if let Some(offset) = receipt.port_offset {
        ensure!(
            base.checked_add(offset).is_some(),
            "native installation offset exceeds its scope range"
        );
    }
    let service = receipt.catalog.profile.services.get("horde-setup");
    let declared = service
        .map(|service| {
            let port = *service
                .ports
                .get("http")
                .context("native setup HTTP port missing")?;
            if let Some(check) = receipt.catalog.readiness.get("horde-setup") {
                if let Some(name) = &check.tcp_port {
                    ensure!(
                        service.ports.get(name) == Some(&port),
                        "ambiguous native setup readiness port"
                    );
                }
                if let Some(origin) = &check.http {
                    let url = url::Url::parse(origin)?;
                    ensure!(
                        url.host_str()
                            .and_then(|host| host
                                .trim_matches(['[', ']'])
                                .parse::<std::net::IpAddr>()
                                .ok())
                            .is_some_and(|ip| ip.is_loopback())
                            && url.port() == Some(port),
                        "ambiguous native setup readiness origin"
                    );
                }
            }
            port.checked_sub(base)
                .context("native setup port precedes its scope range")
        })
        .transpose()?;
    match (receipt.port_offset, declared) {
        (Some(offset), Some(actual)) => {
            ensure!(
                offset == actual,
                "native installation offset differs from declared setup port"
            );
            Ok(offset)
        }
        (Some(offset), None) => Ok(offset),
        (None, Some(offset)) => Ok(offset),
        (None, None) => {
            bail!("legacy native installation has no authoritative setup port; cannot infer offset")
        }
    }
}
fn read_receipt(state: &Path, scope: &str) -> Result<Receipt> {
    let receipt: Receipt =
        serde_json::from_slice(&fs::read(paths::under(state, "installation.json")?)?)?;
    ensure!(
        receipt.schema_version == 1 && receipt.profile == "native" && receipt.scope == scope,
        "installation profile or scope mismatch"
    );
    validate_historical(&receipt.catalog)?;
    Ok(receipt)
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    write_private_bytes(path, &serde_json::to_vec_pretty(value)?)
}
fn write_private_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::{io::Write, os::unix::fs::PermissionsExt};
    let parent = path.parent().context("private file parent missing")?;
    let path = paths::under(
        parent,
        path.file_name()
            .context("private file name missing")?
            .to_str()
            .context("private path encoding invalid")?,
    )?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(&path).map_err(|error| error.error)?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

fn platform() -> String {
    format!(
        "{}-{}",
        if cfg!(target_os = "macos") {
            "darwin"
        } else {
            std::env::consts::OS
        },
        if cfg!(target_arch = "aarch64") {
            "arm64"
        } else {
            std::env::consts::ARCH
        }
    )
}
fn qualified_release(
    version: &str,
    scope: &str,
    lookup: impl FnOnce(&str) -> Result<Option<String>>,
    legacy: impl FnOnce(&str) -> Result<String>,
) -> Result<String> {
    let valid = |value: &str| {
        !value.is_empty()
            && value.len() <= 128
            && !value.starts_with('-')
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    };
    ensure!(valid(version), "invalid native release version");
    let selected = if cfg!(target_os = "macos") && version == "latest" {
        match lookup(scope)? {
            Some(version) => version,
            None => legacy(scope)?,
        }
    } else {
        version.into()
    };
    ensure!(valid(&selected), "invalid qualified native release version");
    Ok(selected)
}

struct Acquired {
    path: PathBuf,
    source: ReleaseSource,
    signed_envelope: Option<Vec<u8>>,
}
fn legacy_release(version: &str) -> bool {
    let components: Vec<_> = version
        .strip_prefix('v')
        .unwrap_or(version)
        .split('.')
        .collect();
    if components.len() != 3
        || components
            .iter()
            .any(|part| part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return false;
    }
    let numbers: Option<Vec<u64>> = components.iter().map(|part| part.parse().ok()).collect();
    numbers.is_some_and(|parts| (parts[0], parts[1], parts[2]) <= (0, 1, 11))
}
fn acquire(options: &InstallOptions, state: &Path) -> Result<Acquired> {
    let tracked = match &options.source {
        ReleaseSource::Github(version) => {
            ensure!(
                version == "latest" || options.track.is_none(),
                "a release track cannot be combined with an explicit version"
            );
            version == "latest"
        }
        ReleaseSource::Directory(root) => {
            options.track.is_some() || root.join("tracks.json").exists()
        }
    };
    if tracked {
        ensure!(
            !state.join("installation.json").exists(),
            "change an installed release track with system update --track; reinstall retains its selected catalog"
        );
        let root = paths::under(state, "download")?;
        paths::private_directory(&root)?;
        let staging = tempfile::tempdir_in(&root)?.keep();
        eprintln!("Downloading System (about 1 GB; this can take several minutes)...");
        let (signed, release) = crate::host_update::acquire_track_install(options, &staging)?;
        eprintln!("Download verified.");
        return Ok(Acquired {
            path: signed.catalog_path,
            signed_envelope: Some(signed.envelope),
            source: match &options.source {
                ReleaseSource::Directory(root) => ReleaseSource::Directory(root.clone()),
                ReleaseSource::Github(_) => ReleaseSource::Github(release),
            },
        });
    }
    match &options.source {
        ReleaseSource::Directory(root) => {
            let root = root.canonicalize()?;
            if let Some(signed) =
                crate::host_update::acquire_portable_directory(&root, &options.scope)?
            {
                return Ok(Acquired {
                    path: signed.catalog_path,
                    source: ReleaseSource::Directory(root),
                    signed_envelope: Some(signed.envelope),
                });
            }
            let path = root.join(format!("native/{}-{}.json", options.scope, platform()));
            if path.is_file() {
                Ok(Acquired {
                    path,
                    source: options.source.clone(),
                    signed_envelope: None,
                })
            } else {
                let published = root.join(format!(
                    "system-native-{}-{}.json",
                    options.scope,
                    platform()
                ));
                if published.is_file() {
                    Ok(Acquired {
                        path: published,
                        source: options.source.clone(),
                        signed_envelope: None,
                    })
                } else {
                    Ok(Acquired {
                        path: root.join("native.json"),
                        source: options.source.clone(),
                        signed_envelope: None,
                    })
                }
            }
        }
        ReleaseSource::Github(version) => {
            let version = qualified_release(
                version,
                &options.scope,
                crate::host_update::latest_portable_release,
                crate::host_update::latest_legacy_release,
            )?;
            let root = paths::under(state, "download")?;
            paths::private_directory(&root)?;
            let staging = tempfile::tempdir_in(&root)?.keep();
            if let Some(signed) =
                crate::host_update::acquire_portable_release(&version, &options.scope, &staging)?
            {
                return Ok(Acquired {
                    path: signed.catalog_path,
                    source: ReleaseSource::Github(version),
                    signed_envelope: Some(signed.envelope),
                });
            }
            ensure!(
                legacy_release(&version),
                "this native release requires signed update metadata; legacy fallback is limited to releases through v0.1.11"
            );
            let filename = format!("system-native-{}-{}.json", options.scope, platform());
            download(&version, &filename, &staging)?;
            let path = staging.join(filename);
            ensure!(
                fs::metadata(&path)?.len() < 4 * 1024 * 1024,
                "native catalog too large"
            );
            let catalog: Catalog = serde_json::from_slice(&fs::read(&path)?)?;
            validate(&catalog)?;
            for artifact in catalog.profile.artifacts.values() {
                paths::relative(&artifact.archive)?;
                ensure!(
                    !artifact.archive.contains('/'),
                    "published native assets must use flat archive names"
                );
                download(&version, &artifact.archive, &staging)?;
            }
            Ok(Acquired {
                path,
                source: ReleaseSource::Github(version),
                signed_envelope: None,
            })
        }
    }
}
fn download(version: &str, asset: &str, root: &Path) -> Result<()> {
    eprintln!("Downloading {asset}...");
    let mut cmd = std::process::Command::new("gh");
    cmd.args(["release", "download"]);
    if version != "latest" {
        cmd.arg(version);
    }
    let output = cmd
        .args(["--repo", "gethamster/system", "--pattern", asset, "--dir"])
        .arg(root)
        .output()?;
    ensure!(
        output.status.success(),
        "native distribution asset download failed; check release platform and gh authentication"
    );
    eprintln!(
        "Downloaded {asset} ({} bytes)",
        fs::metadata(root.join(asset))?.len()
    );
    Ok(())
}
fn validate(c: &Catalog) -> Result<()> {
    validate_historical(c)?;
    if c.complete_system {
        let identity = c
            .profile
            .services
            .get("identity")
            .context("dedicated native identity service missing")?;
        ensure!(
            identity.artifact == "zitadel" && c.readiness.contains_key("identity"),
            "dedicated native identity artifact and readiness required"
        );
        let position = |name: &str| {
            c.order
                .iter()
                .position(|service| service == name)
                .context("native identity service order missing")
        };
        ensure!(
            position("postgres")? < position("identity")?
                && position("identity")? < position("studio")?,
            "native identity must start after PostgreSQL and before Studio"
        );
    }
    Ok(())
}

fn validate_historical(c: &Catalog) -> Result<()> {
    ensure!(
        c.schema_version == 1,
        "unsupported native installation catalog"
    );
    let expected: BTreeSet<_> = c.profile.services.keys().cloned().collect();
    if c.complete_system {
        for alternatives in [
            &["studio"][..],
            &["agent"][..],
            &["releases"][..],
            &["signals"][..],
            &["clickstack"][..],
            &["walgit"][..],
            &["rustfs"][..],
            &["postgresql", "postgres"][..],
            &["clickhouse"][..],
        ] {
            ensure!(
                alternatives
                    .iter()
                    .any(|name| c.profile.services.contains_key(*name)),
                "complete native catalog missing {}",
                alternatives[0]
            );
        }
    }
    let order: BTreeSet<_> = c.order.iter().cloned().collect();
    ensure!(
        expected == order && order.len() == c.order.len(),
        "native service order must contain each service exactly once"
    );
    for file in &c.files {
        paths::relative(&file.path)?;
    }
    for init in &c.initialise {
        ensure!(
            expected.contains(&init.service),
            "native initializer service missing"
        );
        paths::relative(&init.unless_exists)?;
        if let Some(artifact) = &init.artifact {
            ensure!(
                c.profile.artifacts.contains_key(artifact),
                "initializer archive missing"
            );
        }
        if let Some(executable) = &init.executable {
            paths::relative(executable)?;
        }
    }
    for (service, ready) in &c.readiness {
        ensure!(expected.contains(service), "readiness service missing");
        ensure!(
            ready.tcp_port.is_some() ^ ready.http.is_some(),
            "readiness requires exactly one check"
        );
        if let Some(port) = &ready.tcp_port {
            ensure!(
                c.profile.services[service].ports.contains_key(port),
                "readiness port missing"
            );
        }
    }
    Ok(())
}
/// Keep one copy of a verified archive on disk: hard-link it from the download
/// cache when both sit on one filesystem, and copy it otherwise.
fn link_or_copy(from: &Path, to: &Path) -> Result<()> {
    if fs::hard_link(from, to).is_err() {
        fs::copy(from, to)?;
    }
    Ok(())
}

fn install(options: &mut InstallOptions, state: &Path) -> Result<Catalog> {
    if paths::under(state, "installation.json")?.exists() {
        let old = read_receipt(state, &options.scope)?;
        ensure!(
            recorded_offset(&old)? == options.port_offset,
            "native install must preserve the recorded port offset"
        );
    }

    let acquired = acquire(options, state)?;
    options.source = acquired.source;
    let source = acquired.path.canonicalize()?;
    ensure!(
        fs::metadata(&source)?.len() < 4 * 1024 * 1024,
        "native catalog too large"
    );
    let raw_catalog = fs::read(&source)?;
    let mut catalog: Catalog =
        serde_json::from_slice(&raw_catalog).context("invalid native catalog")?;
    validate(&catalog)?;
    use sha2::{Digest, Sha256};
    // Separate catalog identities may legitimately reuse asset filenames.
    let identity = format!("{:x}", Sha256::digest(fs::read(&source)?));
    let cache = paths::under(state, &format!("catalog/{identity}"))?;
    paths::private_directory(&cache)?;
    let parent = source
        .parent()
        .context("native catalog directory missing")?;
    for artifact in catalog.profile.artifacts.values() {
        let from = paths::under(parent, &artifact.archive)?;
        let to = paths::under(&cache, &artifact.archive)?;
        paths::private_directory(to.parent().context("archive parent missing")?)?;
        if !to.exists() {
            link_or_copy(&from, &to)?;
        }
    }
    let manifest = cache.join("profile.json");
    write_json(&manifest, &catalog.profile)?;
    eprintln!("Verifying and unpacking System...");
    native_profile::prepare(&manifest, state)?;
    configure::render(&mut catalog, options, state)?;
    write_json(&manifest, &catalog.profile)?;
    native_profile::read_profile(&manifest)?;
    configure::write(&catalog, state)?;
    updates::retain_input(options, state)?;
    write_json(
        &state.join("installation.json"),
        &Receipt {
            schema_version: 1,
            profile: "native".into(),
            scope: options.scope.clone(),
            port_offset: Some(options.port_offset),
            catalog: catalog.clone(),
        },
    )?;
    if let Some(envelope) = acquired.signed_envelope {
        write_private_bytes(&state.join("native-installed-catalog.json"), &raw_catalog)?;
        write_private_bytes(&state.join("native-installed-release.json"), &envelope)?;
    } else {
        for name in [
            "native-installed-catalog.json",
            "native-installed-release.json",
        ] {
            match fs::remove_file(paths::under(state, name)?) {
                Ok(()) => (),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(catalog)
}
/// A reinstall keeps its catalog; bring it to the selected track's current release.
/// The installation already runs, so a failed update is reported, not fatal.
fn refreshed(mut status: Value, options: &InstallOptions) -> Value {
    eprintln!("Checking for a newer release...");
    match crate::host_update::refresh_install(options, &options.state) {
        Ok(Some(update)) => {
            match update["reason"]
                .as_str()
                .filter(|_| update["status"] == "held")
            {
                Some(reason) => eprintln!("The update to the current release waits: {reason}"),
                None => eprintln!("System is on the current release of its track."),
            }
            status["update"] = update;
        }
        Ok(None) => {}
        Err(error) => {
            eprintln!(
                "System is running, but it did not update to the current release: {error:#}. Run `system update` to try again."
            );
            status["update"] = json!({"status":"failed","reason":format!("{error:#}")});
        }
    }
    status
}
/// Installation profile routing is owned by the root CLI; native paths never invoke Docker.
pub fn run(action: &str, options: &InstallOptions) -> Result<Value> {
    ensure!(
        [
            "install",
            "start",
            "stop",
            "status",
            "signals-on",
            "signals-off"
        ]
        .contains(&action),
        "unsupported native lifecycle action"
    );
    let state = paths::state(&options.state, action == "install")?;
    let retained_install = action == "install"
        && options.track.is_none()
        && matches!(&options.source, ReleaseSource::Github(version) if version == "latest")
        && state.join("installation.json").is_file();
    let _lease = if action == "status" {
        None
    } else {
        let lease = crate::host_update::MaintenanceLease::acquire(&state)?;
        updates::admit_lifecycle(action, retained_install, &state)?;
        Some(lease)
    };
    let mut options = options.clone();
    let catalog = if action == "install" && !retained_install {
        let catalog = install(&mut options, &state)?;
        telemetry::choose_for_new_install(&state, &options.scope)?;
        catalog
    } else {
        let receipt = read_receipt(&state, &options.scope)?;
        let offset = recorded_offset(&receipt)?;
        ensure!(
            options.port_offset == 0 || options.port_offset == offset,
            "native lifecycle offset differs from the recorded installation"
        );
        options.port_offset = offset;
        receipt.catalog
    };
    match action {
        "install" | "start" => {
            eprintln!("Starting services...");
            let status = match runtime::start(&catalog, &state) {
                Ok(status) => status,
                // Reinstalling retains a catalog from before local sandbox access, whose
                // Studio may exit; say why the current release cannot replace it.
                Err(error) if retained_install => {
                    match updates::legacy_hold(&state, &options.scope)? {
                        Some(reason) => bail!("{error:#}. {reason}"),
                        None => return Err(error),
                    }
                }
                Err(error) => return Err(error),
            };
            let mut options = options.clone();
            options.state = state;
            provision::reconcile(&catalog, &options)?;
            drop(_lease);
            crate::host_update::register_install(&options, &options.state)?;
            if retained_install {
                return Ok(refreshed(status, &options));
            }
            Ok(status)
        }
        "stop" => runtime::stop(&catalog, &state),
        "status" => runtime::status(&catalog, &state),
        "signals-on" => telemetry::switch(&catalog, &state, true),
        "signals-off" => telemetry::switch(&catalog, &state, false),
        _ => bail!("unsupported action"),
    }
}

#[cfg(test)]
mod release_selection_tests {
    use super::*;
    #[test]
    fn native_latest_resolves_once_for_all_release_assets() -> Result<()> {
        let calls = std::cell::Cell::new(0);
        let selected = qualified_release(
            "latest",
            "local",
            |scope| {
                assert_eq!(scope, "local");
                calls.set(calls.get() + 1);
                Ok(Some("v0.1.13".into()))
            },
            |_| anyhow::bail!("qualified releases must not use legacy lookup"),
        )?;
        if cfg!(target_os = "macos") {
            assert_eq!(selected, "v0.1.13");
            assert_eq!(calls.get(), 1);
        } else {
            assert_eq!(selected, "latest");
            assert_eq!(calls.get(), 0);
        }
        assert_eq!(
            qualified_release("latest", "local", |_| Ok(None), |_| Ok("v0.1.11".into()))?,
            if cfg!(target_os = "macos") {
                "v0.1.11"
            } else {
                "latest"
            }
        );
        assert_eq!(
            qualified_release(
                "v0.1.11",
                "local",
                |_| anyhow::bail!("explicit release must not invoke lookup"),
                |_| anyhow::bail!("explicit release must not invoke legacy lookup")
            )?,
            "v0.1.11"
        );
        Ok(())
    }
    #[test]
    fn malformed_release_selection_is_rejected_before_download() {
        for version in ["", "--repo", "../escape", "v0.1.13;touch"] {
            assert!(
                qualified_release(
                    version,
                    "local",
                    |_| panic!("invalid input cannot invoke lookup"),
                    |_| panic!("invalid input cannot invoke legacy lookup")
                )
                .is_err()
            );
        }
        if cfg!(target_os = "macos") {
            assert!(
                qualified_release(
                    "latest",
                    "local",
                    |_| Ok(Some("../escape".into())),
                    |_| unreachable!()
                )
                .is_err()
            );
        }
    }
    #[test]
    fn unsigned_legacy_releases_have_an_explicit_version_ceiling() {
        for version in ["v0.1.11", "0.1.2", "0.0.1"] {
            assert!(legacy_release(version), "{version}");
        }
        for version in [
            "latest",
            "v0.1.12",
            "1.0.0",
            "v0.1.11-native.2",
            "0.1",
            "99999999999999999999999999.1.1",
        ] {
            assert!(!legacy_release(version), "{version}");
        }
    }
}
