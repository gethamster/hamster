//! Subscription sign-in made directly against each provider's own OAuth endpoints.
//!
//! Studio sends the same requests as the provider's native client, so the member gets
//! the same credential without Studio running that ~300 MB client: Claude in
//! `oauth_claude.rs`, Codex in `oauth_codex.rs` and Cursor in `oauth_cursor.rs`.
use crate::error::{AppError, AppResult};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, future::Future, pin::Pin, time::Duration};
use tokio::sync::{mpsc, oneshot};

/// How long a sign-in may wait for the member before it expires.
pub(super) const LOGIN_TIMEOUT: Duration = Duration::from_secs(600);
/// Largest provider response Studio reads.
const MAX_RESPONSE: usize = 262_144;

/// Resolves to the credential values the provider save expects. Dropping it cancels
/// the sign-in; nothing is written outside this future.
type LoginCompletion = Pin<Box<dyn Future<Output = AppResult<BTreeMap<String, String>>> + Send>>;

pub(super) struct NativeLogin {
    pub authorization_url: String,
    pub user_code: Option<String>,
    /// Set when the member pastes a code from the provider's page back into Studio.
    pub code_entry: Option<CodeEntry>,
    pub completion: LoginCompletion,
}

/// What became of a pasted code once the sign-in read it.
pub(super) enum CodeOutcome {
    /// The provider took the code; the attempt's status reports the result.
    Submitted,
    /// The provider rejected the code; sign in again at `authorization_url`.
    Retry {
        authorization_url: String,
        message: &'static str,
    },
}

pub(super) type CodeRequest = (String, oneshot::Sender<AppResult<CodeOutcome>>);

/// Delivers pasted codes to the sign-in that owns the attempt, waiting up to `wait`
/// for its verdict.
pub(super) struct CodeEntry {
    pub(super) codes: mpsc::Sender<CodeRequest>,
    pub(super) wait: Duration,
}

impl CodeEntry {
    pub(super) async fn submit(&self, code: String) -> AppResult<CodeOutcome> {
        let (reply, outcome) = oneshot::channel();
        self.codes
            .send((code, reply))
            .await
            .map_err(|_| unavailable("This sign-in has stopped. Start again."))?;
        match tokio::time::timeout(self.wait, outcome).await {
            Ok(Ok(result)) => result,
            // The sign-in closed or still waits on the provider; the status poll reports it.
            _ => Ok(CodeOutcome::Submitted),
        }
    }
}

/// Start a subscription sign-in. It reads and changes no login on this host.
pub(super) async fn start(library: &str) -> AppResult<NativeLogin> {
    match library {
        "codex" => super::oauth_codex::start(&super::oauth_codex::Endpoints::current()).await,
        "claude-code" => super::oauth_claude::start(super::oauth_claude::Endpoints::current()),
        _ => Err(AppError::Invalid(
            "This provider has no native sign-in flow.".into(),
        )),
    }
}

pub(super) fn unavailable(message: &str) -> AppError {
    AppError::Unavailable(message.to_owned())
}

/// A client that follows no redirects, as the providers' clients do not.
pub(super) fn http_client(timeout: Duration) -> AppResult<reqwest::Client> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .build()
        .map_err(|error| AppError::Internal(error.into()))
}

/// 32 random bytes, URL-safe base64 without padding: the PKCE verifier and state
/// both clients make.
pub(super) fn random_token() -> AppResult<String> {
    let mut value = [0_u8; 32];
    getrandom::fill(&mut value).map_err(|_| unavailable("Could not start sign-in. Try again."))?;
    Ok(URL_SAFE_NO_PAD.encode(value))
}

/// The S256 PKCE challenge for `verifier`.
pub(super) fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// Reads a JSON response body of at most [`MAX_RESPONSE`] bytes.
pub(super) async fn json_body(mut response: reqwest::Response) -> Option<Value> {
    if response
        .content_length()
        .is_some_and(|size| size > MAX_RESPONSE as u64)
    {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len() + chunk.len() > MAX_RESPONSE {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).ok()
}

/// A non-empty string field of at most 64 KiB.
pub(super) fn text(value: &Value, key: &str) -> Option<String> {
    value[key]
        .as_str()
        .filter(|value| !value.is_empty() && value.len() <= 65_536)
        .map(str::to_owned)
}

/// The JSON claims of a JWT, without verifying its signature.
pub(super) fn jwt_claims(token: &str) -> Option<Value> {
    let payload = token.split('.').nth(1)?;
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()
}

/// A local stand-in for a provider's HTTP API, for tests.
#[cfg(test)]
pub(super) mod mock {
    use axum::Router;

    /// Serves `router` on a loopback port and returns its base URL.
    pub(in crate::providers) async fn serve(router: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        format!("http://{address}")
    }
}
