//! Local contributor storage and independent agent checkouts.
pub mod benchmark;
pub mod sandbox;
pub mod volume;

use anyhow::{Result, bail};
use std::path::Path;

pub fn run(args: &[String]) -> Result<()> {
    if args.len() == 2 && args[0] == "volume-edit-fstab" {
        return volume::edit_fstab(Path::new(&args[1]));
    }
    let report = match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["volume", "plan", state] => volume::plan(Path::new(state))?,
        ["volume", "create", state] => volume::create(Path::new(state))?,
        ["volume", "mount", state] => volume::mount(Path::new(state))?,
        ["volume", "unmount", state] => volume::unmount(Path::new(state))?,
        ["volume", "status", state] => volume::status(Path::new(state))?,
        ["sandbox", "create", root, name, source, revision] => {
            sandbox::create(Path::new(root), name, Path::new(source), revision)?
        }
        ["benchmark", baseline, root] => benchmark::run(Path::new(baseline), Path::new(root))?,
        _ => bail!("invalid development command; use system --help"),
    };
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}
