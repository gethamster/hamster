//! User-owned native installations use the shared signed update transaction engine.
use super::{
    cli::{self, Action},
    engine::{Engine, Hold, Host, UpdateConfig},
    model::{MAX_MANIFEST_BYTES, identifier},
    portable_source::GithubStorage,
    portable_trust::{extend_trust_locked, running_selected_helper},
    source::Storage,
    state::MaintenanceLease,
};
use crate::{native_install::updates, native_profile::paths};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

// The publisher can inspect the exact reader bundle without executing an
// untrusted or foreign-platform binary. Keep the markers outside the PEM.
static RELEASE_TRUST: &str = concat!(
    "SYSTEM-RELEASE-TRUST-V1-BEGIN\n",
    include_str!("../../../../distribution/native/release-public-key.pem"),
    "SYSTEM-RELEASE-TRUST-V1-END\n"
);
pub(crate) const PUBLIC_KEY: &str = RELEASE_TRUST
    .split_at(RELEASE_TRUST.len() - "SYSTEM-RELEASE-TRUST-V1-END\n".len())
    .0
    .split_at("SYSTEM-RELEASE-TRUST-V1-BEGIN\n".len())
    .1;
const CONFIG_FILE: &str = "native-update.json";

#[derive(Debug)]
struct Options {
    scope: String,
    state: PathBuf,
    adopt: bool,
    mirror: Option<PathBuf>,
    private_config: Option<PathBuf>,
    update: cli::Options,
}

fn options(args: &[String]) -> Result<Options> {
    let mut scope = None;
    let mut state = None;
    let mut mirror = None;
    let mut private_config = None;
    let mut adopt = false;
    let mut shared = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let slot = match arg.as_str() {
            "--scope" => Some(&mut scope),
            "--state-dir" => Some(&mut state),
            "--release-dir" => Some(&mut mirror),
            "--config" => Some(&mut private_config),
            "--host-config" => anyhow::bail!("--host-config requires a managed Linux host"),
            "--adopt" => {
                ensure!(!adopt, "duplicate adoption request");
                adopt = true;
                None
            }
            _ => {
                shared.push(arg.clone());
                None
            }
        };
        if let Some(slot) = slot {
            ensure!(slot.is_none(), "duplicate {arg}");
            *slot = Some(
                iter.next()
                    .with_context(|| format!("{arg} requires a value"))?
                    .clone(),
            );
        }
    }
    let scope = scope.unwrap_or_else(|| "local".into());
    ensure!(
        ["local", "standalone"].contains(&scope.as_str()),
        "invalid installation scope"
    );
    let state = state.map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
            .join(".local/share/hamster-system")
            .join(&scope)
    });
    ensure!(state.is_absolute(), "native state path must be absolute");
    let update = cli::options(&shared)?;
    if adopt {
        ensure!(
            update.action == Action::Apply
                && update.request.artifact.is_none()
                && update.version.is_some(),
            "adoption requires only --adopt --version RELEASE_ID"
        );
    }
    Ok(Options {
        scope,
        state,
        adopt,
        mirror: mirror.map(PathBuf::from),
        private_config: private_config.map(PathBuf::from),
        update,
    })
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Configuration {
    schema_version: u32,
    scope: String,
    baseline_release: String,
    #[serde(default)]
    private_config: Option<PathBuf>,
}

