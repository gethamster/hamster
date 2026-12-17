mod finish;
mod local;
use anyhow::{Result, bail};
use std::{env, fs, io::IsTerminal, path::Path};
use system_setup::{Client, Manifest};

fn require_promotion_success(report: &serde_json::Value) -> Result<()> {
    anyhow::ensure!(
        report["state"] == "succeeded",
        "promotion did not succeed; inspect its receipt before retrying"
    );
    Ok(())
}

fn require_admission(report: &serde_json::Value) -> Result<()> {
    anyhow::ensure!(
        report["admitted"] == true,
        "artifact admission held; no resources deleted"
    );
    Ok(())
}

fn run() -> Result<()> {
    let mut args: Vec<String> = env::args().skip(1).collect();
    if args == ["--version"] {
        println!("system {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if args == ["--release-trust-sha384"] {
        println!("{}", system_setup::host_update::release_trust_sha384());
        return Ok(());
    }
    // Arguments after the runtime exec separator belong to the child process.
    if args.first().map(String::as_str) == Some("runtime")
        && args.get(1).map(String::as_str) == Some("exec")
    {
        return system_setup::runtime::run(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("dev") {
        return system_setup::dev::run(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("tracks") {
        println!(
            "{}",
            serde_json::to_string_pretty(&system_setup::release_tracks::run(&args[1..])?)?
        );
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("reconcile") {
        println!(
            "{}",
            serde_json::to_string_pretty(&system_setup::install::reconcile(&args[1..])?)?
        );
        return Ok(());
    }
    if args.is_empty() || args.iter().any(|s| s == "--help" || s == "-h") {
        print!("{}", include_str!("help.txt"));
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("install") {
        system_setup::install::platform_telemetry::install_choice(&mut args)?;
    }
    if args.first().map(String::as_str) == Some("telemetry") {
        println!(
            "{}",
            serde_json::to_string_pretty(&system_setup::install::platform_telemetry::command(
                &args[1..]
            )?)?
        );
        return Ok(());
    }
    system_setup::host_update::dispatch_native(&args)?;
    if args.first().map(String::as_str) == Some("runtime") {
        return system_setup::runtime::run(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("host") {
        let report = system_setup::native_host::run(&args[1..])?;
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("update") {
        let report = system_setup::host_update::run(&args[1..])?;
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("sandbox") {
        let report = system_setup::native_sandbox::run(&args[1..])?;
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("native") {
        let report = system_setup::native_profile::run(&args[1..])?;
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    // `system signals on|off`: Signals telemetry (ClickHouse, ClickStack, MongoDB).
    if args.first().map(String::as_str) == Some("signals") {
        let action = match args.get(1).map(String::as_str) {
            Some("on") => "signals-on",
            Some("off") => "signals-off",
            _ => bail!("usage: system signals on|off"),
        };
        let mut forwarded = vec![action.to_owned()];
        forwarded.extend(args[2..].iter().cloned());
        let report = system_setup::install::run(&forwarded)?;
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    if args
        .first()
        .is_some_and(|action| matches!(action.as_str(), "install" | "start" | "stop" | "status"))
    {
        let report = match system_setup::native_host::maybe_run(&args)? {
            Some(report) => report,
            None => system_setup::install::run(&args)?,
        };
        // A person at a terminal gets the summary; scripts still get the JSON report.
        let summary_only = args[0] == "install"
            && report
                .get("studioUrl")
                .is_some_and(serde_json::Value::is_string)
            && std::io::stdout().is_terminal();
        if !summary_only {
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        if args[0] == "install" {
            finish::installed(&report);
        } else if let Some(url) = report.get("studioUrl").and_then(serde_json::Value::as_str) {
            eprintln!("Studio: {url}");
        }
        return Ok(());
    }
    if args.len() == 3 && args[0] == "resources" && args[1] == "export" {
        system_setup::resources::export(Path::new(&args[2]))?;
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("local") {
        if !(4..=5).contains(&args.len()) {
            bail!("local operation requires scope and state directory; use --help");
        }
        if args[1] == "init" {
            if args.len() != 4 {
                bail!("init requires scope and state directory");
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&system_setup::bootstrap::init::initialize(
                    &args[2],
                    Path::new(&args[3])
                )?)?
            );
            return Ok(());
        }
        if args[1] == "artifact-admission" {
            if args.len() != 4 {
                bail!("artifact admission requires scope and state directory");
            }
            let report =
                system_setup::promotion::artifact_admission(&args[2], Path::new(&args[3]))?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            require_admission(&report)?;
            return Ok(());
        }
        if args[1] == "probe-sandbox" {
            if args.len() != 4 {
                bail!("sandbox probe requires scope and state directory");
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&system_setup::bootstrap::probe::probe(
                    &args[2],
                    Path::new(&args[3])
                )?)?
            );
            return Ok(());
        }
        let minimum = args
            .get(4)
            .map(|value| value.parse::<u64>())
            .transpose()
            .map_err(|_| anyhow::anyhow!("invalid minimum free space"))?
            .unwrap_or(4);
        let result = system_setup::bootstrap::runtime::run(
            &args[1],
            &args[2],
            Path::new(&args[3]),
            minimum,
        )?;
        println!("{}", serde_json::to_string_pretty(&result)?);
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("build") {
        if args.len() != 2 {
            bail!("build requires a request JSON path; use --help");
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&system_setup::build::run(Path::new(&args[1]))?)?
        );
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("promote") {
        if args.len() != 2 {
            bail!("promote requires a request JSON path; use --help");
        }
        let report = system_setup::promotion::run(Path::new(&args[1]))?;
        println!("{}", serde_json::to_string_pretty(&report)?);
        require_promotion_success(&report)?;
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("cluster") {
        println!(
            "{}",
            serde_json::to_string_pretty(&system_setup::cluster::run(&args[1..])?)?
        );
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("acceptance") {
        if args.get(1).map(String::as_str) == Some("local")
            && args.get(2).map(String::as_str) == Some("faults")
        {
            if args.len() != 7 || args[3] != "--state-dir" || args[5] != "--key" {
                bail!("faults requires --state-dir <path> --key <id>");
            }
            let report = system_setup::faults::run(Path::new(&args[4]), &args[6])?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            if report["verified"] != true {
                bail!("fault suite has unresolved checks; inspect its receipt");
            }
            return Ok(());
        }
        let report = match args.get(1).map(String::as_str) {
            Some("browser") if args.len() == 4 => {
                system_setup::acceptance::browser::run(&args[2], Path::new(&args[3]))?
            }
            Some("git") if args.len() == 6 => system_setup::acceptance::git::run(
                &args[2],
                Path::new(&args[3]),
                Path::new(&args[4]),
                Path::new(&args[5]),
            )?,
            Some("examples") if args.len() == 3 => {
                system_setup::acceptance::examples::run(Path::new(&args[2]))?
            }
            _ => system_setup::acceptance::run(&args[1..])?,
        };
        println!("{}", serde_json::to_string_pretty(&report)?);
        if report.get("verified") == Some(&serde_json::Value::Bool(false)) {
            bail!("acceptance checks failed");
        }
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("clickstack-canary") {
        if !(3..=4).contains(&args.len()) || (args.len() == 4 && args[3] != "--bootstrap") {
            bail!(
                "clickstack-canary requires origin, private config path, and optional --bootstrap"
            );
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&system_setup::clickstack::run(
                &args[1],
                Path::new(&args[2]),
                args.len() == 4
            )?)?
        );
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("storage-canary") {
        if args.len() != 3 {
            bail!(
                "storage-canary requires workspace and output path; allocates 30 GiB in disposable storage"
            );
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&system_setup::storage_canary::run(
                Path::new(&args[1]),
                Path::new(&args[2])
            )?)?
        );
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("setup")
        && args.get(1).is_some_and(|action| {
            ["component-connection-enroll", "component-connection-status"]
                .contains(&action.as_str())
        })
    {
        if args.len() != 5 {
            bail!(
                "component connection requires action, studio, state directory and one owning slug; use --help"
            );
        }
        let action = if args[1] == "component-connection-enroll" {
            "enroll"
        } else {
            "status"
        };
        let report = system_setup::install::component_connections::run(
            action,
            &args[2],
            Path::new(&args[3]),
            &args[4],
        )?;
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("setup")
        && args.get(1).map(String::as_str) == Some("git")
    {
        if args.len() != 4 {
            bail!("Git setup requires scope and state directory; use --help");
        }
        let result = system_setup::git_setup::register(&args[2], Path::new(&args[3]))?;
        println!("{}", serde_json::to_string_pretty(&result)?);
        return Ok(());
    }
    if args.first().map(String::as_str) != Some("setup") || args.len() < 3 {
        bail!("invalid arguments; use --help");
    }
    let (action, manifest) = if let Some(action) = args[1].strip_prefix("component-") {
        if args.len() < 5 || !["plan", "apply", "status"].contains(&action) {
            bail!(
                "component setup requires action, studio, state directory and selected slugs; use --help"
            );
        }
        (
            action,
            system_setup::component_catalog::manifest_for(
                &args[2],
                Path::new(&args[3]),
                &args[4..],
            )?,
        )
    } else if let Some(action) = args[1].strip_prefix("local-") {
        if !(4..=5).contains(&args.len()) {
            bail!("local setup requires scope and state directory; use --help");
        }
        (
            action,
            local::manifest_for(
                &args[2],
                Path::new(&args[3]),
                args.get(4).map(String::as_str).unwrap_or("all"),
            )?,
        )
    } else {
        if args.len() != 3 {
            bail!("setup requires a manifest path; use --help");
        }
        let path = Path::new(&args[2]);
        let bytes = fs::read(path).map_err(|_| anyhow::anyhow!("cannot read setup manifest"))?;
        let mut manifest: Manifest = serde_json::from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("invalid setup manifest"))?;
        if manifest.token_file.is_relative() {
            manifest.token_file = path
                .parent()
                .unwrap_or(Path::new("."))
                .join(manifest.token_file);
        }
        (args[1].as_str(), manifest)
    };
    let reports = match action {
        "plan" => system_setup::plan(&manifest)?,
        "apply" => Client::new(&manifest)?.apply(&manifest)?,
        "status" => Client::new(&manifest)?.status(&manifest)?,
        _ => bail!("unknown setup action; use --help"),
    };
    println!("{}", serde_json::to_string_pretty(&reports)?);
    Ok(())
}
fn main() {
    if let Err(error) = run() {
        eprintln!("system: {error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn denied_admission_cannot_exit_successfully() {
        assert!(super::require_admission(&serde_json::json!({"admitted":false})).is_err());
        assert!(super::require_admission(&serde_json::json!({})).is_err());
        assert!(super::require_admission(&serde_json::json!({"admitted":true})).is_ok());
    }
    #[test]
    fn promotion_failure_cannot_exit_successfully() {
        for state in ["pending", "retryable_failure", "failed", "unknown"] {
            assert!(super::require_promotion_success(&serde_json::json!({"state":state})).is_err());
        }
        assert!(
            super::require_promotion_success(&serde_json::json!({"state":"succeeded"})).is_ok()
        );
    }
}
