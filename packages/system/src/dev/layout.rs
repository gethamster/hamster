//! Where the developer stack's sources, tools and private state live.
use anyhow::{Context, Result, bail};
use std::{
    env,
    path::{Path, PathBuf},
};

/// The registered OpenShell gateway and Docker label for this stack.
pub const GATEWAY: &str = "supabuild-dev";
/// The local tenant enrolled with sandbox access; also its OpenShell workspace.
pub const TENANT: &str = "local-team";

/// Loopback ports, chosen away from the 18xxx qualification candidates.
pub mod ports {
    pub const POSTGRES: u16 = 25432;
    pub const RUSTFS: u16 = 29000;
    pub const GATEWAY: u16 = 28670;
    pub const STUDIO: u16 = 28800;
    pub const CHIEF: u16 = 28801;
    pub const INGRESS: u16 = 28793;
    pub const SANDBOX_FORWARDS: u16 = 28810;
    pub const WEB: u16 = 28765;
    pub const IDENTITY: u16 = 28783;
    pub const SANDBOX_ACCESS: u16 = 28796;
    pub const ALL: [(&str, u16); 9] = [
        ("Postgres", POSTGRES),
        ("RustFS", RUSTFS),
        ("OpenShell gateway", GATEWAY),
        ("Studio API", STUDIO),
        ("Chief", CHIEF),
        ("owner ingress", INGRESS),
        ("sandbox access", SANDBOX_ACCESS),
        ("Studio web", WEB),
        ("Identity (Zitadel)", IDENTITY),
    ];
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
        let system = system_root()?;
        let adam_override = match env::var_os("SUPABUILD_ADAM_DIR") {
            Some(path) => Some(adam_checkout(Path::new(&path))?),
            None => None,
        };
        let state = match env::var_os("SUPABUILD_DEV_HOME") {
            Some(path) => PathBuf::from(path),
            None => home()?.join(".local/share/supabuild/dev"),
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

    /// Loads `.env` without overriding variables already set in the shell.
    pub fn load_dotenv(&self) -> Result<()> {
        match dotenvy::from_path(self.dotenv()) {
            Err(dotenvy::Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other.with_context(|| format!("reading {}", self.dotenv().display())),
        }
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

fn home() -> Result<PathBuf> {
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
    let bin = state.join("bin").join(super::tools::VERSION);
    super::secrets::private_dir(state)?;
    if !bin.join("openshell").is_file() || !bin.join("openshell-gateway").is_file() {
        super::tools::install(&bin)?;
    }
    super::tools::verify(&bin)?;
    Ok((bin.join("openshell"), bin.join("openshell-gateway")))
}
