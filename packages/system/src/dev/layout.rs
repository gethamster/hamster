//! Where the developer stack's sources, tools and private state live.
use anyhow::{Context, Result, bail};
use std::{
    env, fs,
    path::{Path, PathBuf},
};

/// The registered OpenShell gateway and Docker label for this stack.
pub const GATEWAY: &str = "supabuild-dev";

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
    pub const ALL: [(&str, u16); 7] = [
        ("Postgres", POSTGRES),
        ("RustFS", RUSTFS),
        ("OpenShell gateway", GATEWAY),
        ("Studio API", STUDIO),
        ("Chief", CHIEF),
        ("minion ingress", INGRESS),
        ("Studio web", WEB),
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
        let (openshell, openshell_gateway) = openshell_tools(&state)?;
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
    pub fn openshell_env(&self) -> [(&'static str, PathBuf); 3] {
        [
            ("XDG_CONFIG_HOME", self.path("config")),
            ("XDG_STATE_HOME", self.path("state")),
            ("OPENSHELL_LOCAL_TLS_DIR", self.path("tls")),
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

/// OpenShell 0.1.6 tools from SUPABUILD_OPENSHELL_BIN, PATH or the state's bin/,
/// downloading the pinned release into bin/ when none is installed.
fn openshell_tools(state: &Path) -> Result<(PathBuf, PathBuf)> {
    let mut dirs: Vec<PathBuf> = env::var_os("SUPABUILD_OPENSHELL_BIN")
        .map(PathBuf::from)
        .into_iter()
        .collect();
    dirs.extend(env::split_paths(&env::var_os("PATH").unwrap_or_default()));
    dirs.push(state.join("bin"));
    let found = |dir: &Path| {
        let (cli, gateway) = (dir.join("openshell"), dir.join("openshell-gateway"));
        (executable(&cli) && executable(&gateway)).then_some((cli, gateway))
    };
    if let Some(tools) = dirs.iter().find_map(|dir| found(dir)) {
        return Ok(tools);
    }
    super::secrets::private_dir(state)?;
    super::tools::install(&state.join("bin"))?;
    found(&state.join("bin")).ok_or_else(|| anyhow::anyhow!("OpenShell install produced no tools"))
}

fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}
