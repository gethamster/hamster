//! Codex subscription sign-in, as the Codex device-code login makes it.
//!
//! Studio asks OpenAI for a one-time code, the member enters it on OpenAI's page, and
//! Studio polls until OpenAI issues an authorization code, which it exchanges for the
//! tokens Codex saves in `auth.json`.
use super::oauth_native::{
    LOGIN_TIMEOUT, NativeLogin, http_client, json_body, jwt_claims, random_token, text, unavailable,
};
use super::provider_identities;
use crate::error::AppResult;
use serde::Serialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Duration};

// The issuer and client id live in `provider_identities.rs`. The flow below is copied
// from Codex 0.167.0 (`codex-rs/login`, tag rust-v0.167.0).
/// Codex stops polling after 15 minutes; a Studio attempt ends sooner.
const DEVICE_CODE_LIFETIME: Duration = Duration::from_secs(15 * 60);
/// The model picker Codex 0.167.0 lists without a sign-in (`models-manager/models.json`,
/// `visibility: list`, by `priority`): the catalog Studio read from `codex app-server`.
const MODELS: &[(&str, &str)] = &[
    ("gpt-6.1-sol", "GPT-6.1-Sol"),
    ("gpt-6-astra", "GPT-6-Astra"),
    ("gpt-6-sol", "GPT-6-Sol"),
    ("gpt-6-luna", "GPT-6-Luna"),
    ("gpt-5.6-sol", "GPT-5.6-Sol"),
    ("gpt-6.1-terra", "GPT-6.1 Terra"),
    ("gpt-5.6-terra", "GPT-5.6-Terra"),
    ("gpt-5.6-luna", "GPT-5.6-Luna"),
    ("gpt-5.5", "GPT-5.5"),
];

const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// Consecutive failed connections a poll tolerates before the sign-in ends.
const MAX_POLL_FAILURES: u32 = 3;

const NOT_COMPLETED: &str = "Codex sign-in was not completed. Try again.";

/// The Codex model catalog for a member's model picker.
pub(crate) fn models() -> Vec<Value> {
    MODELS
        .iter()
        .map(|(id, name)| json!({"id": id, "name": name}))
        .collect()
}

#[derive(Clone)]
pub(super) struct Endpoints {
    issuer: String,
}

impl Endpoints {
    pub(super) fn current() -> Self {
        Self {
            issuer: provider_identities::codex().issuer.clone(),
        }
    }

    fn accounts(&self, path: &str) -> String {
        format!("{}/api/accounts/{path}", self.issuer)
    }
}

/// The code OpenAI issued for this sign-in and how often to ask about it.
struct DeviceCode {
    device_auth_id: String,
    user_code: String,
    interval: Duration,
}

pub(super) async fn start(endpoints: &Endpoints) -> AppResult<NativeLogin> {
    let client = http_client(REQUEST_TIMEOUT)?;
    let device = request_device_code(&client, endpoints).await?;
    let authorization_url = format!("{}/codex/device", endpoints.issuer);
    let user_code = device.user_code.clone();
    let endpoints = endpoints.clone();
    let completion = Box::pin(async move {
        let complete = async {
            let code = poll(&client, &endpoints, &device).await?;
            let tokens = exchange(&client, &endpoints, &code).await?;
            Ok(BTreeMap::from([(
                "authJson".to_owned(),
                auth_json(&tokens)?,
            )]))
        };
        tokio::time::timeout(LOGIN_TIMEOUT.min(DEVICE_CODE_LIFETIME), complete)
            .await
            .map_err(|_| unavailable("Codex sign-in expired. Try again."))?
    });
    Ok(NativeLogin {
        authorization_url,
        user_code: Some(user_code),
        code_entry: None,
        completion,
    })
}

async fn request_device_code(
    client: &reqwest::Client,
    endpoints: &Endpoints,
) -> AppResult<DeviceCode> {
    let response = client
        .post(endpoints.accounts("deviceauth/usercode"))
        .json(&json!({"client_id": provider_identities::codex().client_id}))
        .send()
        .await
        .map_err(|error| {
            tracing::warn!(error = %error.without_url(), "Codex device code request failed");
            unavailable("Could not reach OpenAI to start Codex sign-in. Try again.")
        })?;
    let status = response.status();
    if !status.is_success() {
        tracing::warn!(%status, "OpenAI refused a Codex device code");
        return Err(unavailable(
            "Codex could not start this sign-in. Try again.",
        ));
    }
    let value = json_body(response).await.unwrap_or_default();
    parse_device_code(&value).ok_or_else(|| unavailable("Codex returned no sign-in code."))
}

