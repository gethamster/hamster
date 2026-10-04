use anyhow::{Context, Result, bail, ensure};
use std::{collections::BTreeMap, fs, process::Command};
fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .enumerate()
            .all(|(i, b)| b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit()))
}
fn literal(value: &str) -> Result<String> {
    if !value.starts_with(['\'', '"']) {
        return Ok(value.into());
    }
    let mut quote = None;
    let mut escaped = false;
    let mut ended = false;
    let mut escaped_in_double = false;
    let mut output = String::new();
    for character in value.chars() {
        if escaped {
            if escaped_in_double && !['\\', '\"'].contains(&character) {
                output.push('\\');
            }
            output.push(character);
            escaped = false;
            escaped_in_double = false;
            continue;
        }
        match quote {
            Some('\'') if character == '\'' => quote = None,
            Some('\'') => output.push(character),
            Some('"') if character == '"' => quote = None,
            Some('"') if character == '\\' => {
                escaped = true;
                escaped_in_double = true;
            }
            Some('"') => output.push(character),
            None if character == '#' => break,
            None if character.is_whitespace() => ended = true,
            None if ended => bail!("quoted environment value contains multiple words"),
            None if character == '\'' || character == '"' => quote = Some(character),
            None if character == '\\' => escaped = true,
            None => output.push(character),
            _ => unreachable!(),
        }
    }
    ensure!(
        quote.is_none() && !escaped,
        "unterminated quoted environment value"
    );
    Ok(output)
}
pub(super) fn parse(text: &str, raw: bool) -> Result<BTreeMap<String, String>> {
    ensure!(
        text.len() <= 1_048_576 && !text.contains('\0'),
        "environment file is invalid or exceeds bound"
    );
    let mut result = BTreeMap::new();
    for line in text.lines() {
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let line = if raw { line } else { line.trim() };
        let (key, value) = line.split_once('=').context("invalid environment record")?;
        ensure!(valid_key(key), "invalid environment key");
        result.insert(key.into(), if raw { value.into() } else { literal(value)? });
    }
    Ok(result)
}
pub(super) fn scoped_environment(
    sources: &[String],
    ambient: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>> {
    let mut values: BTreeMap<_, _> = ambient
        .iter()
        .filter(|(key, _)| ["PATH", "HOME", "SSL_CERT_FILE"].contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    for source in sources {
        let (mode, value) = source
            .split_once(':')
            .context("invalid environment source")?;
        match mode {
            "set" => {
                let (key, value) = value
                    .split_once('=')
                    .context("invalid environment assignment")?;
                ensure!(
                    valid_key(key) && !value.contains('\0'),
                    "invalid environment assignment"
                );
                values.insert(key.into(), value.into());
            }
            "raw" | "shell" => {
                values.extend(parse(
                    &fs::read_to_string(value).context("cannot read child environment")?,
                    mode == "raw",
                )?);
            }
            _ => bail!("unknown environment source mode"),
        }
    }
    Ok(values)
}
pub(super) fn exec(arguments: &[String]) -> Result<()> {
    let boundary = arguments
        .iter()
        .position(|argument| argument == "--")
        .context("runtime exec requires command separator")?;
    let command = arguments
        .get(boundary + 1)
        .filter(|value| !value.is_empty())
        .context("runtime exec requires executable")?;
    let values = scoped_environment(&arguments[..boundary], &std::env::vars().collect())?;
    let mut process = Command::new(command);
    process
        .args(&arguments[boundary + 2..])
        .env_clear()
        .envs(values);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(process.exec()).context("cannot execute child runtime")
    }
    #[cfg(not(unix))]
    {
        let _ = process;
        bail!("runtime exec requires Unix process replacement")
    }
}