struct PortableHost<'a> {
    state: &'a Path,
    scope: &'a str,
    private_config: Option<&'a Path>,
}
impl Host for PortableHost<'_> {
    fn install_reader(&self, launcher: &Path, digest: &str) -> Result<()> {
        super::portable_poller::register_launcher(
            self.state,
            self.scope,
            self.private_config,
            launcher,
            digest,
        )
    }
    fn platform(&self) -> &str {
        platform()
    }
    fn release_target(&self) -> String {
        format!("{}-{}", self.scope, platform())
    }
    fn installed(&self) -> Result<Value> {
        updates::installed(self.state, self.scope)
    }
    fn health(&self) -> Result<Value> {
        updates::health(self.state, self.scope)
    }
    fn hold(&self, catalog: &Value, services: &[String]) -> Result<Option<Hold>> {
        if let Some(reason) = updates::hold(self.state, catalog)? {
            return Ok(Some(Hold::Block(reason)));
        }
        Ok(updates::sign_in_hold(self.state, self.scope, catalog, services)?.map(Hold::Wait))
    }
    fn apply(&self, catalog: &Path, services: &[String]) -> Result<Value> {
        let report = updates::apply(
            self.state,
            self.scope,
            catalog,
            services,
            self.private_config,
        )?;
        let selected: Value = serde_json::from_slice(&fs::read(catalog)?)?;
        if services
            .iter()
            .any(|name| selected["profile"]["services"][name]["artifact"] == "system-helper")
        {
            super::portable_launcher::stage_selected(self.state, &selected)?;
        }
        Ok(report)
    }
    fn transition(
        &self,
        catalog: &Path,
        services: &[String],
        previous: &Value,
        retired: &std::collections::BTreeSet<String>,
        controller_changed: bool,
    ) -> Result<Value> {
        let report = updates::transition(
            self.state,
            self.scope,
            catalog,
            services,
            self.private_config,
            previous,
            retired,
        )?;
        if controller_changed {
            let selected: Value = serde_json::from_slice(&fs::read(catalog)?)?;
            super::portable_launcher::stage_selected(self.state, &selected)?;
        }
        Ok(report)
    }
    fn cleanup(&self, retained: &std::collections::BTreeSet<String>) -> Result<()> {
        updates::cleanup(self.state, retained)?;
        let keep = retained_launchers(self.state, retained)?;
        super::portable_launcher::cleanup(self.state, &keep)
    }
    fn quiesce(&self) -> Result<()> {
        updates::quiesce(self.state, self.scope).map(|_| ())
    }
    fn resume(&self) -> Result<Value> {
        updates::resume(self.state, self.scope)
    }
}

pub(super) fn platform() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "darwin-arm64",
        ("linux", "aarch64") => "linux-arm64",
        ("linux", "x86_64") => "linux-x86_64",
        _ => "unsupported",
    }
}

/// User-owned installations on every published platform take signed updates.
pub(super) fn supported() -> bool {
    platform() != "unsupported"
}

pub(super) fn private_read(path: &Path) -> Result<Vec<u8>> {
    use std::os::unix::fs::MetadataExt;
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o077 == 0
            && metadata.len() <= MAX_MANIFEST_BYTES as u64,
        "native update configuration must be an owned private regular file"
    );
    Ok(fs::read(path)?)
}

pub(super) fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::{io::Write, os::unix::fs::PermissionsExt};
    let parent = path.parent().context("update file parent missing")?;
    paths::under(
        parent,
        path.file_name()
            .and_then(|n| n.to_str())
            .context("invalid filename")?,
    )?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|e| e.error)?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

fn engine_config(state: &Path, config: &Configuration) -> Result<UpdateConfig> {
    ensure!(
        config.schema_version == 1 && identifier(&config.baseline_release),
        "invalid native update configuration"
    );
    let baseline = paths::under(
        state,
        &format!("updates/bootstrap/{}", config.baseline_release),
    )?;
    Ok(UpdateConfig {
        settings_updates_enabled: true,
        general_release_only: false,
        state_dir: state.to_owned(),
        release_dir: baseline.clone(),
        catalog_path: baseline.join("catalog.json"),
        trusted_public_key: baseline.join("release-public-key.pem"),
        update_manifest_uri: String::new(),
        tenant_id: String::new(),
        installation_id: String::new(),
        status_bucket: String::new(),
    })
}

/// Acquire the selected signed track before starting any native service.
pub(crate) fn acquire_track_install(
    options: &crate::install::InstallOptions,
    staging: &Path,
) -> Result<(super::portable_install::SignedInstall, String)> {
    let source: Box<dyn Storage> = match &options.source {
        crate::install::ReleaseSource::Directory(root) => {
            Box::new(super::portable_install::DirectoryStorage::new(root)?)
        }
        crate::install::ReleaseSource::Github(_) => {
            Box::new(GithubStorage::public(&options.scope)?)
        }
    };
    let key = staging.join("release-public-key.pem");
    write_private(&key, PUBLIC_KEY.as_bytes())?;
    let config = UpdateConfig {
        settings_updates_enabled: true,
        general_release_only: false,
        state_dir: options.state.clone(),
        release_dir: staging.to_owned(),
        catalog_path: staging.join("catalog.json"),
        trusted_public_key: key,
        update_manifest_uri: match &options.source {
            crate::install::ReleaseSource::Directory(_) => String::new(),
            crate::install::ReleaseSource::Github(_) => super::model::PUBLIC_TRACKS_URI.into(),
        },
        tenant_id: String::new(),
        installation_id: String::new(),
        status_bucket: String::new(),
    };
    let host = PortableHost {
        state: &options.state,
        scope: &options.scope,
        private_config: options.config.as_deref(),
    };
    let (catalog_path, envelope) = super::initial::prepare_initial_selection(
        &config,
        options.track,
        None,
        source.as_ref(),
        &host,
    )?;
    let release =
        super::portable_install::verified(&envelope, &options.scope, None, PUBLIC_KEY, platform())?;
    Ok((
        super::portable_install::SignedInstall {
            catalog_path,
            envelope,
        },
        release.release_id,
    ))
}

