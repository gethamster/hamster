//! Claude subscription sign-in, as `claude setup-token` makes it.
//!
//! The member signs in on Claude's page, which shows `<code>#<state>`; they paste it
//! into Studio, and Studio exchanges it for a long-lived, inference-only OAuth token.
use super::oauth_native::{
    CodeEntry, CodeOutcome, CodeRequest, LOGIN_TIMEOUT, NativeLogin, challenge, http_client,
    json_body, random_token, text, unavailable,
};
use super::provider_identities::{self, ClaudeCode};
use crate::error::{AppError, AppResult};
use serde_json::json;
use std::{collections::BTreeMap, time::Duration};
use tokio::sync::mpsc;

// The client id, URLs, scope and user agent live in `provider_identities.rs`.
/// One year, in seconds: the lifetime `setup-token` asks for.
pub(super) const TOKEN_LIFETIME: i64 = 31_536_000;
const TOKEN_PREFIX: &str = "sk-ant-oat01-";

/// How long a pasted code waits for Claude to accept or reject it. Past it the code
/// reads as taken: the status poll reports the result, and a rejection that comes
/// later ends the attempt, since its new link can no longer reach the member.
const CODE_TIMEOUT: Duration = Duration::from_secs(30);
/// The CLI's own token request timeout.
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_CODE: usize = 4096;

/// Claude rejected a pasted code in time to offer its new link.
const CODE_REJECTED: &str =
    "Claude didn't accept that code. Open sign-in again and paste the new code.";
/// Claude did not answer, so the code may be spent; the member starts on a new link.
const CLAUDE_UNREACHABLE: &str =
    "Claude did not answer. Open sign-in again and paste the new code.";
/// Claude rejected a pasted code after the member's wait ended, so its new link has
/// no one to reach.
const CODE_REJECTED_LATE: &str = "Claude didn't accept that code. Start again.";

#[derive(Clone)]
pub(super) struct Endpoints {
    authorize: String,
    token: String,
}

impl Endpoints {
    pub(super) fn current() -> Self {
        let identity = provider_identities::claude_code();
        #[cfg(test)]
        if let Some(token) = tests::token_override() {
            return Self {
                authorize: identity.authorize_url.clone(),
                token,
            };
        }
        Self {
            authorize: identity.authorize_url.clone(),
            token: identity.token_url.clone(),
        }
    }
}

/// One authorization request: the link the member opens and the secrets that redeem
/// its code.
struct Link {
    url: String,
    state: String,
    verifier: String,
}

impl Link {
    fn new(endpoints: &Endpoints) -> AppResult<Self> {
        let state = random_token()?;
        let verifier = random_token()?;
        let identity: &ClaudeCode = provider_identities::claude_code();
        let mut url = url::Url::parse(&endpoints.authorize)
            .map_err(|error| AppError::Internal(error.into()))?;
        url.query_pairs_mut().extend_pairs([
            ("code", "true"),
            ("client_id", &identity.client_id),
            ("response_type", "code"),
            ("redirect_uri", &identity.redirect_uri),
            ("scope", &identity.scope),
            ("code_challenge", &challenge(&verifier)),
            ("code_challenge_method", "S256"),
            ("state", &state),
        ]);
        Ok(Self {
            url: url.into(),
            state,
            verifier,
        })
    }
}

pub(super) fn start(endpoints: Endpoints) -> AppResult<NativeLogin> {
    let link = Link::new(&endpoints)?;
    let client = http_client(EXCHANGE_TIMEOUT)?;
    let (codes, requests) = mpsc::channel(1);
    let authorization_url = link.url.clone();
    let completion = Box::pin(async move {
        tokio::time::timeout(LOGIN_TIMEOUT, redeem(&client, &endpoints, link, requests))
            .await
            .map_err(|_| unavailable("Claude sign-in expired. Try again."))?
    });
    Ok(NativeLogin {
        authorization_url,
        user_code: None,
        code_entry: Some(CodeEntry {
            codes,
            wait: CODE_TIMEOUT,
        }),
        completion,
    })
}