/// Codex reads `user_code` (or `usercode`) and `interval`, a number in a string.
fn parse_device_code(value: &Value) -> Option<DeviceCode> {
    let interval = match &value["interval"] {
        Value::String(text) => text.trim().parse::<u64>().ok()?,
        Value::Number(number) => number.as_u64()?,
        Value::Null => 0,
        _ => return None,
    };
    Some(DeviceCode {
        device_auth_id: text(value, "device_auth_id")?,
        user_code: text(value, "user_code")
            .or_else(|| text(value, "usercode"))
            .filter(|code| code.len() <= 128)?,
        // Codex polls at the server's interval; Studio waits at least a second.
        interval: Duration::from_secs(interval.clamp(1, 60)),
    })
}

/// The authorization code and PKCE verifier OpenAI returns once the member approves.
struct AuthorizationCode {
    code: String,
    verifier: String,
}

/// Polls until the member approves: 403 and 404 mean they have not yet, as in Codex.
async fn poll(
    client: &reqwest::Client,
    endpoints: &Endpoints,
    device: &DeviceCode,
) -> AppResult<AuthorizationCode> {
    let body = json!({"device_auth_id": device.device_auth_id, "user_code": device.user_code});
    let mut failures = 0;
    loop {
        match client
            .post(endpoints.accounts("deviceauth/token"))
            .json(&body)
            .send()
            .await
        {
            Ok(response) => {
                failures = 0;
                match poll_status(response.status()) {
                    Poll::Approved => {
                        return json_body(response)
                            .await
                            .and_then(|value| {
                                Some(AuthorizationCode {
                                    code: text(&value, "authorization_code")?,
                                    verifier: text(&value, "code_verifier")?,
                                })
                            })
                            .ok_or_else(|| unavailable(NOT_COMPLETED));
                    }
                    Poll::Waiting => {}
                    Poll::Failed => {
                        tracing::warn!(status = %response.status(), "Codex device sign-in failed");
                        return Err(unavailable(NOT_COMPLETED));
                    }
                }
            }
            Err(error) => {
                failures += 1;
                tracing::warn!(error = %error.without_url(), failures, "Codex device poll failed");
                if failures >= MAX_POLL_FAILURES {
                    return Err(unavailable(NOT_COMPLETED));
                }
            }
        }
        tokio::time::sleep(device.interval).await;
    }
}

#[derive(Debug, PartialEq)]
enum Poll {
    Approved,
    Waiting,
    Failed,
}

fn poll_status(status: reqwest::StatusCode) -> Poll {
    match status {
        status if status.is_success() => Poll::Approved,
        reqwest::StatusCode::FORBIDDEN | reqwest::StatusCode::NOT_FOUND => Poll::Waiting,
        _ => Poll::Failed,
    }
}

struct Tokens {
    id_token: String,
    access_token: String,
    refresh_token: String,
}

async fn exchange(
    client: &reqwest::Client,
    endpoints: &Endpoints,
    code: &AuthorizationCode,
) -> AppResult<Tokens> {
    let redirect_uri = format!("{}/deviceauth/callback", endpoints.issuer);
    let response = client
        .post(format!("{}/oauth/token", endpoints.issuer))
        .form(&[
            ("grant_type", "authorization_code"),
            ("client_id", provider_identities::codex().client_id.as_str()),
            ("code", &code.code),
            ("redirect_uri", &redirect_uri),
            ("code_verifier", &code.verifier),
        ])
        .send()
        .await
        .map_err(|error| {
            tracing::warn!(error = %error.without_url(), "Codex token request failed");
            unavailable(NOT_COMPLETED)
        })?;
    if !response.status().is_success() {
        tracing::warn!(status = %response.status(), "OpenAI refused the Codex code exchange");
        return Err(unavailable(NOT_COMPLETED));
    }
    let value = json_body(response)
        .await
        .ok_or_else(|| unavailable(NOT_COMPLETED))?;
    Ok(Tokens {
        id_token: text(&value, "id_token").ok_or_else(|| unavailable(NOT_COMPLETED))?,
        access_token: text(&value, "access_token").ok_or_else(|| unavailable(NOT_COMPLETED))?,
        refresh_token: text(&value, "refresh_token").ok_or_else(|| unavailable(NOT_COMPLETED))?,
    })
}