fn adopt(
    options: &Options,
    source: &GithubStorage,
    state: &Path,
    public_key: &str,
) -> Result<Value> {
    let release = options
        .update
        .version
        .as_ref()
        .context("baseline release required")?;
    let uri = source.immutable_manifest_uri(release, "")?;
    let mut envelope = Vec::new();
    ensure!(
        source.fetch_uri(&uri, MAX_MANIFEST_BYTES as u64, &mut envelope)?,
        "signed baseline release is unavailable"
    );
    let manifest = super::verify::verify_active_envelope(&envelope, public_key)?;
    ensure!(
        manifest.release_id == *release && manifest.platform == platform(),
        "baseline identity or platform does not match this installation"
    );
    let mut catalog = Vec::new();
    ensure!(
        source.fetch_uri(&manifest.catalog.uri, manifest.catalog.bytes, &mut catalog)?,
        "baseline catalog is unavailable"
    );
    adopt_verified(options, source, state, &envelope, &catalog, public_key)
}

fn adopt_verified(
    options: &Options,
    source: &dyn Storage,
    state: &Path,
    envelope: &[u8],
    catalog: &[u8],
    public_key: &str,
) -> Result<Value> {
    let release = options
        .update
        .version
        .as_ref()
        .context("baseline release required")?;
    let manifest = super::verify::verify_active_envelope(envelope, public_key)?;
    ensure!(
        manifest.release_id == *release && manifest.platform == platform(),
        "baseline identity or platform does not match this installation"
    );
    use sha2::{Digest, Sha256};
    ensure!(
        catalog.len() as u64 == manifest.catalog.bytes
            && format!("{:x}", Sha256::digest(catalog)) == manifest.catalog.sha256,
        "baseline catalog checksum or size mismatch"
    );
    let value: Value = serde_json::from_slice(catalog)?;
    super::plan::validate_catalog(&value, &manifest)?;
    let _lease = MaintenanceLease::acquire(state)?;
    ensure!(
        !paths::under(state, CONFIG_FILE)?.exists(),
        "installation already has an update baseline"
    );
    ensure!(
        !state.join("updates/journal.json").exists(),
        "interrupted update requires recovery"
    );
    let config = Configuration {
        schema_version: 1,
        scope: options.scope.clone(),
        baseline_release: release.clone(),
        private_config: options
            .private_config
            .as_ref()
            .map(fs::canonicalize)
            .transpose()?,
    };
    let engine_config = engine_config(state, &config)?;
    paths::private_directory(&engine_config.release_dir)?;
    write_private(&engine_config.catalog_path, catalog)?;
    // This verifies installed executable receipts and every signed artifact before adoption.
    updates::validate_baseline(state, &options.scope, &engine_config.catalog_path)?;
    write_private(&engine_config.release_dir.join("manifest.json"), envelope)?;
    write_private(&engine_config.trusted_public_key, public_key.as_bytes())?;
    let host = PortableHost {
        state,
        scope: &options.scope,
        private_config: options.private_config.as_deref(),
    };
    let engine = Engine::new(&engine_config, source, &host)?;
    // Bind the exact pre-install snapshot before the poller can observe a newer root.
    super::record_initial_catalog(&engine_config, source, &host)?;
    engine.initialise()?;
    write_private(
        &paths::under(state, CONFIG_FILE)?,
        &serde_json::to_vec(&config)?,
    )?;
    Ok(json!({"status":"adopted","release_id":release,"platform":platform(),"scope":options.scope}))
}