/// Redeems pasted codes until Claude issues a token. A rejected code starts a new link.
async fn redeem(
    client: &reqwest::Client,
    endpoints: &Endpoints,
    mut link: Link,
    mut requests: mpsc::Receiver<CodeRequest>,
) -> AppResult<BTreeMap<String, String>> {
    while let Some((pasted, reply)) = requests.recv().await {
        let code = match pasted_code(&pasted, &link.state) {
            Ok(code) => code,
            Err(error) => {
                let _ = reply.send(Err(error));
                continue;
            }
        };
        let message = match exchange(client, endpoints, &link, code).await {
            Exchange::Token(token) => {
                let _ = reply.send(Ok(CodeOutcome::Submitted));
                return Ok(BTreeMap::from([("token".to_owned(), token)]));
            }
            Exchange::Invalid => {
                let _ = reply.send(Ok(CodeOutcome::Submitted));
                return Err(unavailable("Claude sign-in was not completed. Try again."));
            }
            Exchange::Rejected => CODE_REJECTED,
            Exchange::Unreachable => CLAUDE_UNREACHABLE,
        };
        link = Link::new(endpoints)?;
        let retry = CodeOutcome::Retry {
            authorization_url: link.url.clone(),
            message,
        };
        if reply.send(Ok(retry)).is_err() {
            return Err(AppError::Invalid(CODE_REJECTED_LATE.into()));
        }
    }
    Err(unavailable("This sign-in has stopped. Start again."))
}

/// Claude's page shows `<code>#<state>`; the state must match this attempt's link.
/// Returns the code alone.
fn pasted_code<'a>(value: &'a str, state: &str) -> AppResult<&'a str> {
    let value = value.trim();
    let parts = value
        .split_once('#')
        .filter(|(code, pasted)| !code.is_empty() && !pasted.is_empty() && !pasted.contains('#'));
    let Some((code, pasted)) = parts
        .filter(|_| value.len() <= MAX_CODE && value.bytes().all(|byte| byte.is_ascii_graphic()))
    else {
        return Err(AppError::Invalid(
            "Paste the whole code from Claude.".into(),
        ));
    };
    if pasted != state {
        return Err(AppError::Invalid(
            "That code is from an earlier sign-in. Open sign-in again and paste the new code."
                .into(),
        ));
    }
    Ok(code)
}

enum Exchange {
    Token(String),
    /// Claude refused the code.
    Rejected,
    /// The request did not complete or Claude failed; the code may be spent.
    Unreachable,
    /// Claude answered with something other than a subscription token.
    Invalid,
}

async fn exchange(
    client: &reqwest::Client,
    endpoints: &Endpoints,
    link: &Link,
    code: &str,
) -> Exchange {
    let identity = provider_identities::claude_code();
    let body = json!({
        "grant_type": "authorization_code",
        "code": code,
        "redirect_uri": identity.redirect_uri,
        "client_id": identity.client_id,
        "code_verifier": link.verifier,
        "state": link.state,
        "expires_in": TOKEN_LIFETIME,
    });
    let response = client
        .post(&endpoints.token)
        .header(reqwest::header::ACCEPT, "application/json, text/plain, */*")
        .header(reqwest::header::USER_AGENT, &identity.user_agent)
        .json(&body)
        .send()
        .await;
    let response = match response {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!(error = %error.without_url(), "Claude token request failed");
            return Exchange::Unreachable;
        }
    };
    let status = response.status();
    if status.is_client_error() {
        tracing::info!(%status, "Claude refused a pasted sign-in code");
        return Exchange::Rejected;
    }
    if status != reqwest::StatusCode::OK {
        tracing::warn!(%status, "Claude token request failed");
        return Exchange::Unreachable;
    }
    match json_body(response)
        .await
        .and_then(|value| text(&value, "access_token"))
        .filter(|token| token_shape(token))
    {
        Some(token) => Exchange::Token(token),
        None => {
            tracing::warn!("Claude returned no subscription token");
            Exchange::Invalid
        }
    }
}

