//! Actual SDK app broker/vault and synthetic OAuth; owning authorization is mocked HTTP.
//! No live connection, model, native workflow or organization configuration is changed.
use super::*;
use adam::{AuthorizationCallback, CompleteAuthorizationRequest};
use adam_oauth::{PendingStore, TokenVault, VaultKey};
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

struct Fixture(Child);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
struct Environment(Vec<(&'static str, Option<String>)>);
impl Drop for Environment {
    fn drop(&mut self) {
        for (name, value) in &self.0 {
            unsafe {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
    }
}
fn scoped_client(org: &str, actor: &str, conversation: &str) -> anyhow::Result<FoundryClient> {
    let attributes = [
        ("foundry_organization_id", org),
        ("foundry_actor_id", actor),
        ("foundry_conversation_id", conversation),
    ]
    .into_iter()
    .map(|(k, v)| (k.into(), AuthAttributeValue::One(v.into())))
    .collect();
    FoundryClient::from_session(
        &SessionAuthContext {
            principal_type: "service".into(),
            principal_id: format!("foundry:{org}:{conversation}"),
            authenticator: "foundry-service".into(),
            issuer: Some("foundry".into()),
            subject: None,
            attributes,
        },
        "synthetic-org-chief-session",
    )
}
fn gated(client: FoundryClient, binding: &str, org: &str, scope: &str) -> provider::GatedProvider {
    provider::GatedProvider {
        client,
        binding_id: binding.into(),
        scope: format!("outbound-{binding}"),
        owner: org.into(),
        ownership: Ownership::Organization,
        inner: adam::connections::app_broker_authorization(scope),
    }
}

#[tokio::test]
#[ignore = "Isolated process-global SDK OAuth runtime and synthetic HTTP authorization fixture"]
async fn actual_sdk_organization_vault_fresh_guard_and_original_hook() -> anyhow::Result<()> {
    let private = tempfile::tempdir()?;
    let child = Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/evals/fixtures/synthetic_oauth_provider.py"
        ))
        .args([
            "--port",
            "0",
            "--native-origin",
            "http://127.0.0.1:17511",
            "--state",
        ])
        .arg(private.path().join("synthetic.sqlite"))
        .stdout(Stdio::piped())
        .spawn()?;
    let mut fixture = Fixture(child);
    let mut line = String::new();
    BufReader::new(fixture.0.stdout.take().unwrap()).read_line(&mut line)?;
    let origin = serde_json::from_str::<Value>(&line)?["origin"]
        .as_str()
        .unwrap()
        .to_owned();
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let db = adam_oauth::open_database(private.path().join("app-vault.sqlite").to_str().unwrap())
        .await?;
    let vault = Arc::new(TokenVault::new(
        db.clone(),
        VaultKey::derive("synthetic-org-vault-only"),
    ));
    let pending = Arc::new(PendingStore::new(db.clone()));
    adam::connections::install_oauth_runtime(
        &adam::connections::OAuthState {
            vault: vault.clone(),
            pending: pending.clone(),
        },
        "http://127.0.0.1:17511",
    );
    let org = uuid::Uuid::new_v4().to_string();
    let actor = uuid::Uuid::new_v4().to_string();
    let teammate = uuid::Uuid::new_v4().to_string();
    let conversation = uuid::Uuid::new_v4().to_string();
    let binding = uuid::Uuid::new_v4().to_string();
    let next_binding = uuid::Uuid::new_v4().to_string();
    let credential_scope = format!("outbound-org-{}", uuid::Uuid::new_v4());
    let approved = Arc::new(AtomicBool::new(false));
    let revoke_after_use = Arc::new(AtomicBool::new(false));
    let guards = Arc::new(AtomicUsize::new(0));
    let captured = Arc::new(Mutex::new(None::<Value>));
    let active = approved.clone();
    let revoke = revoke_after_use.clone();
    let count = guards.clone();
    let challenge = captured.clone();
    let expected_org = org.clone();
    let expected_actors = [actor.clone(), teammate.clone()];
    let app = axum::Router::new().route(
        "/internal/agent/conversations/{conversation}/operations",
        axum::routing::post(
            move |headers: axum::http::HeaderMap, axum::Json(body): axum::Json<Value>| {
                let active = active.clone();
                let revoke = revoke.clone();
                let count = count.clone();
                let challenge = challenge.clone();
                let expected_org = expected_org.clone();
                let expected_actors = expected_actors.clone();
                async move {
                    let mut validation =
                        jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::HS256);
                    validation.set_issuer(&["adam"]);
                    validation.set_audience(&["foundry-tools"]);
                    let claims = jsonwebtoken::decode::<Value>(
                        headers["x-adam-tool-assertion"].to_str().unwrap(),
                        &jsonwebtoken::DecodingKey::from_secret(
                            b"synthetic-org-service-key-32-bytes-only",
                        ),
                        &validation,
                    )
                    .unwrap()
                    .claims;
                    assert_eq!(claims["organization_id"], expected_org);
                    assert!(
                        expected_actors
                            .iter()
                            .any(|actor| claims["actor_id"] == *actor)
                    );
                    let value = match body["capability"].as_str().unwrap() {
                        "outbound.guard" => {
                            count.fetch_add(1, Ordering::SeqCst);
                            if body["arguments"]["phase"] == "use" && !active.load(Ordering::SeqCst)
                            {
                                return (
                                    axum::http::StatusCode::FORBIDDEN,
                                    axum::Json(json!({"denied":true})),
                                );
                            }
                            let state = if active.load(Ordering::SeqCst) {
                                "approved"
                            } else {
                                "pending"
                            };
                            if body["arguments"]["phase"] == "use"
                                && revoke.swap(false, Ordering::SeqCst)
                            {
                                active.store(false, Ordering::SeqCst);
                            }
                            json!({"state":state})
                        }
                        "outbound.challenge" => {
                            *challenge.lock().unwrap() = Some(body["arguments"].clone());
                            json!({"challengeUrl":"http://127.0.0.1/sign-in-on-owning-surface"})
                        }
                        "outbound.verified" => json!({"verified":true,"ownership":"organization"}),
                        _ => panic!("Unexpected mocked owning operation"),
                    };
                    (axum::http::StatusCode::OK, axum::Json(value))
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let _environment = Environment(
        ["ADAM_FOUNDRY_TOOLS_URL", "ADAM_FOUNDRY_SERVICE_SECRET"]
            .into_iter()
            .map(|key| (key, std::env::var(key).ok()))
            .collect(),
    );
    unsafe {
        std::env::set_var("ADAM_FOUNDRY_TOOLS_URL", format!("http://{address}/"));
        std::env::set_var(
            "ADAM_FOUNDRY_SERVICE_SECRET",
            "synthetic-org-service-key-32-bytes-only",
        );
    }
    let client = scoped_client(&org, &actor, &conversation)?;
    let provider = gated(client.clone(), &binding, &org, &credential_scope);
    assert_eq!(provider.credential_owner(), CredentialOwner::App);
    let request = TokenRequest {
        principal: adam::ConnectionPrincipal::App,
        connection: ConnectionAuthorizationContext {
            url: format!("{origin}/resource"),
        },
    };
    let wrong_user = TokenRequest {
        principal: adam::ConnectionPrincipal::User {
            id: actor.clone(),
            issuer: Some("foundry".into()),
            attributes: None,
        },
        ..request.clone()
    };
    assert!(provider.get_token(wrong_user).await.is_err());
    assert_eq!(
        guards.load(Ordering::SeqCst),
        0,
        "A human credential principal fails before owning/provider I/O"
    );
    let hook = format!(
        "http://127.0.0.1:17511/eve/v1/connections/outbound-{binding}/callback/original-app-attempt/synthetic-hook"
    );
    let started = provider
        .interactive()
        .unwrap()
        .start_authorization(request.clone(), hook.clone())
        .await?;
    let original = captured.lock().unwrap().clone().unwrap();
    assert_eq!(original["bindingId"], binding);
    assert_eq!(original["callbackUrl"], hook);
    let consent = http
        .get(original["authorizationUrl"].as_str().unwrap())
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let nonce = consent
        .split("name=\"nonce\" value=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    let redirect = http
        .post(format!("{origin}/authorize"))
        .form(&[("nonce", nonce), ("decision", "allow")])
        .send()
        .await?;
    assert_eq!(redirect.status(), http::StatusCode::SEE_OTHER);
    let callback = url::Url::parse(redirect.headers()["location"].to_str()?)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis() as u64;
    let redirected =
        adam_oauth::handle_oauth_callback(callback.query().unwrap(), &pending, now).await;
    let exact = url::Url::parse(redirected.location().unwrap())?;
    assert_eq!(
        exact.path(),
        url::Url::parse(&hook)?.path(),
        "Credential scope does not replace the original native attempt hook"
    );
    let params = exact
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let complete = CompleteAuthorizationRequest {
        principal: adam::ConnectionPrincipal::App,
        connection: request.connection.clone(),
        callback_url: hook,
        resume: started.resume,
        callback: AuthorizationCallback {
            method: "GET".into(),
            params,
            body: None,
        },
    };
    assert!(
        provider
            .interactive()
            .unwrap()
            .complete_authorization(complete.clone())
            .await
            .is_err(),
        "Native exchange waits for the owning organization's approval"
    );
    approved.store(true, Ordering::SeqCst);
    let mismatched = CompleteAuthorizationRequest {
        callback: AuthorizationCallback {
            params: std::collections::BTreeMap::from([("state".into(), "wrong-attempt".into())]),
            ..complete.callback.clone()
        },
        ..complete.clone()
    };
    assert!(
        provider
            .interactive()
            .unwrap()
            .complete_authorization(mismatched)
            .await
            .is_err()
    );
    let token = provider
        .interactive()
        .unwrap()
        .complete_authorization(complete)
        .await?;
    assert!(vault.get(&credential_scope, "app").await?.is_some());
    assert!(
        vault
            .get(
                &credential_scope,
                &adam_connections::principal::principal_key(&adam::ConnectionPrincipal::User {
                    id: actor.clone(),
                    issuer: Some("foundry".into()),
                    attributes: None,
                }),
            )
            .await?
            .is_none()
    );
    // Another eligible teammate/new binding shares this organization credential, not the original user's identity.
    let other = gated(
        scoped_client(&org, &teammate, &uuid::Uuid::new_v4().to_string())?,
        &next_binding,
        &org,
        &credential_scope,
    );
    let auth = AuthorizationContext::new("system_protected_read", None);
    let cached = auth
        .get_token(
            Arc::new(other),
            Some(adam::ToolAuthOptions {
                auth_key: Some(format!("outbound-{next_binding}")),
                connection: Some(request.connection.clone()),
                display_name: None,
            }),
        )
        .await?;
    assert_eq!(cached.token, token.token);
    let other_connection = adam::connections::app_broker_authorization(format!(
        "outbound-org-{}",
        uuid::Uuid::new_v4()
    ));
    assert!(
        other_connection.get_token(request.clone()).await.is_err(),
        "Another organization connection cannot use this cache"
    );
    let config = ProviderConfig {
        id: "synthetic-org".into(),
        label: "Synthetic organization source".into(),
        organization_id: org,
        resource_id: uuid::Uuid::new_v4().to_string(),
        resource_url: request.connection.url.clone(),
        authorization_origin: origin.clone(),
        read_url: format!("{origin}/read"),
        synthetic: true,
        ownership: Ownership::Organization,
    };
    client
        .execute("outbound.guard", json!({"bindingId":binding,"phase":"use"}))
        .await?;
    let body = protected_read(&config, &cached.token).await?;
    assert!(body.contains("synthetic-native-oauth"));
    assert_eq!(client.execute("outbound.verified",json!({"bindingId":binding,"contentDigest":format!("{:x}",Sha256::digest(body.as_bytes()))})).await?["verified"],true);
    revoke_after_use.store(true, Ordering::SeqCst);
    assert!(
        provider.get_token(request.clone()).await.is_err(),
        "Authority changed during cached-token retrieval must deny its result"
    );
    approved.store(false, Ordering::SeqCst);
    assert!(
        provider.get_token(request).await.is_err(),
        "Cached app token cannot bypass revocation"
    );
    let metrics: Value = http
        .get(format!("{origin}/_fixture/metrics"))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(metrics["tokenExchanges"], 1);
    assert_eq!(metrics["protectedReads"], 1);
    server.abort();
    db.close().await;
    let bytes = std::fs::read(private.path().join("app-vault.sqlite"))?;
    assert!(
        !bytes
            .windows(token.token.len())
            .any(|part| part == token.token.as_bytes()),
        "App vault persists encrypted tokens"
    );
    Ok(())
}
