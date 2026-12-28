use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::json;
use std::{
    future::Future,
    pin::Pin,
    sync::atomic::{AtomicUsize, Ordering},
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_json, method, path},
};

fn config(tenant: &str, provider: Provider) -> Config {
    Config {
        tenant: tenant.into(),
        owner: Owner::Tenant(tenant.into()),
        google_subject: "123456789012345678901".into(),
        google_email: "model@project.iam.gserviceaccount.com".into(),
        provider,
    }
}
fn openai() -> Provider {
    Provider::OpenAi {
        identity_provider_id: "idp_test".into(),
        service_account_id: "sa_test".into(),
    }
}
fn anthropic() -> Provider {
    Provider::Anthropic {
        organization_id: "00000000-0000-4000-8000-000000000001".into(),
        federation_rule_id: "fdrl_test".into(),
        service_account_id: "svac_test".into(),
        workspace_id: "wrkspc_test".into(),
    }
}
fn claims(c: &Config) -> serde_json::Value {
    json!({"iss":"https://accounts.google.com","aud":c.provider.audience(),"sub":c.google_subject,"email":c.google_email,"iat":now().unwrap(),"exp":now().unwrap()+3600})
}
fn jwt(value: serde_json::Value) -> String {
    format!(
        "{}.{}.signature",
        URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","kid":"test"}"#),
        URL_SAFE_NO_PAD.encode(value.to_string())
    )
}
struct FakeSource {
    token: String,
    calls: AtomicUsize,
}
impl IdentitySource for FakeSource {
    fn token<'a>(
        &'a self,
        _: &'a str,
        _: &'a CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<String>> + Send + 'a>> {
        Box::pin(async {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(self.token.clone())
        })
    }
}
fn reply(provider: &Provider, token: &str) -> serde_json::Value {
    json!({"access_token":token,"token_type":"Bearer","expires_in":600,"expires_at":now().unwrap()+600,"scope":if matches!(provider,Provider::OpenAi{..}) {"api.model.read api.model.request"} else {"workspace:inference"}})
}
async fn harness(provider: Provider) -> (Federation, MockServer, Arc<FakeSource>) {
    let cfg = config("tenant-a", provider);
    let source = Arc::new(FakeSource {
        token: jwt(claims(&cfg)),
        calls: AtomicUsize::new(0),
    });
    let server = MockServer::start().await;
    let mut federation = Federation::new(cfg, "tenant-a", source.clone()).unwrap();
    federation.endpoint = server.uri() + "/token";
    (federation, server, source)
}
#[test]
fn configuration_rejects_cross_tenant_and_malformed_bindings() {
    let c = config("tenant-a", openai());
    assert!(c.validate_for("tenant-a").is_ok());
    assert!(c.validate_for("tenant-b").is_err());
    for bad in ["", "12", "1234user"] {
        let bad = Config {
            google_subject: bad.into(),
            ..c.clone()
        };
        assert!(bad.validate_for("tenant-a").is_err());
    }
    for bad in ["model@example.com", "x\n@p.iam.gserviceaccount.com"] {
        let bad = Config {
            google_email: bad.into(),
            ..c.clone()
        };
        assert!(bad.validate_for("tenant-a").is_err());
    }
    let other = Config {
        owner: Owner::Tenant("other".into()),
        ..c.clone()
    };
    assert!(other.validate_for("tenant-a").is_err());
    let platform = Config {
        owner: Owner::Platform,
        ..c
    };
    assert!(platform.validate_for("tenant-a").is_ok());
    assert!(Config::from_json("{}", "tenant-a").is_err());
    assert!(Config::from_json(&" ".repeat(20000), "tenant-a").is_err());
    assert!(
        config(
            "tenant-a",
            Provider::OpenAi {
                identity_provider_id: "bad?url".into(),
                service_account_id: "x".into()
            }
        )
        .validate_for("tenant-a")
        .is_err()
    );
    let mut c = config("tenant-a", anthropic());
    if let Provider::Anthropic { workspace_id, .. } = &mut c.provider {
        *workspace_id = "default".into();
    }
    assert!(c.validate_for("tenant-a").is_err());
}
#[test]
fn google_claims_are_pinned_before_any_exchange() {
    let c = config("tenant-a", openai());
    let ts = now().unwrap();
    assert_eq!(
        identity::validate(&jwt(claims(&c)), &c, ts).unwrap(),
        ts + 3600
    );
    for (name, value) in [
        ("iss", json!("https://evil.test")),
        ("aud", json!("https://other.test")),
        ("sub", json!("other")),
        ("email", json!("other@project.iam.gserviceaccount.com")),
        ("exp", json!(ts)),
        ("iat", json!(ts + 500)),
        ("iat", json!(ts.saturating_sub(10000))),
        ("nbf", json!(ts + 100)),
    ] {
        let mut v = claims(&c);
        v[name] = value;
        assert!(identity::validate(&jwt(v), &c, ts).is_err(), "{name}");
    }
    for bad in ["", "a.b", "a.b.c", "a.b.c.d", "a.b. c"] {
        assert!(identity::validate(bad, &c, ts).is_err());
    }
    assert!(identity::validate(&"x".repeat(20000), &c, ts).is_err());
}
#[tokio::test]
async fn actual_openai_and_anthropic_wire_requests_are_scoped_and_cached() {
    for provider in [openai(), anthropic()] {
        let (f, server, source) = harness(provider.clone()).await;
        let expected = match provider.clone() {
            Provider::OpenAi {
                identity_provider_id,
                service_account_id,
            } => {
                json!({"grant_type":"urn:ietf:params:oauth:grant-type:token-exchange","subject_token_type":"urn:ietf:params:oauth:token-type:jwt","subject_token":source.token,"identity_provider_id":identity_provider_id,"service_account_id":service_account_id})
            }
            Provider::Anthropic {
                organization_id,
                federation_rule_id,
                service_account_id,
                workspace_id,
            } => {
                json!({"grant_type":"urn:ietf:params:oauth:grant-type:jwt-bearer","assertion":source.token,"organization_id":organization_id,"federation_rule_id":federation_rule_id,"service_account_id":service_account_id,"workspace_id":workspace_id})
            }
        };
        Mock::given(method("POST"))
            .and(path("/token"))
            .and(body_json(expected))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(reply(&provider, "private-token")),
            )
            .expect(1)
            .mount(&server)
            .await;
        let cancel = CancellationToken::new();
        let a = f.resolve(None, &cancel).await.unwrap();
        let b = f.resolve(None, &cancel).await.unwrap();
        assert_eq!(a.bearer(), b.bearer());
        assert!(!format!("{a:?}").contains("private-token"));
        assert_eq!(source.calls.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn responses_only_mappings_accept_the_live_provider_scope_family() {
    for scope in [
        "api.responses.write api.responses.read",
        "api.responses.read api.responses.write",
        "api.responses.write",
    ] {
        let (federation, server, _) = harness(openai()).await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token":"private-response-token", "token_type":"Bearer",
                "expires_in":600, "expires_at":now().unwrap()+600, "scope":scope
            })))
            .expect(1)
            .mount(&server)
            .await;
        let credential = federation.resolve(None, &CancellationToken::new()).await;
        assert!(credential.is_ok(), "provider scope {scope:?} was rejected");
        assert_eq!(credential.unwrap().bearer(), "private-response-token");
    }
}

