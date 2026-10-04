//! Minimal worker entry point. All control-plane input arrives on stdin.
use anyhow::{Result, ensure};
use serde_json::Value;
use std::io::Read;
fn execute() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("native-build") {
        return system_setup::native_build::run(&args[1..]);
    }
    if args == ["--help"] {
        println!("Usage: system-worker publish (JSON request on stdin)");
        return Ok(());
    }
    ensure!(args == ["publish"], "usage: system-worker publish");
    let mut input = Vec::new();
    std::io::stdin()
        .take(1024 * 1024 + 1)
        .read_to_end(&mut input)?;
    ensure!(
        input.len() <= 1024 * 1024,
        "worker request exceeds size limit"
    );
    let request: Value =
        serde_json::from_slice(&input).map_err(|_| anyhow::anyhow!("invalid worker request"))?;
    let result = system_setup::worker_publish::run(request)?;
    println!("{}", serde_json::to_string(&result)?);
    Ok(())
}
fn main() {
    if execute().is_err() {
        eprintln!("Sandbox artifact publication failed; inspect scoped build state");
        std::process::exit(1)
    }
}
