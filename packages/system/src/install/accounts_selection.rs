//! Explicit adoption validates existing authority without provisioning or replacing it.
use super::{Backend, ProviderRecipe};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::BTreeSet;
#[path = "accounts_selection_receipt.rs"]
mod receipt;
#[cfg(test)]
pub(super) use receipt::fail_at;
pub(super) use receipt::{resolve, retain};

pub(super) fn identifier(
    value: Option<&String>,
    recipe: &ProviderRecipe,
) -> Result<Option<String>> {
    value
        .map(|id| {
            ensure!(
                recipe.kind == "tuara" && recipe.mode == "api",
                "Explicit Delivery account selection requires the Tuara API provider"
            );
            ensure!(
                uuid::Uuid::parse_str(id).is_ok_and(|value| value.to_string() == *id),
                "SYSTEM_DELIVERY_ACCOUNT_ID must be a canonical account UUID"
            );
            Ok(id.clone())
        })
        .transpose()
}

fn account<'a>(
    rows: &'a [Value],
    id: &str,
    owner: &str,
    recipe: &ProviderRecipe,
) -> Result<&'a Value> {
    let matching: Vec<_> = rows.iter().filter(|row| row["id"] == id).collect();
    ensure!(
        matching.len() == 1,
        "Selected Delivery account is missing, ungranted or ambiguous"
    );
    let row = matching[0];
    ensure!(
        row["owner_project"] == owner
            && row["provider"] == recipe.kind
            && row["auth_mode"] == recipe.mode
            && row["base_url"] == recipe.base_url,
        "Selected Delivery account owner or provider identity differs"
    );
    ensure!(
        row["state"] == "active"
            && row["authenticated"] == 1
            && row["credential_version"].as_u64().is_some_and(|v| v > 0)
            && (row["expires_at"].is_null()
                || row["expires_at"]
                    .as_i64()
                    .is_some_and(|v| v > chrono::Utc::now().timestamp())),
        "Selected Delivery account requires owner credential recovery"
    );
    Ok(row)
}

pub(super) fn preserve(
    backend: &impl Backend,
    projects: &[(String, String)],
    recipe: &ProviderRecipe,
    rows: &[Value],
    id: &str,
) -> Result<()> {
    let owner = &projects[0].1;
    account(rows, id, owner, recipe)?;
    for (_, project) in projects {
        if project != owner {
            let response = backend.call("account_list", &json!({"project":project}))?;
            let rows = response["accounts"]
                .as_array()
                .context("Delivery account inventory is unavailable")?;
            account(rows, id, owner, recipe)?;
        }
        let existing = backend
            .configuration(project)?
            .context("Selected Delivery account needs an explicitly configured project profile")?;
        profile(&existing, id, recipe)?;
    }
    Ok(())
}

fn profile(source: &str, id: &str, recipe: &ProviderRecipe) -> Result<()> {
    ensure!(
        source.len() <= 1024 * 1024,
        "Delivery project profile exceeds size bound"
    );
    let config: toml::Value = source
        .parse()
        .map_err(|_| anyhow::anyhow!("Invalid Delivery project profile"))?;
    let providers = config
        .get("providers")
        .and_then(toml::Value::as_table)
        .context("Delivery project providers missing")?;
    let executors = config
        .get("executors")
        .and_then(toml::Value::as_table)
        .context("Delivery project executors missing")?;
    let fallbacks = config
        .get("fallbacks")
        .map(|value| value.as_table().context("Invalid Delivery fallback table"))
        .transpose()?;
    for initial in ["planner", "worker", "reviewer", "native", "codex"] {
        let mut role = initial;
        let mut visited = BTreeSet::new();
        loop {
            ensure!(
                visited.insert(role),
                "Delivery project fallback cycle is unsupported"
            );
            let executor = executors.get(role).context(
                "Selected Delivery profile needs every coding role explicitly configured",
            )?;
            ensure!(executor.is_table(), "Invalid Delivery executor table");
            let provider_name = optional_string(executor, "provider")?.unwrap_or("default");
            let provider = providers
                .get(provider_name)
                .context("Selected Delivery profile references an unknown provider")?;
            validate_route(executor, provider, id, recipe)?;
            match fallbacks.and_then(|v| v.get(role)) {
                None => break,
                Some(next) => role = next.as_str().context("Invalid Delivery fallback role")?,
            }
        }
    }
    Ok(())
}

fn optional_string<'a>(value: &'a toml::Value, key: &str) -> Result<Option<&'a str>> {
    value
        .get(key)
        .map(|value| {
            value
                .as_str()
                .context("Invalid Delivery routing field type")
        })
        .transpose()
}

fn validate_route(
    executor: &toml::Value,
    provider: &toml::Value,
    id: &str,
    recipe: &ProviderRecipe,
) -> Result<()> {
    ensure!(provider.is_table(), "Invalid Delivery provider table");
    let role_account = optional_string(executor, "account")?;
    let provider_account = optional_string(provider, "account")?;
    let role_model = optional_string(executor, "model")?;
    let provider_model = optional_string(provider, "model")?;
    let string = |value: &toml::Value, key: &str| {
        value
            .get(key)
            .and_then(toml::Value::as_str)
            .map(str::to_owned)
    };
    ensure!(
        string(provider, "kind").as_deref() == Some(recipe.kind)
            && string(provider, "auth_mode").as_deref() == Some(recipe.mode)
            && string(provider, "base_url").as_deref() == Some(recipe.base_url)
            && string(provider, "api_key_env").as_deref() == Some(recipe.credential_env)
            && provider.get("stream").and_then(toml::Value::as_bool) == Some(false)
            && role_account.or(provider_account) == Some(id)
            && role_model.or(provider_model) == Some(recipe.model.as_str()),
        "Selected Delivery project role differs from the exact account and model recipe; configure it through Delivery before adoption"
    );
    for value in [provider, executor] {
        ensure!(
            value.get("program").is_none()
                && value
                    .get("extra_body")
                    .is_none_or(|v| v.as_table().is_some_and(|v| v.is_empty())),
            "Selected Delivery project role has unsupported execution overrides"
        );
    }
    Ok(())
}