/// Register the exact signed metadata already authenticated by acquisition.
pub(crate) fn register_install(
    input: &crate::install::InstallOptions,
    state: &Path,
) -> Result<Option<Value>> {
    if !supported() {
        return Ok(None);
    }
    if paths::under(state, CONFIG_FILE)?.exists() {
        register_poller(input, state)?;
        return Ok(None);
    }
    let envelope_path = paths::under(state, "native-installed-release.json")?;
    let catalog_path = paths::under(state, "native-installed-catalog.json")?;
    if !envelope_path.exists() {
        return Ok(None);
    }
    let envelope = private_read(&envelope_path)?;
    let catalog = private_read(&catalog_path)?;
    let manifest = super::verify::verify_active_envelope(&envelope, PUBLIC_KEY)?;
    let source: Box<dyn Storage> = match &input.source {
        crate::install::ReleaseSource::Directory(root) => {
            Box::new(super::portable_install::DirectoryStorage::new(root)?)
        }
        crate::install::ReleaseSource::Github(_) => Box::new(GithubStorage::public(&input.scope)?),
    };
    let options = Options {
        scope: input.scope.clone(),
        state: state.to_owned(),
        adopt: true,
        mirror: None,
        private_config: input.config.clone(),
        update: cli::options(&["--version".into(), manifest.release_id])?,
    };
    let result = adopt_verified(
        &options,
        source.as_ref(),
        state,
        &envelope,
        &catalog,
        PUBLIC_KEY,
    )?;
    register_poller(input, state)?;
    Ok(Some(result))
}

/// Move a reinstalled installation to its selected track's current signed release.
/// A reinstall keeps the installed catalog, so without this it stays on the release
/// it first installed until the next scheduled update.
pub(crate) fn refresh_install(
    input: &crate::install::InstallOptions,
    state: &Path,
) -> Result<Option<Value>> {
    if !supported() || !paths::under(state, CONFIG_FILE)?.exists() {
        return Ok(None);
    }
    let config: Configuration =
        serde_json::from_slice(&private_read(&paths::under(state, CONFIG_FILE)?)?)?;
    ensure!(
        config.scope == input.scope,
        "native update scope differs from the installed scope"
    );
    let engine_config = engine_config(state, &config)?;
    let private_config = input
        .config
        .as_ref()
        .map(fs::canonicalize)
        .transpose()?
        .or(config.private_config);
    let source = GithubStorage::public(&input.scope)?;
    let host = PortableHost {
        state,
        scope: &input.scope,
        private_config: private_config.as_deref(),
    };
    let mut engine = Engine::new(engine_config, &source, &host)?;
    {
        let _lease = MaintenanceLease::acquire(state)?;
        extend_trust_locked(&mut engine, PUBLIC_KEY, running_selected_helper)?;
    }
    engine.maybe_apply_track()
}

fn register_poller(input: &crate::install::InstallOptions, state: &Path) -> Result<()> {
    let config: Configuration =
        serde_json::from_slice(&private_read(&paths::under(state, CONFIG_FILE)?)?)?;
    let source = GithubStorage::public(&input.scope)?;
    let private_config = input
        .config
        .as_ref()
        .map(fs::canonicalize)
        .transpose()?
        .or(config.private_config.clone());
    let host = PortableHost {
        state,
        scope: &input.scope,
        private_config: private_config.as_deref(),
    };
    let mut engine = Engine::new(engine_config(state, &config)?, &source, &host)?;
    register_engine_poller(
        &mut engine,
        input,
        private_config.as_deref(),
        PUBLIC_KEY,
        running_selected_helper,
    )
}

/// Every reader path uses the validated anchor and extension, never the anchor alone: a
/// track receipt signed only by an added key would otherwise fail to verify.
fn register_engine_poller(
    engine: &mut Engine<'_>,
    input: &crate::install::InstallOptions,
    private_config: Option<&Path>,
    authority: &str,
    selected_helper: impl FnOnce(&Path, &Value) -> Result<bool>,
) -> Result<()> {
    {
        let _lease = MaintenanceLease::acquire(&engine.config.state_dir)?;
        extend_trust_locked(engine, authority, selected_helper)?;
    }
    if engine.state.selection()?.track.is_none() || input.track.is_some() {
        engine.select_track(input.track.unwrap_or_default())?;
    }
    super::portable_poller::register(engine, &input.scope, private_config)
}

fn selected_command(launcher: &Path, args: &[String]) -> std::process::Command {
    let mut command = std::process::Command::new(launcher);
    command.args(args);
    command
}

