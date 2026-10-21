//! Hash-only bridge grants retain operator additions across bootstrap reconciliation.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Config {
    projects: Vec<Grant>,
}
#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Grant {
    project_id: String,
    token_sha256: String,
}

fn decode(value: Value) -> Result<Config> {
    let config: Config = serde_json::from_value(value)
        .map_err(|_| anyhow::anyhow!("invalid hash-only bridge configuration"))?;
    ensure!(
        (1..=1024).contains(&config.projects.len()),
        "invalid bridge project count"
    );
    let mut seen = BTreeSet::new();
    for row in &config.projects {
        let id = &row.project_id;
        ensure!(
            !id.is_empty()
                && id.len() <= 128
                && id.as_bytes()[0].is_ascii_alphanumeric()
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                && seen.insert(id),
            "invalid or duplicate bridge project identity"
        );
        ensure!(
            row.token_sha256.len() == 64 && row.token_sha256.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid bridge credential hash"
        );
    }
    Ok(config)
}
pub(crate) fn parse(bytes: &[u8]) -> Result<Value> {
    let value = crate::component_catalog::wire::strict_json(bytes)?;
    decode(value.clone())?;
    Ok(value)
}
pub(crate) fn validate(value: &Value) -> Result<()> {
    decode(value.clone()).map(|_| ())
}

pub(super) fn reconcile(original: &str, expected: &str, identities: &Value) -> Result<String> {
    let previous = decode(parse(original.as_bytes())?)?;
    let mut desired = decode(parse(expected.as_bytes())?)?;
    let canonical: BTreeMap<_, _> = desired
        .projects
        .iter()
        .map(|row| (row.project_id.clone(), row.token_sha256.clone()))
        .collect();
    let mut seen = BTreeSet::new();
    let mut extras = Vec::new();
    for mut row in previous.projects.iter().map(|row| Grant {
        project_id: row.project_id.clone(),
        token_sha256: row.token_sha256.clone(),
    }) {
        if let Ok(id) = super::canonical(identities, &row.project_id) {
            row.project_id = id;
        }
        ensure!(
            seen.insert(row.project_id.clone()),
            "duplicate canonical bridge project identity"
        );
        if let Some(hash) = canonical.get(&row.project_id) {
            ensure!(
                row.token_sha256.eq_ignore_ascii_case(hash),
                "canonical bridge credential conflicts with its installation owner"
            );
        } else {
            extras.push(row);
        }
    }
    desired.projects.extend(extras);
    ensure!(
        desired.projects.len() <= 1024,
        "bridge project grant limit reached"
    );
    if previous == desired {
        return Ok(original.into());
    }
    Ok(serde_json::to_string_pretty(&desired)? + "\n")
}
