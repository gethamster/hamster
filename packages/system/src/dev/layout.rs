//! Where the developer stack's sources, tools and private state live.
use anyhow::{Context, Result, bail};
use std::{
    env,
    path::{Path, PathBuf},
    sync::OnceLock,
};

/// One `cargo dev` stack on this machine, chosen with SUPABUILD_DEV_SLOT.
///
/// Slot 0 (the default) uses the base ports and names below. Slot n adds n*1000 to
/// every port and `-n` to every Docker, OpenShell and state name, so stacks in
/// different slots run side by side and never see each other's resources.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Slot(u16);

/// The highest slot: it keeps every port below the macOS ephemeral range (49152).
pub const MAX_SLOT: u16 = 9;
const PORT_STEP: u16 = 1000;

static SELECTED: OnceLock<Slot> = OnceLock::new();

/// The slot selected for this process; slot 0 until `Layout::discover` selects one.
pub fn slot() -> Slot {
    SELECTED.get().copied().unwrap_or_default()
}

/// The selected slot's ports.
pub fn ports() -> Ports {
    slot().ports()
}

impl Slot {
    /// Reads SUPABUILD_DEV_SLOT; unset or empty means slot 0.
    pub fn from_env() -> Result<Self> {
        Self::parse(env::var("SUPABUILD_DEV_SLOT").ok().as_deref())
    }

    pub fn parse(value: Option<&str>) -> Result<Self> {
        let value = value.map(str::trim).unwrap_or_default();
        if value.is_empty() {
            return Ok(Self::default());
        }
        match value.parse::<u16>() {
            Ok(number) if number <= MAX_SLOT => Ok(Self(number)),
            _ => bail!(
                "SUPABUILD_DEV_SLOT must be a whole number from 0 to {MAX_SLOT}, not `{value}`"
            ),
        }
    }

    /// Every slot, 0 to MAX_SLOT.
    pub fn all() -> impl Iterator<Item = Self> {
        (0..=MAX_SLOT).map(Self)
    }

    pub fn number(self) -> u16 {
        self.0
    }

    pub fn ports(self) -> Ports {
        let shift = |base: u16| base + self.0 * PORT_STEP;
        let base = Ports::BASE;
        Ports {
            postgres: shift(base.postgres),
            rustfs: shift(base.rustfs),
            gateway: shift(base.gateway),
            studio: shift(base.studio),
            chief: shift(base.chief),
            ingress: shift(base.ingress),
            sandbox_forwards: shift(base.sandbox_forwards),
            relays: shift(base.relays),
            web: shift(base.web),
            identity: shift(base.identity),
            sandbox_access: shift(base.sandbox_access),
            github_callback: shift(base.github_callback),
            preparation: shift(base.preparation),
            our_git: shift(base.our_git),
            model_broker: shift(base.model_broker),
            model_broker_tls: shift(base.model_broker_tls),
            studio_tls: shift(base.studio_tls),
        }
    }

    /// `base` in slot 0, `base-n` in slot n.
    pub fn name(self, base: &str) -> String {
        match self.0 {
            0 => base.to_owned(),
            n => format!("{base}-{n}"),
        }
    }

    /// The registered OpenShell gateway, its sandbox label and the Docker name prefix.
    pub fn gateway(self) -> String {
        self.name("supabuild-dev")
    }

    /// The local tenant enrolled with sandbox access; also its OpenShell workspace.
    pub fn tenant(self) -> String {
        self.name("local-team")
    }

    /// A supporting container's name, which its data volume shares.
    pub fn container(self, role: &str) -> String {
        format!("{}-{role}", self.gateway())
    }

    /// The `key=value` Docker label on the stack's supporting containers.
    pub fn label(self) -> String {
        format!("{}=1", self.name("supabuild.dev"))
    }

    /// The private state directory when SUPABUILD_DEV_HOME is not set.
    pub fn default_state(self, home: &Path) -> PathBuf {
        home.join(".local/share/supabuild").join(self.name("dev"))
    }
}