/// Forward installation commands to the signature-verified selected CLI.
pub(crate) fn dispatch(args: &[String]) -> Result<()> {
    if !supported() {
        return Ok(());
    }
    let Some(action) = args.first().map(String::as_str) else {
        return Ok(());
    };
    // Installation is owned by the invoked installer, which may understand a
    // newer acquisition format than the selected service helper.
    if action == "install" {
        return Ok(());
    }
    let (scope, state, mirror) = if action == "update" {
        let options = options(&args[1..])?;
        if options.adopt {
            return Ok(());
        }
        (options.scope, options.state, options.mirror)
    } else if ["install", "start", "stop", "status"].contains(&action) {
        let mut native = args.to_vec();
        if native
            .get(1)
            .is_some_and(|v| ["native", "docker", "cloud"].contains(&v.as_str()))
        {
            if native[1] != "native" {
                return Ok(());
            }
            native.remove(1);
        }
        let (_, options) = crate::install::parse(&native)?;
        (options.scope, options.state, None)
    } else {
        return Ok(());
    };
    if action == "update" {
        let parsed = options(&args[1..])?;
        if !parsed.update.retired_services.is_empty()
            || parsed.update.action == Action::InstallReader
        {
            return Ok(());
        }
    }
    // Read-only status must remain available while a reader download needs retry.
    if state.join("updates/reader-journal.json").exists()
        && (action == "status"
            || (action == "update" && options(&args[1..])?.update.action == Action::Status))
    {
        return Ok(());
    }
    if !state.join(CONFIG_FILE).is_file() || state.join("updates/journal.json").exists() {
        return Ok(());
    }
    let state = paths::state(&state, false)?;
    let config: Configuration =
        serde_json::from_slice(&private_read(&paths::under(&state, CONFIG_FILE)?)?)?;
    ensure!(
        config.scope == scope,
        "native update scope differs from the installed scope"
    );
    let source = match mirror {
        Some(root) => GithubStorage::new(&scope, Some(root))?,
        None => GithubStorage::public(&scope)?,
    };
    let config = engine_config(&state, &config)?;
    let host = PortableHost {
        state: &state,
        scope: &scope,
        private_config: None,
    };
    let mut engine = Engine::new(config, &source, &host)?;
    // The background poll never queues behind a person's command; the next one retries.
    let lease = if action == "update" && args.iter().any(|arg| arg == "--poll") {
        MaintenanceLease::try_acquire(&state)?
    } else {
        MaintenanceLease::acquire(&state)?
    };
    extend_trust_locked(&mut engine, PUBLIC_KEY, running_selected_helper)?;
    let selected = engine.controller_catalog_locked()?;
    let baseline: Value = serde_json::from_slice(&fs::read(&engine.config.catalog_path)?)?;
    // Legacy baseline helpers predate portable updates; the bootstrap remains their controller.
    if selected["profile"]["artifacts"]["system-helper"]["sha256"]
        == baseline["profile"]["artifacts"]["system-helper"]["sha256"]
    {
        return Ok(());
    }
    if let Some(launcher) = super::portable_launcher::stage_selected(&state, &selected)?
        && std::env::current_exe()?.canonicalize()? != launcher.canonicalize()?
    {
        drop(lease);
        use std::os::unix::process::CommandExt;
        let error = selected_command(&launcher, args).exec();
        return Err(error).context("cannot execute selected System CLI");
    }
    Ok(())
}

fn retained_launchers(
    state: &Path,
    retained: &std::collections::BTreeSet<String>,
) -> Result<std::collections::BTreeSet<String>> {
    let mut keep = retained.clone();
    let record = state.join("updates/poller-launcher.json");
    if record.exists() {
        let value: Value = serde_json::from_slice(&private_read(&record)?)?;
        let digest = value["sha256"]
            .as_str()
            .context("registered launcher digest missing")?;
        ensure!(
            super::model::hex(digest, 64),
            "registered launcher digest invalid"
        );
        keep.insert(digest.into());
    } else if let Some(digest) = super::portable_poller::registered_launcher_digest(state)? {
        keep.insert(digest);
    } else {
        // Existing installations predate the registration receipt. Their original
        // signed baseline helper remains the scheduler's dispatch anchor.
        let baseline: Value =
            serde_json::from_slice(&private_read(&state.join("native-installed-catalog.json"))?)?;
        if let Some(digest) = baseline["profile"]["artifacts"]["system-helper"]["sha256"].as_str() {
            ensure!(
                super::model::hex(digest, 64),
                "baseline helper digest invalid"
            );
            keep.insert(digest.into());
        }
    }
    Ok(keep)
}

pub(super) fn run(args: &[String]) -> Result<Value> {
    run_with_key(args, PUBLIC_KEY)
}