/// The shape `claude setup-token` prints and the provider save accepts.
fn token_shape(token: &str) -> bool {
    token.len() > TOKEN_PREFIX.len()
        && token.starts_with(TOKEN_PREFIX)
        && token.bytes().all(|byte| byte.is_ascii_graphic())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::providers::oauth_native::mock;
    use crate::providers::provider_identities::{
        CLAUDE_CODE_AUTHORIZE_URL as AUTHORIZE_URL, CLAUDE_CODE_CLIENT_ID as CLIENT_ID,
        CLAUDE_CODE_REDIRECT_URI as REDIRECT_URI, CLAUDE_CODE_SCOPE as SCOPE,
        CLAUDE_CODE_TOKEN_URL as TOKEN_URL,
    };
    use axum::{Json, Router, http::StatusCode, routing::post};
    use serde_json::Value;
    use std::sync::{Arc, Mutex};

    static TOKEN_OVERRIDE: Mutex<Option<String>> = Mutex::new(None);

    pub(super) fn token_override() -> Option<String> {
        TOKEN_OVERRIDE.lock().unwrap().clone()
    }

    /// Points every Claude sign-in in this test process at `token`.
    pub(in crate::providers) fn use_token_endpoint(token: Option<String>) {
        *TOKEN_OVERRIDE.lock().unwrap() = token;
    }

    /// A Claude token endpoint that accepts the code `good` and refuses any other.
    pub(in crate::providers) async fn fake_claude() -> (String, Arc<Mutex<Vec<Value>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = seen.clone();
        let router = Router::new().route(
            "/v1/oauth/token",
            post(move |Json(body): Json<Value>| {
                let record = record.clone();
                async move {
                    // A code the member stopped waiting for: Claude answers after the wait.
                    if body["code"] == "late" {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                    let good = body["code"] == "good";
                    record.lock().unwrap().push(body);
                    if good {
                        (
                            StatusCode::OK,
                            Json(json!({"access_token":"sk-ant-oat01-fake_token","token_type":"Bearer","expires_in":TOKEN_LIFETIME,"scope":SCOPE})),
                        )
                    } else {
                        (
                            StatusCode::BAD_REQUEST,
                            Json(json!({"error":"invalid_grant"})),
                        )
                    }
                }
            }),
        );
        let base = mock::serve(router).await;
        (format!("{base}/v1/oauth/token"), seen)
    }

    fn query(url: &str) -> BTreeMap<String, String> {
        url::Url::parse(url)
            .unwrap()
            .query_pairs()
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect()
    }

    #[test]
    fn the_link_matches_setup_token() {
        let link = Link::new(&Endpoints {
            authorize: AUTHORIZE_URL.into(),
            token: TOKEN_URL.into(),
        })
        .unwrap();
        assert!(link.url.starts_with("https://claude.com/cai/oauth/authorize?code=true&client_id=9d1c250a-e61b-44d9-88ed-5944d1962f5e&response_type=code&redirect_uri=https%3A%2F%2Fplatform.claude.com%2Foauth%2Fcode%2Fcallback&scope=user%3Ainference&code_challenge="), "{}", link.url);
        let query = query(&link.url);
        assert_eq!(query["code_challenge"], challenge(&link.verifier));
        assert_eq!(query["code_challenge_method"], "S256");
        assert_eq!(query["state"], link.state);
        assert_eq!(link.state.len(), 43);
        assert_eq!(link.verifier.len(), 43);
    }

    #[test]
    fn pasted_code_must_be_whole_printable_and_for_this_attempt() {
        assert_eq!(pasted_code("  abc_-.123#s1\n", "s1").unwrap(), "abc_-.123");
        for pasted in [
            "abc",
            "#s1",
            "abc#",
            "a#b#s1",
            "abc\r#s1",
            "a\x1b[0m#s1",
            "a b#s1",
        ] {
            assert!(pasted_code(pasted, "s1").is_err(), "{pasted:?}");
        }
        assert!(pasted_code(&format!("{}#s1", "a".repeat(MAX_CODE)), "s1").is_err());
        let stale = pasted_code("abc#s0", "s1").unwrap_err();
        assert!(matches!(stale, AppError::Invalid(message) if message.contains("earlier sign-in")));
    }

    fn endpoints(token: String) -> Endpoints {
        Endpoints {
            authorize: AUTHORIZE_URL.into(),
            token,
        }
    }

    #[tokio::test]
    async fn a_rejected_code_offers_a_new_link_and_a_good_one_returns_the_token() {
        let (token, seen) = fake_claude().await;
        let login = start(endpoints(token)).unwrap();
        let first = query(&login.authorization_url);
        let entry = login.code_entry.unwrap();
        let completion = tokio::spawn(login.completion);
        assert!(matches!(
            entry.submit("good#stale".into()).await,
            Err(AppError::Invalid(_))
        ));
        let CodeOutcome::Retry {
            authorization_url,
            message,
        } = entry
            .submit(format!("bad#{}", first["state"]))
            .await
            .unwrap()
        else {
            panic!("a rejected code must offer a new link");
        };
        assert_eq!(message, CODE_REJECTED);
        let second = query(&authorization_url);
        assert_ne!(second["state"], first["state"]);
        assert_ne!(second["code_challenge"], first["code_challenge"]);
        // The old link's code no longer fits this attempt.
        assert!(matches!(
            entry.submit(format!("good#{}", first["state"])).await,
            Err(AppError::Invalid(_))
        ));
        assert!(matches!(
            entry
                .submit(format!("good#{}", second["state"]))
                .await
                .unwrap(),
            CodeOutcome::Submitted
        ));
        let values = completion.await.unwrap().unwrap();
        assert_eq!(values["token"], "sk-ant-oat01-fake_token");
        let seen = seen.lock().unwrap();
        let last = seen.last().unwrap();
        assert_eq!(
            last,
            &json!({
                "grant_type": "authorization_code",
                "code": "good",
                "redirect_uri": REDIRECT_URI,
                "client_id": CLIENT_ID,
                "code_verifier": last["code_verifier"],
                "state": second["state"],
                "expires_in": TOKEN_LIFETIME,
            })
        );
        assert_eq!(
            challenge(last["code_verifier"].as_str().unwrap()),
            second["code_challenge"]
        );
    }

    #[tokio::test]
    async fn an_unreachable_claude_offers_a_new_link() {
        let login = start(endpoints("http://127.0.0.1:1/v1/oauth/token".into())).unwrap();
        let state = query(&login.authorization_url)["state"].clone();
        let entry = login.code_entry.unwrap();
        let _completion = tokio::spawn(login.completion);
        let outcome = entry.submit(format!("good#{state}")).await.unwrap();
        assert!(matches!(
            outcome,
            CodeOutcome::Retry { message, .. } if message == CLAUDE_UNREACHABLE
        ));
    }

    #[tokio::test]
    async fn a_rejection_after_the_code_wait_ends_the_sign_in() {
        let (token, _) = fake_claude().await;
        let mut login = start(endpoints(token)).unwrap();
        let state = query(&login.authorization_url)["state"].clone();
        let mut entry = login.code_entry.take().unwrap();
        // The member stops waiting before Claude answers.
        entry.wait = Duration::ZERO;
        let completion = tokio::spawn(login.completion);
        assert!(matches!(
            entry.submit(format!("late#{state}")).await.unwrap(),
            CodeOutcome::Submitted
        ));
        let result = completion.await.unwrap();
        assert!(
            matches!(&result, Err(AppError::Invalid(message)) if message == CODE_REJECTED_LATE),
            "{result:?}"
        );
    }

    #[test]
    fn only_a_subscription_token_is_accepted() {
        assert!(token_shape("sk-ant-oat01-abc_123"));
        for token in ["sk-ant-oat01-", "sk-ant-api03-abc", "sk-ant-oat01-a b"] {
            assert!(!token_shape(token), "{token}");
        }
    }
}
