//! Each member's own coding subscriptions for their thread minions (ADR 0006),
//! adapted from ax-bridge's credential pages. A Claude `claude setup-token` token
//! becomes a host-side OpenShell provider, so sandboxes only see a placeholder.
//! A Codex ChatGPT `auth.json` is kept owner-only on the host and uploaded once
//! into each new thread sandbox, because Codex refreshes its own tokens.
//! Stored values are never returned, logged or placed on a command line.
//! The routes are available only where the installation configures a store.
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{
    Json, Router,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, put},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Stdio,
    sync::OnceLock,
    time::SystemTime,
};
use tokio::{process::Command, sync::Mutex};
use uuid::Uuid;

const TOKEN_PREFIX: &str = "sk-ant-oat01-";
const MAX_AUTH_JSON: usize = 32 * 1024;
const CODEX_FILE: &str = "codex-auth.json";
/// Records when the Claude provider was last saved; the token stays in the gateway.
const CLAUDE_MARKER: &str = "claude-subscription";

/// Where this installation keeps member subscriptions: an OpenShell gateway for
/// Claude and an owner-only host directory for Codex sign-ins.
struct Store {
    cli: PathBuf,
    gateway: String,
    openshell_home: PathBuf,
    credentials: PathBuf,
    /// Serializes provider changes so a replace never races a second save.
    writes: Mutex<()>,
}

impl Store {
    fn from_env() -> Option<Self> {
        let var = |name| studio_core::env::var_os(name).filter(|v| !v.is_empty());
        Some(Self {
            cli: var("STUDIO_CODING_OPENSHELL_CLI")?.into(),
            gateway: studio_core::env::var("STUDIO_CODING_OPENSHELL_GATEWAY").ok()?,
            openshell_home: var("STUDIO_CODING_OPENSHELL_HOME")?.into(),
            credentials: var("STUDIO_CODING_CREDENTIALS_DIR")?.into(),
            writes: Mutex::new(()),
        })
    }

    async fn openshell(&self, args: &[&str], token: Option<&str>) -> AppResult<String> {
        let mut command = Command::new(&self.cli);
        command
            .args(["--color", "never", "-g", &self.gateway])
            .args(args)
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("XDG_CONFIG_HOME", self.openshell_home.join("config"))
            .env("XDG_STATE_HOME", self.openshell_home.join("state"))
            .env("OPENSHELL_LOCAL_TLS_DIR", self.openshell_home.join("tls"))
            .stdin(Stdio::null());
        // The CLI resolves `--credential NAME` from its environment, never argv.
        if let Some(token) = token {
            command.env("CLAUDE_CODE_OAUTH_TOKEN", token);
        }
        let output = command.output().await.map_err(|error| {
            tracing::error!(%error, "running openshell failed");
            unavailable()
        })?;
        if !output.status.success() {
            tracing::error!(
                command = args.first().copied().unwrap_or_default(),
                stderr = %String::from_utf8_lossy(&output.stderr).trim(),
                "openshell provider command failed"
            );
            return Err(unavailable());
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    async fn has_provider(&self, name: &str) -> AppResult<bool> {
        let listed = self.openshell(&["provider", "list"], None).await?;
        Ok(listed
            .lines()
            .any(|line| line.split_whitespace().next() == Some(name)))
    }

    fn member_dir(&self, member: Uuid) -> PathBuf {
        self.credentials.join(member.to_string())
    }
}

fn store() -> Option<&'static Store> {
    static STORE: OnceLock<Option<Store>> = OnceLock::new();
    STORE.get_or_init(Store::from_env).as_ref()
}

fn configured() -> AppResult<&'static Store> {
    store().ok_or_else(|| {
        AppError::Unavailable(
            "Coding subscriptions are not configured on this installation.".into(),
        )
    })
}

fn unavailable() -> AppError {
    AppError::Unavailable("Storing the subscription failed. Try again.".into())
}