fn run_with_key(args: &[String], public_key: &str) -> Result<Value> {
    ensure!(
        supported(),
        "signed updates require Apple Silicon macOS, or Linux on x86_64 or arm64"
    );
    ensure!(
        unsafe { libc::geteuid() } != 0,
        "run local System updates as the installation owner, without sudo"
    );
    let options = options(args)?;
    let state = paths::state(&options.state, false)?;
    // Verify that this is a native installation before acquiring or creating update state.
    updates::installed(&state, &options.scope)?;
    // An unadopted installation from before local sandbox access can never reach the
    // current release; say why instead of asking for an adoption.
    if !paths::under(&state, CONFIG_FILE)?.exists()
        && let Some(reason) = updates::legacy_hold(&state, &options.scope)?
    {
        anyhow::bail!(reason);
    }
    let source = match options.mirror.clone() {
        Some(root) => GithubStorage::new(&options.scope, Some(root))?,
        None => GithubStorage::public(&options.scope)?,
    };
    if options.adopt {
        return adopt(&options, &source, &state, public_key);
    }
    let path = paths::under(&state, CONFIG_FILE)?;
    ensure!(
        path.exists(),
        "adopt this installation's signed baseline first: system update --adopt --version RELEASE_ID (retain --scope and --state-dir when applicable)"
    );
    let config: Configuration = serde_json::from_slice(&private_read(&path)?)?;
    ensure!(
        config.scope == options.scope,
        "native update scope differs from the installed scope"
    );
    let engine_config = engine_config(&state, &config)?;
    let host = PortableHost {
        state: &state,
        scope: &options.scope,
        private_config: options
            .private_config
            .as_deref()
            .or(config.private_config.as_deref()),
    };
    let mut engine = Engine::new(engine_config, &source, &host)?;
    {
        let _lease = MaintenanceLease::acquire(&state)?;
        extend_trust_locked(&mut engine, public_key, running_selected_helper)?;
    }
    if options.update.action == Action::InstallReader {
        return engine.install_reader(
            options
                .update
                .version
                .as_deref()
                .context("reader release required")?,
            options.update.reader_source.as_deref(),
        );
    }
    if let Some(track) = options.update.track {
        engine.select_track(track)?;
    }
    if !options.update.retired_services.is_empty() {
        return engine.retire_services(
            options.update.action == Action::Plan,
            &options.update.retired_services,
            options.update.expected_manifest_digest.as_deref(),
        );
    }
    if options.update.version.is_none() && options.update.request.artifact.is_none() {
        let selected = match options.update.action {
            Action::Plan => engine.maybe_plan_track()?,
            Action::Apply => match engine.maybe_apply_track() {
                Ok(selected) => selected,
                Err(refusal) => {
                    super::portable_handoff::hand_off(&engine, args, &format!("{refusal:#}"))?;
                    return Err(refusal);
                }
            },
            _ => None,
        };
        if let Some(selected) = selected {
            return Ok(selected);
        }
    }
    match options.update.action {
        Action::InstallReader => {
            unreachable!("reader installation handled before application update")
        }
        Action::Status => engine.status(),
        Action::Rollback => engine.rollback(),
        Action::Pin | Action::Unpin => engine.pin(
            &options
                .update
                .request
                .artifact
                .context("component required")?
                .0,
            options.update.version.as_deref(),
        ),
        Action::Poll => {
            let _lease = MaintenanceLease::try_acquire(&state)?;
            let desired = super::engine::Desired {
                schema_version: 1,
                generation: 1,
                channel: "stable".into(),
                track: None,
                paused: false,
                pins: BTreeMap::new(),
                desired_image: None,
                operation_id: None,
                maintenance: None,
                candidate_digest: None,
            };
            let outcome = engine.settings_tick(&desired)?;
            drop(_lease);
            if let Some(failed) = outcome.as_ref().filter(|value| value["status"] == "failed") {
                let refusal = failed["reason"].as_str().unwrap_or("the update failed");
                super::portable_handoff::hand_off(&engine, args, refusal)?;
            }
            Ok(outcome.unwrap_or_else(
                || json!({"status":"held","reason":"Settings updates are not configured"}),
            ))
        }
        Action::Plan | Action::Apply => {
            let release = match options.update.version {
                Some(id) => id,
                None => source.latest_release()?,
            };
            let uri = source.immutable_manifest_uri(&release, "")?;
            if options.update.action == Action::Plan {
                engine.plan(&uri, &options.update.request, &BTreeMap::new())
            } else {
                engine.apply(&uri, &options.update.request, &BTreeMap::new())
            }
        }
    }
}

#[cfg(test)]
mod tests;