/// Loopback ports, chosen away from the 18xxx qualification candidates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ports {
    pub postgres: u16,
    pub rustfs: u16,
    pub gateway: u16,
    pub studio: u16,
    pub chief: u16,
    pub ingress: u16,
    /// The first port the lifecycle owner forwards to sandboxes; it counts up.
    pub sandbox_forwards: u16,
    /// The first owner-local port of the System relay tunnels; it counts up.
    pub relays: u16,
    pub web: u16,
    pub identity: u16,
    pub sandbox_access: u16,
    /// Listens only while `cargo dev github-app` runs.
    pub github_callback: u16,
    pub preparation: u16,
    /// The bundled Our Git edge, published on the private LAN address.
    pub our_git: u16,
    /// Listens when `.env` names an install OpenRouter key or Bedrock dev mode (`model_broker.rs`).
    pub model_broker: u16,
    /// Loopback TLS proxy -> `model_broker` (for Chief & minion-owner in Bedrock mode).
    pub model_broker_tls: u16,
    /// Loopback TLS proxy -> `studio` (for model-broker -> Studio `/internal/models/*`).
    pub studio_tls: u16,
}

impl Ports {
    const BASE: Self = Self {
        postgres: 25432,
        rustfs: 29000,
        gateway: 28670,
        studio: 28800,
        chief: 28801,
        ingress: 28793,
        sandbox_forwards: 28810,
        relays: 19000,
        web: 28765,
        identity: 28783,
        sandbox_access: 28796,
        github_callback: 28797,
        preparation: 28698,
        our_git: 28691,
        model_broker: 28794,
        model_broker_tls: 28795,
        studio_tls: 28799,
    };

    /// The services a running stack listens on.
    pub fn all(&self) -> [(&'static str, u16); 13] {
        [
            ("Postgres", self.postgres),
            ("RustFS", self.rustfs),
            ("OpenShell gateway", self.gateway),
            ("Studio API", self.studio),
            ("Chief", self.chief),
            ("owner ingress", self.ingress),
            ("sandbox access", self.sandbox_access),
            ("Studio web", self.web),
            ("Identity (Zitadel)", self.identity),
            ("dependency preparation", self.preparation),
            ("model broker", self.model_broker),
            ("model broker TLS", self.model_broker_tls),
            ("Studio TLS", self.studio_tls),
        ]
    }
}

pub struct Layout {
    pub system: PathBuf,
    /// A local Adam checkout to build against instead of the revision System pins.
    pub adam_override: Option<PathBuf>,
    pub state: PathBuf,
    pub openshell: PathBuf,
    pub openshell_gateway: PathBuf,
}

impl Layout {
    pub fn discover() -> Result<Self> {
        let slot = Slot::from_env()?;
        let _ = SELECTED.set(slot);
        let system = system_root()?;
        let adam_override = match env::var_os("SUPABUILD_ADAM_DIR") {
            Some(path) => Some(adam_checkout(Path::new(&path))?),
            None => None,
        };
        let state = match env::var_os("SUPABUILD_DEV_HOME") {
            Some(path) => PathBuf::from(path),
            None => slot.default_state(&home()?),
        };
        if state.starts_with(&system)
            || adam_override
                .as_deref()
                .is_some_and(|adam| state.starts_with(adam))
        {
            bail!("SUPABUILD_DEV_HOME must be outside the source checkouts");
        }
        let (openshell, pinned_gateway) = openshell_tools(&state)?;
        let openshell_gateway = match env::var_os("SUPABUILD_OPENSHELL_GATEWAY") {
            Some(path) => {
                let path = PathBuf::from(path)
                    .canonicalize()
                    .context("resolving SUPABUILD_OPENSHELL_GATEWAY")?;
                let output = std::process::Command::new(&path)
                    .arg("--version")
                    .output()
                    .context("reading the local OpenShell gateway version")?;
                let version = String::from_utf8_lossy(&output.stdout);
                anyhow::ensure!(
                    output.status.success() && version.trim().starts_with("openshell-gateway "),
                    "SUPABUILD_OPENSHELL_GATEWAY must name an OpenShell gateway binary"
                );
                eprintln!("==> Local gateway: {} ({})", path.display(), version.trim());
                path
            }
            None => pinned_gateway,
        };
        Ok(Self {
            system,
            adam_override,
            state,
            openshell,
            openshell_gateway,
        })
    }