/// The provider name the thread-minion owner attaches for this member.
pub fn claude_provider(member: Uuid) -> String {
    format!("claude-sub-{}", &member.simple().to_string()[..12])
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/coding-subscriptions", get(status))
        .route(
            "/api/v1/coding-subscriptions/claude",
            put(save_claude).delete(remove_claude),
        )
        .route(
            "/api/v1/coding-subscriptions/codex",
            put(save_codex).delete(remove_codex),
        )
}

fn no_store(value: Value) -> Response {
    let mut response = Json(value).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
}

fn saved_at(path: &Path) -> Option<String> {
    let modified: SystemTime = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(chrono::DateTime::<chrono::Utc>::from(modified).to_rfc3339())
}

async fn status(user: CurrentUser) -> AppResult<Response> {
    let Some(store) = store() else {
        return Ok(no_store(json!({"configured":false})));
    };
    let dir = store.member_dir(user.user_id);
    let claude = store.has_provider(&claude_provider(user.user_id)).await?;
    let codex = dir.join(CODEX_FILE);
    Ok(no_store(json!({
        "configured": true,
        "claude": {"connected": claude, "savedAt": claude.then(|| saved_at(&dir.join(CLAUDE_MARKER))).flatten()},
        "codex": {"connected": codex.is_file(), "savedAt": saved_at(&codex)},
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ClaudeToken {
    token: String,
}

async fn save_claude(user: CurrentUser, Json(body): Json<ClaudeToken>) -> AppResult<StatusCode> {
    let store = configured()?;
    let token = valid_token(&body.token).map_err(|m| AppError::Invalid(m.into()))?;
    let name = claude_provider(user.user_id);
    let _guard = store.writes.lock().await;
    // Updating in place keeps sandboxes that already attach the provider working.
    if store.has_provider(&name).await? {
        store
            .openshell(
                &[
                    "provider",
                    "update",
                    &name,
                    "--credential",
                    "CLAUDE_CODE_OAUTH_TOKEN",
                ],
                Some(token),
            )
            .await?;
    } else {
        store
            .openshell(
                &[
                    "provider",
                    "create",
                    "--name",
                    &name,
                    "--type",
                    "claude-subscription",
                    "--credential",
                    "CLAUDE_CODE_OAUTH_TOKEN",
                ],
                Some(token),
            )
            .await?;
    }
    write_private(&store.member_dir(user.user_id), CLAUDE_MARKER, b"")?;
    tracing::info!(member = %user.user_id, "stored Claude subscription");
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_claude(user: CurrentUser) -> AppResult<StatusCode> {
    let store = configured()?;
    let name = claude_provider(user.user_id);
    let _guard = store.writes.lock().await;
    if store.has_provider(&name).await? {
        store
            .openshell(&["provider", "delete", &name], None)
            .await?;
    }
    remove_file(&store.member_dir(user.user_id).join(CLAUDE_MARKER))?;
    tracing::info!(member = %user.user_id, "removed Claude subscription");
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CodexSignIn {
    auth_json: String,
}

async fn save_codex(user: CurrentUser, Json(body): Json<CodexSignIn>) -> AppResult<StatusCode> {
    let store = configured()?;
    let auth_json = valid_auth_json(&body.auth_json).map_err(|m| AppError::Invalid(m.into()))?;
    write_private(
        &store.member_dir(user.user_id),
        CODEX_FILE,
        auth_json.as_bytes(),
    )?;
    tracing::info!(member = %user.user_id, "stored Codex sign-in");
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_codex(user: CurrentUser) -> AppResult<StatusCode> {
    let store = configured()?;
    remove_file(&store.member_dir(user.user_id).join(CODEX_FILE))?;
    tracing::info!(member = %user.user_id, "removed Codex sign-in");
    Ok(StatusCode::NO_CONTENT)
}

/// Writes owner-only through a temporary file so readers never see a partial value.
fn write_private(dir: &Path, name: &str, bytes: &[u8]) -> AppResult<()> {
    let write = || -> std::io::Result<()> {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        let staged = dir.join(format!(".{name}.tmp"));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&staged)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&staged, dir.join(name))
    };
    write().map_err(|error| {
        tracing::error!(%error, "writing a member credential failed");
        unavailable()
    })
}

fn remove_file(path: &Path) -> AppResult<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            tracing::error!(%error, "removing a member credential failed");
            Err(unavailable())
        }
        _ => Ok(()),
    }
}

fn valid_token(raw: &str) -> Result<&str, &'static str> {
    let token = raw.trim();
    if !token.starts_with(TOKEN_PREFIX) {
        return Err(
            "That isn't a Claude Code token: it should start with sk-ant-oat01-. Run claude setup-token to get one.",
        );
    }
    if !(40..=400).contains(&token.len())
        || !token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(
            "That token looks truncated or has extra characters. Copy it again from claude setup-token.",
        );
    }
    Ok(token)
}

/// A ChatGPT sign-in, compacted: an object whose `tokens` carry access and refresh tokens.
fn valid_auth_json(raw: &str) -> Result<String, &'static str> {
    if raw.len() > MAX_AUTH_JSON {
        return Err("That's too large to be a Codex auth.json.");
    }
    let Ok(value) = serde_json::from_str::<Value>(raw.trim()) else {
        return Err("That isn't valid JSON. Paste the whole contents of auth.json.");
    };
    let tokens = &value["tokens"];
    let has = |key: &str| tokens[key].as_str().is_some_and(|t| !t.is_empty());
    if !(has("access_token") && has("refresh_token")) {
        return Err(
            "That auth.json has no ChatGPT sign-in. Run codex login and choose Sign in with ChatGPT.",
        );
    }
    serde_json::to_string(&value).map_err(|_| "That auth.json couldn't be read.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_claude_code_tokens_are_accepted() {
        let good = format!("{TOKEN_PREFIX}{}", "a".repeat(80));
        assert_eq!(valid_token(&format!("  {good}\n")), Ok(good.as_str()));
        assert!(valid_token("sk-ant-api03-abcdef").is_err());
        assert!(valid_token(&format!("{TOKEN_PREFIX}short")).is_err());
        assert!(valid_token(&format!("{good} extra")).is_err());
    }

    #[test]
    fn only_chatgpt_sign_ins_are_accepted() {
        let good = r#" {"auth_mode":"chatgpt","tokens":{"access_token":"a","refresh_token":"r"}} "#;
        let stored = valid_auth_json(good).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&stored).unwrap()["tokens"]["refresh_token"],
            "r"
        );
        assert!(valid_auth_json(r#"{"OPENAI_API_KEY":"sk-x"}"#).is_err());
        assert!(valid_auth_json(r#"{"tokens":{"access_token":"a","refresh_token":""}}"#).is_err());
        assert!(valid_auth_json("not json").is_err());
        assert!(valid_auth_json(&"x".repeat(MAX_AUTH_JSON + 1)).is_err());
    }

    #[test]
    fn provider_name_matches_the_thread_minion_owner() {
        let member = Uuid::parse_str("0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0").unwrap();
        // The minion owner attaches 'claude-sub-' + the first 12 hex digits of the actor ID.
        assert_eq!(claude_provider(member), "claude-sub-0f1e2d3c4b5a");
    }

    #[test]
    fn private_writes_are_owner_only_and_replace_atomically() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("member");
        write_private(&dir, CODEX_FILE, b"one").unwrap();
        write_private(&dir, CODEX_FILE, b"two").unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(std::fs::read(dir.join(CODEX_FILE)).unwrap(), b"two");
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&dir.join(CODEX_FILE)), 0o600);
        remove_file(&dir.join(CODEX_FILE)).unwrap();
        remove_file(&dir.join(CODEX_FILE)).unwrap();
    }
}
