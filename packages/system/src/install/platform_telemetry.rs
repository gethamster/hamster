use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{self, IsTerminal, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

pub(crate) const STATE: &str = "data/platform-telemetry";

fn host_state() -> Result<Option<PathBuf>> {
    let config = Path::new("/etc/system/host.json");
    if cfg!(target_os = "linux") && config.is_file() {
        return Ok(Some(crate::native_host::Config::read(config)?.state_dir));
    }
    Ok(None)
}

fn choice(value: &str) -> Result<bool> {
    match value {
        "yes" => Ok(true),
        "no" => Ok(false),
        _ => bail!("product telemetry choice must be yes or no"),
    }
}

fn preference(state: &Path) -> Result<bool> {
    let path = crate::native_profile::paths::under(state, &format!("{STATE}/reporting"))?;
    match fs::read_to_string(path) {
        Ok(value) => choice(value.trim()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error.into()),
    }
}

fn set(state: &Path, enabled: bool) -> Result<()> {
    let directory = crate::native_profile::paths::under(state, STATE)?;
    fs::create_dir_all(&directory)?;
    let mut temporary = tempfile::NamedTempFile::new_in(&directory)?;
    // On managed Linux hosts the operator writes as root and Studio reads as system.
    temporary
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o644))?;
    writeln!(temporary, "{}", if enabled { "yes" } else { "no" })?;
    temporary.as_file().sync_all()?;
    temporary.persist(directory.join("reporting"))?;
    File::open(directory)?.sync_all()?;
    Ok(())
}

pub fn install_choice(args: &mut Vec<String>) -> Result<()> {
    let mut selection = None;
    let mut index = 1;
    if args
        .get(1)
        .is_some_and(|profile| ["native", "docker", "cloud"].contains(&profile.as_str()))
    {
        index += 1;
    }
    while index < args.len() {
        let flag = &args[index];
        let value = args
            .get(index + 1)
            .with_context(|| format!("missing value for {flag}"))?;
        if flag == "--product-telemetry" {
            ensure!(selection.is_none(), "duplicate product telemetry choice");
            selection = Some(choice(value)?);
            args.drain(index..index + 2);
        } else {
            index += 2;
        }
    }
    let profile = args.get(1).map(String::as_str);
    if profile == Some("docker") {
        return Ok(());
    }
    let state = if let Some(state) = host_state()? {
        ensure!(
            args.len() == 1,
            "native host lifecycle accepts no portable installation options"
        );
        state
    } else {
        let mut portable = args.clone();
        if matches!(profile, Some("native" | "cloud")) {
            portable.remove(1);
        }
        super::parse(&portable)?.1.state
    };
    if selection.is_none()
        && io::stdin().is_terminal()
        && io::stdout().is_terminal()
        && ![
            "installation.json",
            "installation-profile.json",
            "host-catalog.json",
            "cloud-install.json",
        ]
        .iter()
        .any(|name| state.join(name).exists())
    {
        loop {
            eprint!("Share aggregate platform usage and errors with Hamster? [Y/n] ");
            io::stderr().flush()?;
            let mut answer = String::new();
            io::stdin().read_line(&mut answer)?;
            match answer.trim().to_ascii_lowercase().as_str() {
                "" | "y" | "yes" => {
                    selection = Some(true);
                    break;
                }
                "n" | "no" => {
                    selection = Some(false);
                    break;
                }
                _ => eprintln!("Enter yes or no."),
            }
        }
    }
    if let Some(enabled) = selection {
        let state = crate::native_profile::paths::state(&state, !state.exists())?;
        if preference(&state)? != enabled {
            set(&state, enabled)?;
        }
    }
    Ok(())
}

pub fn command(args: &[String]) -> Result<Value> {
    let action = args
        .first()
        .map(String::as_str)
        .context("use system telemetry status|enable|disable")?;
    ensure!(
        matches!(action, "status" | "enable" | "disable"),
        "use system telemetry status|enable|disable"
    );
    let flags = &args[1..];
    ensure!(
        flags
            .chunks(2)
            .all(|pair| pair.len() == 2 && matches!(pair[0].as_str(), "--state-dir" | "--scope")),
        "telemetry accepts --state-dir PATH or --scope SCOPE",
    );
    let state = if flags.is_empty()
        && let Some(state) = host_state()?
    {
        state
    } else {
        let mut portable = vec!["status".to_owned()];
        portable.extend_from_slice(flags);
        super::parse(&portable)?.1.state
    };
    let state = crate::native_profile::paths::state(&state, false)?;
    let previous = preference(&state)?;
    let enabled = match action {
        "enable" => true,
        "disable" => false,
        _ => previous,
    };
    if enabled != previous {
        set(&state, enabled)?;
    }
    Ok(json!({ "enabled": enabled }))
}
