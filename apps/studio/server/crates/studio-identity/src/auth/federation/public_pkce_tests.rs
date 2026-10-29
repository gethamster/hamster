use super::exchange;
use crate::{auth::federation::config::Provider, error::AppError};
use axum::{
    Form, Json, Router,
    http::HeaderMap,
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::Algorithm;
use serde_json::json;
use std::collections::HashMap;

const CLIENT: &str = "registered-public-client";
const VERIFIER: &str = "a-public-client-still-requires-a-pkce-verifier";

#[tokio::test]
async fn public_pkce_exchange_validates_identity_without_a_client_secret() -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let issuer = format!("http://{}", listener.local_addr()?);
    let discovery_issuer = issuer.clone();
    let token_issuer = issuer.clone();
    let app = Router::new()
        .route("/.well-known/openid-configuration", get(move || {
            let issuer = discovery_issuer.clone();
            async move { Json(json!({
                "issuer":issuer,
                "authorization_endpoint":format!("{issuer}/authorize"),
                "token_endpoint":format!("{issuer}/token"),
                "jwks_uri":format!("{issuer}/keys")
            })) }
        }))
        .route("/keys", get(|| async {
            // Published RFC 8032 test vector, never an installation credential.
            let public = hex::decode("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a")
                .expect("RFC public key");
            Json(json!({"keys":[{"kty":"OKP","crv":"Ed25519","alg":"EdDSA","use":"sig","kid":"rfc8032-test","x":URL_SAFE_NO_PAD.encode(public)}]}))
        }))
        .route("/token", post(move |headers: HeaderMap, Form(form): Form<HashMap<String,String>>| {
            let issuer = token_issuer.clone();
            async move {
                assert!(!headers.contains_key("authorization"));
                assert!(!form.contains_key("client_secret"));
                assert_eq!(form.get("client_id").map(String::as_str), Some(CLIENT));
                assert_eq!(form.get("code_verifier").map(String::as_str), Some(VERIFIER));
                assert_eq!(form.get("grant_type").map(String::as_str), Some("authorization_code"));
                assert_eq!(form.get("redirect_uri").map(String::as_str), Some("https://system.example/auth/callback"));
                let case = form.get("code").expect("authorization code").as_str();
                let now = chrono::Utc::now().timestamp();
                let claims = json!({
                    "iss":if case=="wrong-issuer" {"https://other.example"} else {&issuer},
                    "aud":if case=="wrong-audience" {"another-client"} else {CLIENT},
                    "sub":"permitted-external-subject",
                    "nonce":if case=="wrong-nonce" {"another-login"} else {"bound-login-nonce"},
                    "exp":if case=="expired" {now-1} else {now+60}
                });
                let key = hex::decode(concat!(
                    "3053020101300506032b657004220420",
                    "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
                    "a123032100",
                    "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
                )).expect("RFC test key encoding");
                let header = jsonwebtoken::Header {kid:Some("rfc8032-test".into()),..jsonwebtoken::Header::new(Algorithm::EdDSA)};
                let token = jsonwebtoken::encode(&header,&claims,&jsonwebtoken::EncodingKey::from_ed_der(&key))
                    .expect("sign RFC fixture");
                Json(json!({"id_token":token}))
            }
        }));
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let provider: Provider = serde_json::from_value(json!({
        "id":"zitadel", "name":"Zitadel", "issuer":issuer, "client_id":CLIENT
    }))?;
    let claims = exchange(
        &provider,
        "valid",
        VERIFIER,
        "bound-login-nonce",
        "https://system.example/auth/callback",
        true,
    )
    .await?;
    assert_eq!(claims.sub, "permitted-external-subject");
    let missing_secret = Provider {
        client_secret_env: Some("SYSTEM_OIDC_TEST_UNCONFIGURED_CLIENT_SECRET".into()),
        ..provider.clone()
    };
    assert!(std::env::var_os("SYSTEM_OIDC_TEST_UNCONFIGURED_CLIENT_SECRET").is_none());
    assert!(
        exchange(
            &missing_secret,
            "valid",
            VERIFIER,
            "bound-login-nonce",
            "https://system.example/auth/callback",
            true
        )
        .await
        .is_err(),
        "a confidential client must never fall back to public authentication"
    );
    for case in ["wrong-issuer", "wrong-audience", "wrong-nonce", "expired"] {
        assert!(
            matches!(
                exchange(
                    &provider,
                    case,
                    VERIFIER,
                    "bound-login-nonce",
                    "https://system.example/auth/callback",
                    true
                )
                .await,
                Err(AppError::Unauthorized)
            ),
            "{case} must be rejected"
        );
    }
    server.abort();
    Ok(())
}
