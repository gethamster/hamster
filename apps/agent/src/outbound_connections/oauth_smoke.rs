//! Real loopback OAuth/PKCE and native encrypted vault; the harness callback is explicit.
//! The candidate browser qualification separately proves durable native session resumption.
use super::*;
use adam_oauth::{BrokerConfig, OAuthBroker, PendingStore, TokenVault, VaultKey};
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
struct Fixture(Child);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
#[tokio::test]
async fn actual_synthetic_pkce_exchange_and_owner_vault_isolation() -> anyhow::Result<()> {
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
    let db =
        adam_oauth::open_database(private.path().join("native-vault.sqlite").to_str().unwrap())
            .await?;
    let key = uuid::Uuid::new_v4().to_string();
    let vault = Arc::new(TokenVault::new(db.clone(), VaultKey::derive(&key)));
    let pending = Arc::new(PendingStore::new(db.clone()));
    let scope = format!("outbound-{}", uuid::Uuid::new_v4());
    let broker = OAuthBroker::new(
        BrokerConfig::new(&scope, "http://127.0.0.1:17511")
            .with_resource(format!("{origin}/resource")),
        vault.clone(),
        pending.clone(),
    )
    .with_http_client(http.clone());
    let owner = adam::ConnectionPrincipal::User {
        id: uuid::Uuid::new_v4().to_string(),
        issuer: Some("foundry".into()),
        attributes: None,
    };
    let hook = format!(
        "http://127.0.0.1:17511/eve/v1/connections/{scope}/callback/exact-original-attempt/synthetic-hook"
    );
    let (challenge, resume) = broker.start(&owner, &hook).await?;
    let consent = http
        .get(challenge.url.unwrap())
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
    let native_redirect =
        adam_oauth::handle_oauth_callback(callback.query().unwrap(), &pending, now).await;
    let exact = url::Url::parse(native_redirect.location().unwrap())?;
    assert_eq!(
        exact.path(),
        url::Url::parse(&hook)?.path(),
        "SDK stable callback must retain exact original hook"
    );
    let params = exact
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let token = broker
        .complete(&owner, Some(&serde_json::to_value(&resume)?), &params)
        .await?;
    let protected = http
        .get(format!("{origin}/read"))
        .bearer_auth(&token.access_token)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    assert!(protected.contains("synthetic-native-oauth"));
    assert!(
        broker
            .complete(&owner, Some(&serde_json::to_value(&resume)?), &params)
            .await
            .is_err(),
        "callback cannot exchange twice"
    );
    assert_eq!(
        broker.resolve_token(&owner).await?.unwrap().access_token,
        token.access_token
    );
    let other = adam::ConnectionPrincipal::User {
        id: uuid::Uuid::new_v4().to_string(),
        issuer: Some("foundry".into()),
        attributes: None,
    };
    assert!(
        broker.resolve_token(&other).await?.is_none(),
        "another credential owner cannot use this cached scope"
    );
    db.close().await;
    let persisted = std::fs::read(private.path().join("native-vault.sqlite"))?;
    assert!(
        !persisted
            .windows(token.access_token.len())
            .any(|w| w == token.access_token.as_bytes()),
        "native durable vault never stores plaintext access token"
    );
    let metrics: Value = http
        .get(format!("{origin}/_fixture/metrics"))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(metrics["tokenExchanges"], 1);
    assert_eq!(metrics["protectedReads"], 1);
    Ok(())
}
