//! `read setup`: gathers what the server knows about this connection for
//! [`crate::agent_kit::setup`] — the client it is, its sign-in, and the project's repositories.
//!
//! The client comes from, in order: `?client=`, this request's MCP `clientInfo.name`, the
//! `clientInfo.name` this connection sent at `initialize` (kept in memory per connection, so a
//! request on another replica falls through), then the name its OAuth client registered with.

use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
};

use serde_json::Value;
use studio_core::agent_connect;
use uuid::Uuid;

use crate::{
    AppState,
    agent_access::{self, Grant},
    agent_kit::setup::{ClientFrom, Inputs},
    error::AppResult,
};

/// Connections remembered at most: a full map starts again, and then falls back to OAuth.
const REMEMBERED: usize = 10_000;

fn initialized() -> &'static Mutex<HashMap<Uuid, String>> {
    static NAMES: OnceLock<Mutex<HashMap<Uuid, String>>> = OnceLock::new();
    NAMES.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Remember the `clientInfo.name` a connection sent at `initialize`.
pub(super) fn remember(grant: Uuid, name: &str) {
    let name: String = name.chars().take(80).collect();
    if name.trim().is_empty() {
        return;
    }
    if let Ok(mut names) = initialized().lock() {
        if names.len() >= REMEMBERED && !names.contains_key(&grant) {
            names.clear();
        }
        names.insert(grant, name);
    }
}

fn remembered(grant: Uuid) -> Option<String> {
    initialized().lock().ok()?.get(&grant).cloned()
}

pub(super) async fn read(
    state: &AppState,
    grant: &Grant,
    args: &Value,
    client_info: Option<String>,
) -> AppResult<Value> {
    // `?client=` wins as given, even unknown: the agent said which client it is. Otherwise the
    // first source that names a supported client, else the first name seen.
    let query = args["client"]
        .as_str()
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(|c| (c.to_owned(), ClientFrom::Query));
    let client = match query {
        Some(found) => Some(found),
        None => {
            let mut seen: Vec<(String, ClientFrom)> = client_info
                .map(|name| (name, ClientFrom::ClientInfo))
                .into_iter()
                .chain(remembered(grant.id).map(|name| (name, ClientFrom::Initialize)))
                .collect();
            if !seen
                .iter()
                .any(|(name, _)| agent_connect::client_from_name(name).is_some())
            {
                match agent_access::client_name(state, &grant.client_id).await {
                    Ok(Some(name)) => seen.push((name, ClientFrom::OAuth)),
                    Ok(None) => {}
                    Err(error) => {
                        tracing::warn!(?error, "read setup could not read the OAuth client's name")
                    }
                }
            }
            seen.iter()
                .find(|(name, _)| agent_connect::client_from_name(name).is_some())
                .or_else(|| seen.first())
                .cloned()
        }
    };
    let (expires_at, source) = tokio::join!(
        agent_access::expires_at(state, grant.id),
        super::source::readiness(state, grant),
    );
    let expires_at = expires_at.unwrap_or_else(|error| {
        tracing::warn!(?error, "read setup could not read the sign-in's end");
        None
    });
    let repositories = match source {
        Ok(source) => Some(
            source["repositories"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
        ),
        Err(error) => {
            tracing::warn!(
                ?error,
                "read setup could not read the project's repositories"
            );
            None
        }
    };
    let remotes = match &args["remote"] {
        Value::Array(list) => list
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .take(20)
            .collect(),
        Value::String(one) => vec![one.clone()],
        _ => Vec::new(),
    };
    let inputs = Inputs {
        client,
        kit: args["kit"].as_str(),
        remotes,
        ends_soon: expires_at.is_some_and(|at| {
            at - chrono::Utc::now() <= chrono::Duration::days(super::tools::SIGN_IN_WARN_DAYS)
        }),
        expires_at,
        repositories,
    };
    Ok(crate::agent_kit::setup::result(
        crate::agent_kit::kit(state),
        &inputs,
    ))
}
