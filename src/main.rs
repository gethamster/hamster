mod local;
use anyhow::{Result, bail};
use std::{env, fs, path::Path};
use system_setup::{Client, Manifest};

fn run() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|s| s == "--help" || s == "-h") {
        println!(
            "system local <render|up|foundations|status|down> <foundry|local> <state-dir> [minimum-free-gib]\nsystem setup git <foundry|local> <state-dir>\nsystem setup <plan|apply|status> <manifest.json>\nsystem setup <local-plan|local-apply|local-status> <foundry|local> <state-dir> [execution|workspaces|storage|account-pool|all]\n\nSetup uses versioned Delivery APIs and a token file. Plan prints only operation IDs and kinds. Apply stops on uncertain operations; use status to reconcile."
        );
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("local") {
        if !(4..=5).contains(&args.len()) {
            bail!("local operation requires scope and state directory; use --help");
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
    let (action, manifest) = if let Some(action) = args[1].strip_prefix("local-") {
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