#[tokio::test]
async fn response_scope_compatibility_never_admits_broader_or_ambiguous_permissions() {
    for scope in [
        "api.responses.read",
        "api.responses.write api.admin",
        "api.responses.write api.model.request",
        "api.responses.write api.files.write",
        "api.responses.write api.responses.write",
        "api.model.request api.model.request",
        "api.responses.write api.responses.read api.responses.read",
        "",
    ] {
        let (federation, server, _) = harness(openai()).await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token":"private-response-token", "token_type":"Bearer",
                "expires_in":600, "expires_at":now().unwrap()+600, "scope":scope
            })))
            .expect(1)
            .mount(&server)
            .await;
        assert!(
            federation
                .resolve(None, &CancellationToken::new())
                .await
                .is_err(),
            "unexpected provider scope {scope:?} was accepted"
        );
    }
}
#[tokio::test]
async fn concurrent_requests_share_one_exchange() {
    let (f, server, source) = harness(openai()).await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(reply(&openai(), "token")))
        .expect(1)
        .mount(&server)
        .await;
    let f = Arc::new(f);
    let mut tasks = Vec::new();
    for _ in 0..16 {
        let f = f.clone();
        tasks.push(tokio::spawn(async move {
            f.resolve(None, &CancellationToken::new()).await.unwrap()
        }));
    }
    for task in tasks {
        assert_eq!(task.await.unwrap().bearer(), "token");
    }
    assert_eq!(source.calls.load(Ordering::SeqCst), 1);
}
#[tokio::test]
async fn rejected_old_credential_does_not_invalidate_its_replacement() {
    let (f, server, _) = harness(openai()).await;
    let count = Arc::new(AtomicUsize::new(0));
    let calls = count.clone();
    Mock::given(method("POST"))
        .respond_with(move |_: &wiremock::Request| {
            let n = calls.fetch_add(1, Ordering::SeqCst);
            ResponseTemplate::new(200)
                .set_body_json(reply(&openai(), if n == 0 { "old" } else { "new" }))
        })
        .expect(2)
        .mount(&server)
        .await;
    let cancel = CancellationToken::new();
    assert_eq!(f.resolve(None, &cancel).await.unwrap().bearer(), "old");
    assert_eq!(
        f.resolve(Some("old"), &cancel).await.unwrap().bearer(),
        "new"
    );
    assert_eq!(
        f.resolve(Some("old"), &cancel).await.unwrap().bearer(),
        "new"
    );
}
#[tokio::test]
async fn failed_forced_refresh_cannot_return_rejected_cache() {
    let (f, server, _) = harness(openai()).await;
    let calls = Arc::new(AtomicUsize::new(0));
    Mock::given(method("POST"))
        .respond_with(move |_: &wiremock::Request| {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                ResponseTemplate::new(200).set_body_json(reply(&openai(), "old"))
            } else {
                ResponseTemplate::new(503).set_body_string("DO NOT LEAK THIS CREDENTIAL")
            }
        })
        .expect(3)
        .mount(&server)
        .await;
    let cancel = CancellationToken::new();
    f.resolve(None, &cancel).await.unwrap();
    let error = f.resolve(Some("old"), &cancel).await.unwrap_err();
    assert_eq!(error, Error::Provider);
    assert!(!error.to_string().contains("CREDENTIAL"));
    assert_eq!(f.resolve(None, &cancel).await.unwrap_err(), Error::Provider);
}
#[tokio::test]
async fn unsafe_response_scope_expiry_and_size_are_rejected() {
    for (field, value) in [
        ("scope", json!("org:admin")),
        ("expires_in", json!(99999)),
        ("expires_at", json!(now().unwrap())),
        ("token_type", json!("MAC")),
        ("access_token", json!("token\nvalue")),
    ] {
        let (f, server, _) = harness(openai()).await;
        let mut payload = reply(&openai(), "token");
        payload[field] = value;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(payload))
            .mount(&server)
            .await;
        assert!(
            f.resolve(None, &CancellationToken::new()).await.is_err(),
            "{field}"
        );
    }
    let (f, server, _) = harness(openai()).await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_string("x".repeat(40000)))
        .mount(&server)
        .await;
    assert_eq!(
        f.resolve(None, &CancellationToken::new())
            .await
            .unwrap_err(),
        Error::Provider
    );
}
struct Pending;
impl IdentitySource for Pending {
    fn token<'a>(
        &'a self,
        _: &'a str,
        _: &'a CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<String>> + Send + 'a>> {
        Box::pin(std::future::pending())
    }
}
#[tokio::test]
async fn cancellation_interrupts_refresh_and_lock_wait() {
    let f = Arc::new(
        Federation::new(config("tenant-a", openai()), "tenant-a", Arc::new(Pending)).unwrap(),
    );
    let leader_cancel = CancellationToken::new();
    let follower_cancel = CancellationToken::new();
    let leader = {
        let f = f.clone();
        let c = leader_cancel.clone();
        tokio::spawn(async move { f.resolve(None, &c).await })
    };
    tokio::task::yield_now().await;
    let follower = {
        let f = f.clone();
        let c = follower_cancel.clone();
        tokio::spawn(async move { f.resolve(None, &c).await })
    };
    follower_cancel.cancel();
    assert_eq!(follower.await.unwrap().unwrap_err(), Error::Cancelled);
    leader_cancel.cancel();
    assert_eq!(leader.await.unwrap().unwrap_err(), Error::Cancelled);
}
#[tokio::test(start_paused = true)]
async fn all_refresh_work_has_an_overall_deadline() {
    let f = Federation::new(config("tenant-a", openai()), "tenant-a", Arc::new(Pending)).unwrap();
    assert_eq!(
        f.resolve(None, &CancellationToken::new())
            .await
            .unwrap_err(),
        Error::Timeout
    );
}
#[tokio::test]
async fn separate_tenant_instances_never_share_tokens() {
    let (a, sa, _) = harness(openai()).await;
    let (mut b, sb, _) = harness(openai()).await;
    b.config.tenant = "tenant-b".into();
    b.config.owner = Owner::Tenant("tenant-b".into());
    for (server, token) in [(&sa, "a"), (&sb, "b")] {
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(reply(&openai(), token)))
            .expect(1)
            .mount(server)
            .await;
    }
    assert_eq!(
        a.resolve(None, &CancellationToken::new())
            .await
            .unwrap()
            .bearer(),
        "a"
    );
    assert_eq!(
        b.resolve(None, &CancellationToken::new())
            .await
            .unwrap()
            .bearer(),
        "b"
    );
}
#[test]
fn expiry_never_inflates_due_to_delivery_delay_or_identity_lifetime() {
    let provider = openai();
    let now = now().unwrap();
    let parsed: Reply = serde_json::from_value(reply(&provider, "x")).unwrap();
    let (_, ttl) = parsed
        .validate(&provider, now - 120, now, now + 100)
        .unwrap();
    assert!(ttl <= 450);
    let mut payload = reply(&provider, "x");
    payload.as_object_mut().unwrap().remove("expires_at");
    let parsed: Reply = serde_json::from_value(payload).unwrap();
    assert_eq!(
        parsed
            .validate(&provider, now, now, now + 3600)
            .unwrap_err(),
        Error::Expiration
    );
}

