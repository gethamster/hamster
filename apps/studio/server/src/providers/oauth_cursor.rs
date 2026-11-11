//! Cursor's native browser authorization, isolated from the host's Keychain.
use super::{AppError, AppResult, oauth_native::NativeLogin};
use base64::Engine;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, time::Duration};
use uuid::Uuid;

pub(super) async fn start() -> AppResult<NativeLogin> {
    let verifier = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
        [
            Uuid::new_v4().as_bytes().as_slice(),
            Uuid::new_v4().as_bytes().as_slice(),
        ]
        .concat(),
    );
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(Sha256::digest(verifier.as_bytes()));
    let id = Uuid::new_v4().to_string();
    let mut authorization =
        url::Url::parse("https://cursor.com/loginDeepControl").expect("static URL");
    authorization.query_pairs_mut().extend_pairs([
        ("challenge", challenge.as_str()),
        ("uuid", id.as_str()),
        ("mode", "login"),
        ("redirectTarget", "cli"),
    ]);
    let mut poll = url::Url::parse("https://api2.cursor.sh/auth/poll").expect("static URL");
    poll.query_pairs_mut()
        .extend_pairs([("uuid", id.as_str()), ("verifier", verifier.as_str())]);
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|error| AppError::Internal(error.into()))?;
    Ok(NativeLogin {
        authorization_url: authorization.into(),
        user_code: None,
        code_entry: None,
        completion: Box::pin(async move {
            let mut failures = 0;
            for attempt in 0..150 {
                let result = poll_once(&client, &poll).await;
                match result {
                    Ok(Some(token)) => {
                        return Ok(BTreeMap::from([("oauthAccessToken".into(), token)]));
                    }
                    Ok(None) => failures = 0,
                    Err(_) => {
                        failures += 1;
                        if failures >= 3 {
                            return Err(unavailable());
                        }
                    }
                }
                tokio::time::sleep(Duration::from_secs_f64((1.2_f64.powi(attempt)).min(10.0)))
                    .await;
            }
            Err(AppError::Unavailable(
                "Cursor sign-in expired. Start sign-in again.".into(),
            ))
        }),
    })
}

fn unavailable() -> AppError {
    AppError::Unavailable("Cursor sign-in did not finish. Start sign-in again.".into())
}

async fn poll_once(client: &reqwest::Client, url: &url::Url) -> AppResult<Option<String>> {
    let mut response = client
        .get(url.clone())
        .header("Content-Type", "application/json")
        .send()
        .await
        .map_err(|_| unavailable())?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !response.status().is_success() {
        return Err(unavailable());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
        if bytes.len() + chunk.len() > 131_072 {
            return Err(unavailable());
        }
        bytes.extend_from_slice(&chunk);
    }
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
    let access = value["accessToken"]
        .as_str()
        .filter(|value| !value.is_empty() && value.len() <= 65_536)
        .ok_or_else(unavailable)?;
    if !value["refreshToken"]
        .as_str()
        .is_some_and(|value| !value.is_empty() && value.len() <= 65_536)
    {
        return Err(unavailable());
    }
    // The published CLI does not provide a refresh-token exchange contract.
    // OpenShell enforces the access token's expiry; reconnect obtains a new grant.
    Ok(Some(access.to_owned()))
}