    pub fn examples(&self) -> PathBuf {
        self.system.join("apps/studio/server/examples")
    }

    /// The developer's gitignored settings file, `.env` in the System checkout.
    pub fn dotenv(&self) -> PathBuf {
        self.system.join(".env")
    }

    /// Loads `.env`, then the developer's settings outside every checkout
    /// ([`developer_settings`]), without overriding variables already set in the shell.
    pub fn load_dotenv(&self) -> Result<()> {
        for path in [Some(self.dotenv()), developer_settings()]
            .into_iter()
            .flatten()
        {
            match dotenvy::from_path(&path) {
                Err(dotenvy::Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
                other => other.with_context(|| format!("reading {}", path.display()))?,
            }
        }
        Ok(())
    }

    pub fn path(&self, relative: &str) -> PathBuf {
        self.state.join(relative)
    }

    /// The OpenShell CLI environment; never the developer's own config or state.
    pub fn openshell_env(&self) -> [(&'static str, PathBuf); 2] {
        [
            ("XDG_CONFIG_HOME", self.path("config")),
            ("XDG_STATE_HOME", self.path("state")),
        ]
    }
}

/// The developer's own settings for every checkout: `SUPABUILD_DEV_ENV`, else
/// `$XDG_CONFIG_HOME/supabuild/dev.env`, else `~/.config/supabuild/dev.env`. It holds the
/// values of the cloud a developer works against (Vertex project, dev provisioner, image
/// registry), so no checkout has to carry them.
pub fn developer_settings() -> Option<PathBuf> {
    if let Some(path) = env::var_os("SUPABUILD_DEV_ENV") {
        return Some(PathBuf::from(path));
    }
    let config = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| home().ok().map(|home| home.join(".config")))?;
    Some(config.join("supabuild/dev.env"))
}

/// A setting the local stack needs, from the shell, `.env` or the developer's settings.
pub fn required_setting(name: &str, what: &str) -> Result<String> {
    match env::var(name) {
        Ok(value) if !value.trim().is_empty() => Ok(value),
        _ => {
            let file = developer_settings()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "~/.config/supabuild/dev.env".into());
            bail!("{name} is not set: add {what} to .env or {file} (see .env.example)")
        }
    }
}

pub(super) fn home() -> Result<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is not set")
}

fn system_root() -> Result<PathBuf> {
    let is_root = |dir: &Path| {
        dir.join("packages/system/Cargo.toml").is_file()
            && dir.join("apps/studio/server/Cargo.toml").is_file()
    };
    let start = env::current_dir()?;
    if let Some(root) = start.ancestors().find(|dir| is_root(dir)) {
        return Ok(root.canonicalize()?);
    }
    let built = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    if is_root(&built) {
        return Ok(built.canonicalize()?);
    }
    bail!("run `cargo dev` from inside the System repository")
}

/// The checkout named by SUPABUILD_ADAM_DIR, for working on Adam itself.
fn adam_checkout(path: &Path) -> Result<PathBuf> {
    if !path
        .join("crates/adam-sandbox-openshell/Cargo.toml")
        .is_file()
    {
        bail!(
            "SUPABUILD_ADAM_DIR={} is not an Adam checkout; unset it to use the revision System pins",
            path.display()
        );
    }
    Ok(path.canonicalize()?)
}