#[tokio::test]
async fn expiration_triggers_a_new_exchange_and_redirects_never_leak_identity() {
    let (f, server, source) = harness(openai()).await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(reply(&openai(), "token")))
        .expect(2)
        .mount(&server)
        .await;
    f.resolve(None, &CancellationToken::new()).await.unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(571)).await;
    tokio::time::resume();
    f.resolve(None, &CancellationToken::new()).await.unwrap();
    assert_eq!(source.calls.load(Ordering::SeqCst), 2);
    let (f, origin, _) = harness(openai()).await;
    let foreign = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(307).insert_header("location", foreign.uri()))
        .mount(&origin)
        .await;
    assert_eq!(
        f.resolve(None, &CancellationToken::new())
            .await
            .unwrap_err(),
        Error::Provider
    );
    assert!(foreign.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn already_cancelled_caller_never_receives_a_ready_cached_credential() {
    let (f, server, _) = harness(openai()).await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(reply(&openai(), "token")))
        .expect(1)
        .mount(&server)
        .await;
    f.resolve(None, &CancellationToken::new()).await.unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    for _ in 0..128 {
        assert_eq!(
            f.resolve(None, &cancel).await.unwrap_err(),
            Error::Cancelled
        );
    }
}

#[test]
fn the_outcome_unknown_marker_keeps_its_wire_value() {
    // Renaming it is a protocol break: deployed brokers and agents would stop recognising it.
    assert_eq!(OUTCOME_UNKNOWN, "model_relay_outcome_unknown");
    assert_eq!(CODE_OVER_CONTEXT, "context_length_exceeded");
}
