//! Optional first-run guidance. These reads never start work or contact a provider.
use crate::{AppState, auth::CurrentUser, error::AppResult};
use axum::{
    Json,
    extract::{Path, State},
};
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) async fn get(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    state
        .authz
        .check(user.user_id, org, project, "read")
        .await?;
    let provider = super::readiness::source_kind(&state.pool, org, project).await?;
    let clients: Vec<(String, Option<String>, Option<Vec<String>>)> = sqlx::query_as(
        "SELECT DISTINCT c.client_id,r.name,r.redirect_uris FROM agent_connections c
         LEFT JOIN agent_oauth_registrations r ON r.client_id=c.client_id
         WHERE c.actor_id=$1 AND c.org_id=$2 AND c.revoked_at IS NULL
           AND c.expires_at>now() AND c.last_used_at IS NOT NULL",
    )
    .bind(user.user_id)
    .bind(org)
    .fetch_all(&state.pool)
    .await?;
    let local_agent = clients.iter().any(|(id, name, redirects)| {
        if let Some(client) = state
            .config
            .agent_oauth_clients
            .iter()
            .find(|c| c.client_id == *id)
        {
            return local_client(&client.name, &client.redirect_uris);
        }
        local_client(
            name.as_deref().unwrap_or(id),
            redirects.as_deref().unwrap_or_default(),
        )
    });
    let mut result = json!({
        "sourceConnected": provider.is_some(),
        "ourGitAvailable": super::our_git::configured_base().is_some(),
        "ourGitCreationAvailable": super::agent::creation_available(),
        "localAgentConnected": local_agent,
    });
    super::readiness::with_subscription(&state.pool, org, user.user_id, &mut result).await?;
    Ok(Json(result))
}

// A web-chat connection is not evidence of a coding agent. Use OAuth client metadata,
// never the connection's editable label. Loopback callbacks also cover custom local agents.
fn local_client(name: &str, redirects: &[String]) -> bool {
    let name = name.to_ascii_lowercase();
    let words: Vec<_> = name.split(|c: char| !c.is_alphanumeric()).collect();
    words.contains(&"codex")
        || words.contains(&"cursor")
        || words.contains(&"antigravity")
        || words.contains(&"capy")
        || words.contains(&"omp")
        || (words.contains(&"claude") && words.contains(&"code"))
        || redirects.iter().any(|redirect| {
            url::Url::parse(redirect).ok().is_some_and(|url| {
                matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
            })
        })
}

#[cfg(test)]
mod tests {
    use super::local_client;
    #[test]
    fn coding_clients_and_local_callbacks_count_but_web_chat_does_not() {
        for name in [
            "Claude Code",
            "codex",
            "Cursor",
            "Antigravity",
            "Capy",
            "omp",
        ] {
            assert!(local_client(name, &[]));
        }
        for name in ["Claude", "ChatGPT", "OpenAI", "Slack", "Grok", "other"] {
            assert!(!local_client(name, &[]));
        }
        assert!(local_client(
            "My local agent",
            &["http://127.0.0.1:7890/callback".into()]
        ));
        assert!(!local_client(
            "My agent",
            &["https://localhost.example/callback".into()]
        ));
    }
}
