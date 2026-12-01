//! The client values subscription sign-in sends as Claude Code and Codex.
//!
//! Studio's "sign in with your Claude or ChatGPT subscription" makes the same OAuth
//! requests those clients make (`oauth_claude.rs`, `oauth_codex.rs`), so the provider
//! issues the same kind of token. Both are public PKCE clients: their client ids are
//! published in the clients themselves and are not secrets.
//!
//! Every value can be overridden by the environment variable named beside it, read once
//! when Studio first uses it. An unset or empty variable keeps the default, which is the
//! value the named client version sends. When a provider changes its sign-in, copy the new
//! values from that client here (or set the variable until a release does).
use std::sync::LazyLock;

/// Claude subscription sign-in, as `claude setup-token` makes it.
pub(super) struct ClaudeCode {
    /// The page the member opens to sign in. `STUDIO_CLAUDE_CODE_AUTHORIZE_URL`.
    pub(super) authorize_url: String,
    /// Where Studio exchanges the pasted code for a token. `STUDIO_CLAUDE_CODE_TOKEN_URL`.
    pub(super) token_url: String,
    /// The page that shows the member the code to paste, instead of redirecting to a
    /// loopback listener. `STUDIO_CLAUDE_CODE_REDIRECT_URI`.
    pub(super) redirect_uri: String,
    /// Claude Code's public OAuth client id. `STUDIO_CLAUDE_CODE_CLIENT_ID`.
    pub(super) client_id: String,
    /// The access asked for: inference only. `STUDIO_CLAUDE_CODE_SCOPE`.
    pub(super) scope: String,
    /// The user agent of the token request; the CLI posts with axios, which names itself.
    /// `STUDIO_CLAUDE_CODE_USER_AGENT`.
    pub(super) user_agent: String,
}

/// Codex subscription sign-in, as the Codex device-code login makes it.
pub(super) struct Codex {
    /// OpenAI's sign-in service: device codes, the member's code page and the token
    /// exchange all live under it. Codex also records it in `auth.json`.
    /// `STUDIO_CODEX_ISSUER`.
    pub(super) issuer: String,
    /// Codex's public OAuth client id, sent at sign-in and saved with the provider so
    /// the token can be refreshed. `STUDIO_CODEX_CLIENT_ID`.
    pub(super) client_id: String,
}

// Copied from Claude Code 2.1.312 (`claude setup-token`).
pub(super) const CLAUDE_CODE_AUTHORIZE_URL: &str = "https://claude.com/cai/oauth/authorize";
pub(super) const CLAUDE_CODE_TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";
pub(super) const CLAUDE_CODE_REDIRECT_URI: &str = "https://platform.claude.com/oauth/code/callback";
pub(super) const CLAUDE_CODE_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
pub(super) const CLAUDE_CODE_SCOPE: &str = "user:inference";
/// Claude Code 2.1.312 posts with axios 1.15.2.
pub(super) const CLAUDE_CODE_USER_AGENT: &str = "axios/1.15.2";

// Copied from Codex 0.167.0 (`codex-rs/login`, tag rust-v0.167.0).
pub(super) const CODEX_ISSUER: &str = "https://auth.openai.com";
pub(super) const CODEX_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";

static CLAUDE_CODE: LazyLock<ClaudeCode> = LazyLock::new(|| ClaudeCode {
    authorize_url: setting(
        "STUDIO_CLAUDE_CODE_AUTHORIZE_URL",
        CLAUDE_CODE_AUTHORIZE_URL,
    ),
    token_url: setting("STUDIO_CLAUDE_CODE_TOKEN_URL", CLAUDE_CODE_TOKEN_URL),
    redirect_uri: setting("STUDIO_CLAUDE_CODE_REDIRECT_URI", CLAUDE_CODE_REDIRECT_URI),
    client_id: setting("STUDIO_CLAUDE_CODE_CLIENT_ID", CLAUDE_CODE_CLIENT_ID),
    scope: setting("STUDIO_CLAUDE_CODE_SCOPE", CLAUDE_CODE_SCOPE),
    user_agent: setting("STUDIO_CLAUDE_CODE_USER_AGENT", CLAUDE_CODE_USER_AGENT),
});

static CODEX: LazyLock<Codex> = LazyLock::new(|| Codex {
    issuer: setting("STUDIO_CODEX_ISSUER", CODEX_ISSUER)
        .trim_end_matches('/')
        .to_owned(),
    client_id: setting("STUDIO_CODEX_CLIENT_ID", CODEX_CLIENT_ID),
});

pub(super) fn claude_code() -> &'static ClaudeCode {
    &CLAUDE_CODE
}

pub(super) fn codex() -> &'static Codex {
    &CODEX
}

fn setting(name: &str, default: &str) -> String {
    resolve(studio_core::env::var(name).ok(), default)
}

fn resolve(value: Option<String>, default: &str) -> String {
    value
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| default.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_or_blank_keeps_the_default() {
        assert_eq!(resolve(None, CODEX_CLIENT_ID), CODEX_CLIENT_ID);
        assert_eq!(resolve(Some("  ".into()), CODEX_CLIENT_ID), CODEX_CLIENT_ID);
    }

    #[test]
    fn a_set_value_overrides_the_default() {
        assert_eq!(
            resolve(Some(" other-client ".into()), CODEX_CLIENT_ID),
            "other-client"
        );
    }
}