/// Use an explicitly selected qualified build or install the pinned release.
fn openshell_tools(state: &Path) -> Result<(PathBuf, PathBuf)> {
    if let Some(dir) = env::var_os("SUPABUILD_OPENSHELL_BIN") {
        let dir = PathBuf::from(dir);
        super::tools::verify(&dir)?;
        return Ok((dir.join("openshell"), dir.join("openshell-gateway")));
    }
    let pin = super::tools::pin()?;
    let bin = state.join("bin").join(pin.version);
    super::secrets::private_dir(state)?;
    if !super::tools::installed(&bin) {
        super::tools::install(&bin)?;
    }
    super::tools::verify(&bin)?;
    Ok((bin.join("openshell"), bin.join("openshell-gateway")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn slot_zero_keeps_the_original_ports_names_and_state() {
        let slot = Slot::parse(None).unwrap();
        assert_eq!(slot, Slot::parse(Some("")).unwrap());
        assert_eq!(slot, Slot::parse(Some("0")).unwrap());
        let ports = slot.ports();
        assert_eq!(
            ports.all(),
            [
                ("Postgres", 25432),
                ("RustFS", 29000),
                ("OpenShell gateway", 28670),
                ("Studio API", 28800),
                ("Chief", 28801),
                ("owner ingress", 28793),
                ("sandbox access", 28796),
                ("Studio web", 28765),
                ("Identity (Zitadel)", 28783),
                ("dependency preparation", 28698),
                ("model broker", 28794),
                ("model broker TLS", 28795),
                ("Studio TLS", 28799),
            ]
        );
        assert_eq!(
            (ports.sandbox_forwards, ports.github_callback),
            (28810, 28797)
        );
        assert_eq!(slot.gateway(), "supabuild-dev");
        assert_eq!(slot.tenant(), "local-team");
        assert_eq!(slot.container("postgres"), "supabuild-dev-postgres");
        assert_eq!(slot.label(), "supabuild.dev=1");
        assert_eq!(
            slot.default_state(Path::new("/home/me")),
            Path::new("/home/me/.local/share/supabuild/dev")
        );
    }

    #[test]
    fn slot_n_shifts_every_port_and_suffixes_every_name() {
        let slot = Slot::parse(Some("3")).unwrap();
        let (base, shifted) = (Slot::default().ports(), slot.ports());
        for ((what, from), (_, to)) in base.all().into_iter().zip(shifted.all()) {
            assert_eq!(to, from + 3000, "{what}");
        }
        assert_eq!(shifted.sandbox_forwards, 31810);
        assert_eq!(shifted.github_callback, 31797);
        assert_eq!(slot.gateway(), "supabuild-dev-3");
        assert_eq!(slot.tenant(), "local-team-3");
        assert_eq!(slot.container("identity"), "supabuild-dev-3-identity");
        assert_eq!(slot.label(), "supabuild.dev-3=1");
        assert_eq!(
            slot.default_state(Path::new("/home/me")),
            Path::new("/home/me/.local/share/supabuild/dev-3")
        );
    }

    #[test]
    fn slots_never_share_a_port() {
        // The owner forwards sandbox ports upward from the first one; allow 150.
        let mut seen = BTreeSet::new();
        for number in 0..=MAX_SLOT {
            let ports = Slot(number).ports();
            let forwards = (ports.sandbox_forwards..ports.sandbox_forwards + 150)
                .chain(ports.relays..ports.relays + 150);
            for port in ports
                .all()
                .map(|(_, port)| port)
                .into_iter()
                .chain([ports.github_callback])
                .chain(forwards)
            {
                assert!(port < 49152, "slot {number} port {port}");
                assert!(seen.insert(port), "slot {number} reuses port {port}");
            }
        }
    }

    #[test]
    fn invalid_slots_fail_clearly() {
        for value in ["one", "-1", "1.5", "10", "65536"] {
            let error = Slot::parse(Some(value)).unwrap_err().to_string();
            assert!(
                error.contains("SUPABUILD_DEV_SLOT must be a whole number from 0 to 9"),
                "{error}"
            );
            assert!(error.contains(value), "{error}");
        }
    }
}
