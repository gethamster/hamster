//! Local distribution runtime helpers; no shell evaluation or ambient credential forwarding.
mod build;
mod environment;
mod images;
mod native;
use anyhow::{Result, bail};
use serde_json::Value;

pub fn run(arguments: &[String]) -> Result<()> {
    let (command, tail) = arguments
        .split_first()
        .ok_or_else(|| anyhow::anyhow!("runtime command required"))?;
    match command.as_str() {
        "exec" => environment::exec(tail),
        "build-images" => {
            println!("{}", build_candidate(tail)?);
            Ok(())
        }
        "build-native" => {
            println!("{}", native::package(tail)?);
            Ok(())
        }
        "verify-native" => {
            println!("{}", images::verify_command(tail)?);
            Ok(())
        }
        _ => bail!("unknown runtime command"),
    }
}
pub fn build_candidate(arguments: &[String]) -> Result<Value> {
    build::candidate(arguments)
}

pub(super) fn options(
    arguments: &[String],
    allowed: &[&str],
) -> Result<std::collections::BTreeMap<String, String>> {
    anyhow::ensure!(
        arguments.len().is_multiple_of(2),
        "runtime options require values"
    );
    let mut result = std::collections::BTreeMap::new();
    for pair in arguments.as_chunks::<2>().0 {
        anyhow::ensure!(
            allowed.contains(&pair[0].as_str())
                && !result.contains_key(&pair[0])
                && !pair[1].is_empty(),
            "unknown, duplicate or empty runtime option"
        );
        result.insert(pair[0].clone(), pair[1].clone());
    }
    for option in allowed {
        anyhow::ensure!(
            result.contains_key(*option),
            "required runtime option missing: {option}"
        );
    }
    Ok(result)
}
#[cfg(test)]
mod tests;