/// `auth.json` as Codex 0.167.0 writes it (`AuthDotJson`, `TokenData`), field for field.
#[derive(Serialize)]
struct AuthDotJson<'a> {
    auth_mode: &'static str,
    #[serde(rename = "OPENAI_API_KEY")]
    openai_api_key: Option<String>,
    tokens: TokenData<'a>,
    last_refresh: chrono::DateTime<chrono::Utc>,
}

#[derive(Serialize)]
struct TokenData<'a> {
    id_token: &'a str,
    access_token: &'a str,
    refresh_token: &'a str,
    oauth_provenance: Provenance,
    login_owner_id: String,
    account_id: Option<String>,
}

#[derive(Serialize)]
struct Provenance {
    issuer: &'static str,
    client_id: &'static str,
}

fn auth_json(tokens: &Tokens) -> AppResult<String> {
    // Codex refuses an ID token it cannot read; the account comes from its claims.
    let claims = jwt_claims(&tokens.id_token).ok_or_else(|| unavailable(NOT_COMPLETED))?;
    let account_id = claims["https://api.openai.com/auth"]["chatgpt_account_id"]
        .as_str()
        .map(str::to_owned);
    let auth = AuthDotJson {
        auth_mode: "chatgpt",
        openai_api_key: None,
        tokens: TokenData {
            id_token: &tokens.id_token,
            access_token: &tokens.access_token,
            refresh_token: &tokens.refresh_token,
            oauth_provenance: Provenance {
                issuer: &provider_identities::codex().issuer,
                client_id: &provider_identities::codex().client_id,
            },
            login_owner_id: random_token()?,
            account_id,
        },
        last_refresh: chrono::Utc::now(),
    };
    serde_json::to_string_pretty(&auth)
        .map_err(|error| crate::error::AppError::Internal(error.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::oauth_native::mock;
    use crate::providers::provider_identities::{
        CODEX_CLIENT_ID as CLIENT_ID, CODEX_ISSUER as ISSUER,
    };
    use axum::{Form, Json, Router, http::StatusCode, routing::post};
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    fn jwt(claims: Value) -> String {
        format!(
            "e30.{}.sig",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).unwrap())
        )
    }

    #[derive(Default)]
    struct Seen {
        usercode: Vec<Value>,
        token: Vec<Value>,
        exchange: Vec<BTreeMap<String, String>>,
    }

    /// OpenAI's device sign-in: `pending` polls answer 403 before approval.
    async fn fake_openai(pending: usize, approval: StatusCode) -> (Endpoints, Arc<Mutex<Seen>>) {
        let seen = Arc::new(Mutex::new(Seen::default()));
        let polls = Arc::new(AtomicUsize::new(0));
        let (usercode, token, exchange) = (seen.clone(), seen.clone(), seen.clone());
        let router = Router::new()
            .route(
                "/api/accounts/deviceauth/usercode",
                post(move |Json(body): Json<Value>| async move {
                    usercode.lock().unwrap().usercode.push(body);
                    Json(json!({"device_auth_id":"dev-1","user_code":"ABCD-EFGH","interval":"0"}))
                }),
            )
            .route(
                "/api/accounts/deviceauth/token",
                post(move |Json(body): Json<Value>| async move {
                    token.lock().unwrap().token.push(body);
                    if polls.fetch_add(1, Ordering::SeqCst) < pending {
                        (StatusCode::FORBIDDEN, Json(json!({"error":"authorization_pending"})))
                    } else {
                        (approval, Json(json!({"authorization_code":"auth-code","code_challenge":"c","code_verifier":"server-verifier"})))
                    }
                }),
            )
            .route(
                "/oauth/token",
                post(move |Form(body): Form<BTreeMap<String, String>>| async move {
                    exchange.lock().unwrap().exchange.push(body);
                    let id_token = jwt(json!({"email":"m@example.com","https://api.openai.com/auth":{"chatgpt_account_id":"acct-1","chatgpt_plan_type":"pro"}}));
                    let access_token = jwt(json!({"exp":4_102_444_800_i64,"https://api.openai.com/auth":{"chatgpt_account_id":"acct-1"}}));
                    Json(json!({"id_token":id_token,"access_token":access_token,"refresh_token":"rt-1"}))
                }),
            );
        let issuer = mock::serve(router).await;
        (Endpoints { issuer }, seen)
    }

    #[tokio::test]
    async fn device_sign_in_returns_codex_auth_json() {
        let (endpoints, seen) = fake_openai(2, StatusCode::OK).await;
        let login = start(&endpoints).await.unwrap();
        assert_eq!(
            login.authorization_url,
            format!("{}/codex/device", endpoints.issuer)
        );
        assert_eq!(login.user_code.as_deref(), Some("ABCD-EFGH"));
        assert!(login.code_entry.is_none());
        let values = login.completion.await.unwrap();
        let auth: Value = serde_json::from_str(&values["authJson"]).unwrap();
        // The file's key order is not part of the contract: compare the sorted names.
        let mut keys: Vec<_> = auth.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(
            keys,
            ["OPENAI_API_KEY", "auth_mode", "last_refresh", "tokens"]
        );
        assert_eq!(auth["auth_mode"], "chatgpt");
        assert_eq!(auth["OPENAI_API_KEY"], Value::Null);
        assert_eq!(auth["tokens"]["refresh_token"], "rt-1");
        assert_eq!(auth["tokens"]["account_id"], "acct-1");
        assert_eq!(
            auth["tokens"]["oauth_provenance"],
            json!({"issuer":ISSUER,"client_id":CLIENT_ID})
        );
        assert_eq!(auth["tokens"]["login_owner_id"].as_str().unwrap().len(), 43);
        assert!(
            chrono::DateTime::parse_from_rfc3339(auth["last_refresh"].as_str().unwrap()).is_ok()
        );
        // The provider save reads it as it read the file Codex wrote.
        let prepared =
            crate::providers::credentials::prepare_oauth("codex", "subscription", &values).unwrap();
        assert_eq!(prepared.public["accountId"], "acct-1");
        assert_eq!(prepared.material["refresh_token"], "rt-1");
        assert_eq!(prepared.expires_at, Some(4_102_444_800));

        let seen = seen.lock().unwrap();
        assert_eq!(seen.usercode, [json!({"client_id":CLIENT_ID})]);
        assert_eq!(seen.token.len(), 3);
        assert!(
            seen.token
                .iter()
                .all(|poll| *poll == json!({"device_auth_id":"dev-1","user_code":"ABCD-EFGH"}))
        );
        assert_eq!(
            seen.exchange,
            [BTreeMap::from([
                ("grant_type".into(), "authorization_code".into()),
                ("client_id".into(), CLIENT_ID.into()),
                ("code".into(), "auth-code".into()),
                (
                    "redirect_uri".into(),
                    format!("{}/deviceauth/callback", endpoints.issuer)
                ),
                ("code_verifier".into(), "server-verifier".into()),
            ])]
        );
    }

    #[tokio::test]
    async fn a_refused_device_sign_in_ends_the_attempt() {
        let (endpoints, _) = fake_openai(0, StatusCode::GONE).await;
        let login = start(&endpoints).await.unwrap();
        let error = login.completion.await.unwrap_err();
        assert!(
            matches!(&error, crate::error::AppError::Unavailable(message) if message == NOT_COMPLETED),
            "{error:?}"
        );
    }

    #[test]
    fn poll_states_follow_codex() {
        assert_eq!(poll_status(StatusCode::OK), Poll::Approved);
        assert_eq!(poll_status(StatusCode::FORBIDDEN), Poll::Waiting);
        assert_eq!(poll_status(StatusCode::NOT_FOUND), Poll::Waiting);
        for status in [
            StatusCode::BAD_REQUEST,
            StatusCode::GONE,
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::INTERNAL_SERVER_ERROR,
        ] {
            assert_eq!(poll_status(status), Poll::Failed, "{status}");
        }
    }

    #[test]
    fn device_code_reads_codex_field_names() {
        let code =
            parse_device_code(&json!({"device_auth_id":"d","usercode":"U-1","interval":" 5 "}))
                .unwrap();
        assert_eq!(
            (code.user_code.as_str(), code.interval),
            ("U-1", Duration::from_secs(5))
        );
        assert_eq!(
            parse_device_code(&json!({"device_auth_id":"d","user_code":"U"}))
                .unwrap()
                .interval,
            Duration::from_secs(1)
        );
        assert!(parse_device_code(&json!({"user_code":"U","interval":"5"})).is_none());
        assert!(
            parse_device_code(&json!({"device_auth_id":"d","user_code":"U","interval":"x"}))
                .is_none()
        );
    }

    #[test]
    fn the_catalog_lists_codex_picker_models() {
        let models = models();
        assert_eq!(models[0], json!({"id":"gpt-6.1-sol","name":"GPT-6.1-Sol"}));
        assert_eq!(models.len(), 9);
    }
}
