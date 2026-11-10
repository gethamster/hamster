use super::*;
use crate::test_fixture::{Fixture, fixture, mint};
use axum::{
    Router,
    body::Body,
    http::{Method, Request},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use system_github_authority::fake::{self, GitHub};
use tower::ServiceExt;

/// The access fixture with tenant A and tenant B Studios and the fake GitHub App.
struct Broker {
    fixture: Fixture,
    router: Router,
    github: GitHub,
}

const MEMBER: Uuid = Uuid::from_u128(0x1111_1111_1111_4111_8111_1111_1111_1111);
const STRANGER: Uuid = Uuid::from_u128(0x2222_2222_2222_4222_8222_2222_2222_2222);

fn register(fixture: &Fixture, tenant: &str) {
    let store = &fixture.app.store;
    let issuer = fixture.app.config.issuer.clone();
    let ca = store
        .registration("tenant-a")
        .expect("registration")
        .and_then(|r| r.issuer_ca_pem);
    if store.binding(tenant).expect("binding").is_none() {
        let mut binding = store.prepare(tenant).expect("prepare");
        binding.tenant_principal =
            system_identity::Principal::new(&issuer, format!("tenant:{tenant}"))
                .expect("principal")
                .gateway_subject();
        store.publish(binding).expect("publish");
    }
    store
        .register_identity(
            tenant,
            &crate::store::Registration {
                owner_subject: None,
                studio_subject: Some(format!("studio:{tenant}")),
                principal: system_identity::Principal::new(&issuer, format!("tenant:{tenant}"))
                    .expect("principal"),
                audience: fixture.app.config.audience.clone(),
                issuer_ca_pem: ca,
            },
        )
        .expect("register");
}

async fn broker() -> Broker {
    broker_with(|_, _| {}).await
}

/// [`broker`], with the configuration adjusted first.
async fn broker_with(adjust: impl FnOnce(&mut crate::config::Config, &Fixture)) -> Broker {
    let fixture = fixture().await;
    register(&fixture, "tenant-a");
    register(&fixture, "tenant-b");
    let (github, url) = GitHub::serve().await.expect("fake GitHub");
    let mut config = (*fixture.app.config).clone();
    config.github = Some(Arc::new(authority::App::fixture(1, &url)));
    adjust(&mut config, &fixture);
    let app = App {
        config: Arc::new(config),
        ..fixture.app.clone()
    };
    Broker {
        router: crate::router(app),
        fixture,
        github,
    }
}

fn link(code: &str, member: Uuid, installation: Option<u64>) -> Value {
    json!({"code": code, "redirectUri": "https://acme.example/cb", "member": member, "installation": installation})
}

fn listing(member: Uuid, installation: u64) -> String {
    wire::path(
        wire::route::REPOSITORIES,
        &[
            ("member", &member.to_string()),
            ("id", &installation.to_string()),
        ],
    )
}

fn binders(pairs: &[(u64, Uuid)]) -> Value {
    let binders: Vec<Value> = pairs
        .iter()
        .map(|(repository, member)| json!({"repositoryId": repository, "member": member}))
        .collect();
    json!({"installation": 7, "binders": binders})
}

impl Broker {
    async fn call(
        &self,
        subject: &str,
        method: Method,
        path: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let token = mint(&self.fixture.state, subject);
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(if body.is_null() {
                Body::empty()
            } else {
                Body::from(body.to_string())
            })
            .expect("request");
        let response = self
            .router
            .clone()
            .oneshot(request)
            .await
            .expect("response");
        let status = response.status();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        let text = String::from_utf8_lossy(&bytes);
        // No user token, refresh token or client secret ever reaches a response.
        for secret in ["ghu_", "ghr_", fake::CLIENT_SECRET] {
            assert!(!text.contains(secret), "{path} leaked {secret}: {text}");
        }
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn studio(
        &self,
        tenant: &str,
        method: Method,
        path: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        self.call(&format!("studio:{tenant}"), method, path, body)
            .await
    }

    /// Tenant A's member links as `writer`, who reaches both repositories of 7.
    async fn linked(&self) {
        self.link_as("tenant-a", "writer", MEMBER).await;
    }

    async fn link_as(&self, tenant: &str, code: &str, member: Uuid) {
        let (status, linked) = self
            .studio(
                tenant,
                Method::POST,
                wire::route::LINK,
                link(code, member, None),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{linked}");
    }

    fn record(&self, tenant: &str) -> crate::store::GitHubTenant {
        self.fixture
            .app
            .store
            .github_tenant(tenant)
            .expect("record")
    }
}

#[tokio::test]
async fn link_connects_only_installations_the_member_can_push_to_and_stores_their_credential() {
    let broker = broker().await;
    let (status, linked) = broker
        .studio(
            "tenant-a",
            Method::POST,
            "/v1/github/link",
            json!({"code": "writer", "redirectUri": "https://acme.example/cb", "member": MEMBER, "installation": null}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{linked}");
    let linked: wire::Linked = serde_json::from_value(linked).expect("linked");
    assert_eq!(linked.account.login, "writer");
    // 8 is read-only for the member and 9 belongs to another App.
    assert_eq!(
        linked
            .installations
            .iter()
            .map(|i| i.id)
            .collect::<Vec<_>>(),
        vec![7]
    );
    assert!(!linked.forbidden);
    let record = broker.record("tenant-a");
    assert_eq!(
        record.installations().into_iter().collect::<Vec<_>>(),
        vec![7]
    );
    assert_eq!(record.links[&MEMBER].account.login, "writer");
    assert_eq!(record.links[&MEMBER].reach, [(7, [2, 3].into())].into());
    let writes = broker
        .fixture
        .state
        .provider_writes
        .lock()
        .expect("writes")
        .clone();
    assert_eq!(writes.len(), 2);
    assert_eq!(
        (writes[0].0.as_str(), writes[0].1.as_str()),
        ("CreateProvider", authority::user_provider(MEMBER).as_str())
    );
    assert_eq!(writes[0].2[authority::USER_CREDENTIAL], "ghu_writer");
    assert_eq!(writes[1].0, "ConfigureProviderRefresh");
    // The gateway refreshes with the App's client secret, which Studio never had.
    assert_eq!(writes[1].2["client_secret"], fake::CLIENT_SECRET);
    assert_eq!(writes[1].2["refresh_token"], "ghr_fixture");

    // An installation GitHub named that the member can only read is refused.
    let (status, linked) = broker
        .studio(
            "tenant-a",
            Method::POST,
            "/v1/github/link",
            json!({"code": "writer", "redirectUri": "https://acme.example/cb", "member": MEMBER, "installation": 8}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(linked["forbidden"], true);
    assert!(!broker.record("tenant-a").installations().contains(&8));

    let (status, identity) = broker
        .studio("tenant-a", Method::GET, "/v1/github/app", Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        identity,
        json!({"appId": 1, "clientId": fake::CLIENT_ID, "slug": "fixture", "callbackUrl": null, "own": false})
    );
    let (_, links) = broker
        .studio("tenant-a", Method::GET, "/v1/github/links", Value::Null)
        .await;
    assert_eq!(links, json!({"members": [MEMBER], "installations": [7]}));
}

/// A workspace enrolled before enrollment imported the GitHub provider profiles
/// gets them at link, on both gateways in dual runtime, before the member's
/// credential is saved; a later link imports nothing again.
#[tokio::test]
async fn linking_imports_the_github_profiles_a_workspace_lacks_on_every_gateway() {
    let broker = broker_with(|config, fixture| {
        config.standard_runtime = Some(crate::runtime::StandardRuntime {
            gateway_endpoint: fixture.standard_endpoint.clone(),
            sandbox_image: config.sandbox_image.clone(),
            sandbox_resource_profile: config.sandbox_resource_profile,
            owner_placements: config.owner_placements.clone(),
            owner_policies: config.owner_policies.clone(),
        });
    })
    .await;
    let imports = || {
        let mut imports = broker
            .fixture
            .state
            .profile_imports
            .lock()
            .expect("profile imports")
            .clone();
        imports.sort();
        imports
    };
    assert!(imports().is_empty(), "registered without enrollment");
    broker.linked().await;
    let workspace = broker
        .fixture
        .app
        .store
        .binding("tenant-a")
        .expect("binding")
        .expect("tenant-a")
        .workspace_id;
    let expected: Vec<String> = ["docker", "standard"]
        .iter()
        .flat_map(|gateway| {
            [authority::REPO_PROVIDER_TYPE, authority::USER_PROVIDER_TYPE]
                .map(|profile| format!("{gateway}/{workspace}/{profile}"))
        })
        .collect();
    assert_eq!(imports(), expected);
    broker.linked().await;
    assert_eq!(imports(), expected);
}

#[tokio::test]
async fn tenant_b_cannot_mint_list_or_read_tenant_a_installation() {
    let broker = broker().await;
    broker.linked().await;
    let mints = broker.github.calls("POST", "/access_tokens").len();
    for (method, path, body) in [
        (Method::GET, "/v1/github/installations/7", Value::Null),
        (Method::GET, &listing(MEMBER, 7) as &str, Value::Null),
        (Method::POST, "/v1/github/tokens", binders(&[(2, MEMBER)])),
        (Method::POST, "/v1/github/checks", binders(&[(2, MEMBER)])),
    ] {
        let (status, body) = broker.studio("tenant-b", method, path, body).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
        assert_eq!(
            body["error"]["code"], "installation_not_connected",
            "{path}"
        );
    }
    assert_eq!(broker.github.calls("POST", "/access_tokens").len(), mints);
    // Tenant B disconnecting the installation changes nothing for tenant A.
    let (status, _) = broker
        .studio(
            "tenant-b",
            Method::DELETE,
            "/v1/github/installations/7",
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(broker.record("tenant-a").installations().contains(&7));
    // Tenant A's own Studio reads, lists and mints.
    let (status, found) = broker
        .studio(
            "tenant-a",
            Method::GET,
            "/v1/github/installations/7",
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(found["permissions"]["contents"], "write");
    let (status, listed) = broker
        .studio("tenant-a", Method::GET, &listing(MEMBER, 7), Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["repositories"][0]["full_name"], "acme/two");
    let (status, minted) = broker
        .studio(
            "tenant-a",
            Method::POST,
            "/v1/github/tokens",
            binders(&[(2, MEMBER)]),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{minted}");
    assert_eq!(minted["outcomes"], json!(["write"]));
    assert!(minted["token"]["token"].is_string());
    assert_eq!(broker.github.minted().last(), Some(&vec![2]));
}

#[tokio::test]
async fn a_tenant_disconnecting_its_installation_ends_every_members_standing_there() {
    let broker = broker().await;
    broker.link_as("tenant-a", "writer", MEMBER).await;
    broker.link_as("tenant-a", "admin", STRANGER).await;
    let (status, _) = broker
        .studio(
            "tenant-a",
            Method::DELETE,
            &wire::path(wire::route::INSTALLATION, &[("id", "7")]),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, links) = broker
        .studio("tenant-a", Method::GET, wire::route::LINKS, Value::Null)
        .await;
    assert_eq!(links["installations"], json!([]));
    let mints = broker.github.minted().len();
    for (method, path, body) in [
        (Method::GET, listing(MEMBER, 7), Value::Null),
        (Method::GET, listing(STRANGER, 7), Value::Null),
        (
            Method::POST,
            wire::route::CHECKS.to_owned(),
            binders(&[(2, MEMBER), (3, STRANGER)]),
        ),
        (
            Method::POST,
            wire::route::TOKENS.to_owned(),
            binders(&[(2, MEMBER), (3, STRANGER)]),
        ),
    ] {
        let (status, body) = broker.studio("tenant-a", method, &path, body).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
        assert_eq!(
            body["error"]["code"],
            Refusal::InstallationNotConnected.code(),
            "{path}"
        );
    }
    assert_eq!(broker.github.minted().len(), mints);
}

#[tokio::test]
async fn a_repository_that_left_the_installation_is_not_covered_not_denied() {
    let broker = broker().await;
    broker.linked().await;
    broker.github.leave(3);
    let (status, decided) = broker
        .studio(
            "tenant-a",
            Method::POST,
            wire::route::TOKENS,
            binders(&[(2, MEMBER), (3, MEMBER)]),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{decided}");
    assert_eq!(decided["outcomes"], json!(["write", "notCovered"]));
    assert_eq!(broker.github.minted().last(), Some(&vec![2]));
}

#[tokio::test]
async fn only_a_tenant_studio_reaches_the_github_routes() {
    let broker = broker().await;
    broker.linked().await;
    let (status, body) = broker
        .call(
            "tenant:tenant-a",
            Method::POST,
            "/v1/github/tokens",
            binders(&[(2, MEMBER)]),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "studio_required");
    let (status, _) = broker
        .call("studio:unknown", Method::GET, "/v1/github/app", Value::Null)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_binder_not_linked_in_the_calling_tenant_gets_nothing_even_with_write() {
    let broker = broker().await;
    broker.linked().await;
    // STRANGER's account would answer write, but no exchange ever linked them here.
    broker.github.answer("writer", "write");
    let checks = broker.github.calls("GET", "/permission").len();
    let (status, decided) = broker
        .studio(
            "tenant-a",
            Method::POST,
            "/v1/github/tokens",
            binders(&[(2, STRANGER)]),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{decided}");
    assert_eq!(decided["outcomes"], json!(["notLinked"]));
    assert!(decided["token"].is_null());
    assert_eq!(broker.github.calls("GET", "/permission").len(), checks);
    // Beside a linked binder, the unlinked one adds nothing to the token.
    let (_, decided) = broker
        .studio(
            "tenant-a",
            Method::POST,
            "/v1/github/tokens",
            binders(&[(2, MEMBER), (3, STRANGER)]),
        )
        .await;
    assert_eq!(decided["outcomes"], json!(["write", "notLinked"]));
    let minted = broker.github.calls("POST", "/access_tokens");
    assert_eq!(
        minted.last().expect("minted").body["repository_ids"],
        json!([2])
    );
    // A member linked in tenant A is no binder for tenant B either.
    let (status, _) = broker
        .studio(
            "tenant-b",
            Method::POST,
            "/v1/github/link",
            json!({"code": "writer", "redirectUri": "https://b.example/cb", "member": STRANGER, "installation": null}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, decided) = broker
        .studio(
            "tenant-b",
            Method::POST,
            "/v1/github/tokens",
            binders(&[(2, MEMBER)]),
        )
        .await;
    assert_eq!(decided["outcomes"], json!(["notLinked"]));
    assert!(decided["token"].is_null());
}

#[tokio::test]
async fn a_binder_who_lost_write_is_denied_and_nothing_is_recorded() {
    let broker = broker().await;
    broker.linked().await;
    let before = broker.record("tenant-a");
    broker.github.answer("writer", "read");
    let (status, decided) = broker
        .studio(
            "tenant-a",
            Method::POST,
            "/v1/github/tokens",
            binders(&[(2, MEMBER)]),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{decided}");
    assert_eq!(decided["outcomes"], json!(["denied"]));
    assert!(decided["token"].is_null());
    assert_eq!(broker.record("tenant-a"), before);
    // The minted check token was given back.
    assert_eq!(broker.github.calls("DELETE", "installation/token").len(), 1);
}

#[tokio::test]
async fn a_transient_github_error_mints_nothing_and_changes_nothing() {
    let broker = broker().await;
    broker.linked().await;
    let before = broker.record("tenant-a");
    for status in ["502", "429", "403"] {
        broker.github.answer("writer", status);
        let (code, body) = broker
            .studio(
                "tenant-a",
                Method::POST,
                "/v1/github/tokens",
                binders(&[(2, MEMBER)]),
            )
            .await;
        assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE, "{status}: {body}");
        assert!(body.get("token").is_none());
    }
    assert_eq!(broker.record("tenant-a"), before);
}

#[tokio::test]
async fn requested_permissions_cannot_exceed_the_installations() {
    let broker = broker().await;
    broker.linked().await;
    for permissions in [
        json!({"administration": "write"}),
        json!({"contents": "admin"}),
        json!({"metadata": "write"}),
    ] {
        let mut request = binders(&[(2, MEMBER)]);
        request["permissions"] = permissions.clone();
        let (status, body) = broker
            .studio("tenant-a", Method::POST, "/v1/github/tokens", request)
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{permissions}");
        assert_eq!(body["error"]["code"], "permissions_exceed_installation");
    }
    let mut request = binders(&[(2, MEMBER)]);
    request["permissions"] = json!({"contents": "read"});
    let (status, body) = broker
        .studio("tenant-a", Method::POST, "/v1/github/tokens", request)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // The read-only request is what GitHub was asked to mint.
    let minted = broker.github.calls("POST", "/access_tokens");
    assert_eq!(
        minted.last().expect("minted").body["permissions"],
        json!({"contents": "read"})
    );
}

/// Only a named permission set needs the live installation; without one the
/// mint itself is the one App call, and GitHub refuses a gone installation.
#[tokio::test]
async fn a_token_without_named_permissions_skips_the_installation_lookup() {
    let broker = broker().await;
    broker.linked().await;
    let lookups = || broker.github.calls("GET", "app/installations/7").len();
    let before = lookups();
    let (status, body) = broker
        .studio(
            "tenant-a",
            Method::POST,
            "/v1/github/tokens",
            binders(&[(2, MEMBER)]),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(lookups(), before);
    let mut named = binders(&[(2, MEMBER)]);
    named["permissions"] = json!({"contents": "read"});
    let (status, _) = broker
        .studio("tenant-a", Method::POST, "/v1/github/tokens", named)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(lookups(), before + 1);
    // An installation the tenant's record holds but GitHub no longer has.
    broker
        .fixture
        .app
        .store
        .update_github_tenant("tenant-a", |record| {
            for link in record.links.values_mut() {
                link.reach.insert(404, [2].into());
            }
        })
        .await
        .expect("record");
    let mut gone = binders(&[(2, MEMBER)]);
    gone["installation"] = json!(404);
    let (status, body) = broker
        .studio("tenant-a", Method::POST, "/v1/github/tokens", gone)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], Refusal::GitHubNotFound.code());
}

#[tokio::test]
async fn checks_decide_without_a_token_and_unlinking_ends_a_members_standing() {
    let broker = broker().await;
    broker.linked().await;
    // Another member keeps installation 7 connected after MEMBER unlinks.
    broker.link_as("tenant-a", "admin", STRANGER).await;
    broker.github.answer("writer", "write");
    let (status, decided) = broker
        .studio(
            "tenant-a",
            Method::POST,
            "/v1/github/checks",
            binders(&[(2, MEMBER)]),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(decided["outcomes"], json!(["write"]));
    assert!(decided["token"].is_null());
    // A check mints only metadata access, so it names no permissions.
    let mut named = binders(&[(2, MEMBER)]);
    named["permissions"] = json!({"contents": "read"});
    let (status, _) = broker
        .studio("tenant-a", Method::POST, "/v1/github/checks", named)
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let minted = broker.github.calls("POST", "/access_tokens").len();
    assert_eq!(
        broker.github.calls("DELETE", "installation/token").len(),
        minted
    );
    let (status, _) = broker
        .studio(
            "tenant-a",
            Method::DELETE,
            &format!("/v1/github/links/{MEMBER}"),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, decided) = broker
        .studio(
            "tenant-a",
            Method::POST,
            "/v1/github/checks",
            binders(&[(2, MEMBER)]),
        )
        .await;
    assert_eq!(decided["outcomes"], json!(["notLinked"]));
    // A caller cannot name the repository: the name comes from GitHub.
    let (status, _) = broker
        .studio(
            "tenant-a",
            Method::POST,
            "/v1/github/tokens",
            json!({"installation": 7, "binders": [{"repositoryId": 3, "fullName": "acme/two", "member": MEMBER}], "permissions": null}),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn standing_on_a_repository_the_binder_can_push_to_gets_no_token_for_another() {
    let broker = broker().await;
    broker.linked().await;
    let (status, linked) = broker
        .studio(
            "tenant-a",
            Method::POST,
            "/v1/github/link",
            json!({"code": "two-only", "redirectUri": "https://acme.example/cb", "member": STRANGER, "installation": null}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{linked}");
    // STRANGER is linked as `two-only`, who can push to acme/two (id 2) only.
    let (status, decided) = broker
        .studio(
            "tenant-a",
            Method::POST,
            "/v1/github/tokens",
            binders(&[(3, STRANGER), (2, STRANGER)]),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{decided}");
    assert_eq!(decided["outcomes"], json!(["denied", "write"]));
    assert_eq!(broker.github.minted().last(), Some(&vec![2]));
}

#[tokio::test]
async fn a_tenant_lists_and_binds_only_what_a_member_linked_now_reaches() {
    let broker = broker().await;
    // MEMBER reaches only acme/two of installation 7.
    broker.link_as("tenant-a", "two-only", MEMBER).await;
    let (status, listed) = broker
        .studio("tenant-a", Method::GET, &listing(MEMBER, 7), Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let names: Vec<&str> = listed["repositories"]
        .as_array()
        .expect("repositories")
        .iter()
        .filter_map(|repository| repository["full_name"].as_str())
        .collect();
    assert_eq!(names, vec!["acme/two"]);
    // A member the tenant never linked lists nothing.
    let (status, body) = broker
        .studio("tenant-a", Method::GET, &listing(STRANGER, 7), Value::Null)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], Refusal::MemberNotLinked.code());
    // Tenant B never sees tenant A's installation, under any member.
    for member in [MEMBER, STRANGER] {
        let (status, body) = broker
            .studio("tenant-b", Method::GET, &listing(member, 7), Value::Null)
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            body["error"]["code"],
            Refusal::InstallationNotConnected.code()
        );
    }
    // Once MEMBER unlinks, nothing they brought remains: no installation, no
    // listing, nothing to bind or mint on.
    let (status, _) = broker
        .studio(
            "tenant-a",
            Method::DELETE,
            &wire::path(wire::route::MEMBER, &[("member", &MEMBER.to_string())]),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, links) = broker
        .studio("tenant-a", Method::GET, wire::route::LINKS, Value::Null)
        .await;
    assert_eq!(links, json!({"members": [], "installations": []}));
    let mints = broker.github.minted().len();
    for (method, path, body) in [
        (Method::GET, listing(MEMBER, 7), Value::Null),
        (
            Method::POST,
            wire::route::CHECKS.to_owned(),
            binders(&[(2, MEMBER)]),
        ),
        (
            Method::POST,
            wire::route::TOKENS.to_owned(),
            binders(&[(2, MEMBER)]),
        ),
    ] {
        let (status, body) = broker.studio("tenant-a", method, &path, body).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
        assert_eq!(
            body["error"]["code"],
            Refusal::InstallationNotConnected.code()
        );
    }
    assert_eq!(broker.github.minted().len(), mints);
}

#[tokio::test]
async fn a_relink_replaces_the_stored_credential_in_place() {
    let broker = broker().await;
    broker.linked().await;
    broker.linked().await;
    let writes: Vec<(String, String)> = broker
        .fixture
        .state
        .provider_writes
        .lock()
        .expect("writes")
        .iter()
        .map(|(method, name, _)| (method.clone(), name.clone()))
        .collect();
    let member = authority::user_provider(MEMBER);
    // The second create meets the first provider, so it is updated, then re-armed.
    assert_eq!(
        writes,
        [
            "CreateProvider",
            "ConfigureProviderRefresh",
            "UpdateProvider",
            "ConfigureProviderRefresh",
        ]
        .map(|method| (method.to_owned(), member.clone()))
        .to_vec()
    );
}

#[tokio::test]
async fn deleting_a_tenant_deletes_its_github_record() {
    let broker = broker().await;
    broker.linked().await;
    let store = &broker.fixture.app.store;
    assert!(broker.record("tenant-a").links.contains_key(&MEMBER));
    store.remove("tenant-a").expect("removed");
    assert_eq!(
        store.github_tenant("tenant-a").expect("record"),
        Default::default()
    );
    // A change after the removal is refused. One running during the removal
    // waits for the same lock, so it sees the removal too.
    assert!(
        store
            .update_github_tenant("tenant-a", |record| record.links.clear())
            .await
            .is_err()
    );
    assert_eq!(
        store.github_tenant("tenant-a").expect("record"),
        Default::default()
    );
}

/// The tenant's own App's credentials, as an administrator gives them.
fn credentials(app_id: u64, private_key: &str) -> Value {
    json!({"credentials": {
        "appId": app_id, "clientId": fake::TENANT_CLIENT_ID, "slug": fake::TENANT_SLUG,
        "privateKey": private_key, "clientSecret": fake::TENANT_CLIENT_SECRET,
    }})
}

impl Broker {
    /// The App tenant `tenant`'s Studio learns.
    async fn held(&self, tenant: &str) -> wire::AppIdentity {
        let (status, held) = self
            .studio(tenant, Method::GET, wire::route::APP, Value::Null)
            .await;
        assert_eq!(status, StatusCode::OK, "{held}");
        serde_json::from_value(held).expect("identity")
    }
}

#[tokio::test]
async fn a_tenant_created_app_serves_only_that_tenant_and_its_key_stays_here() {
    let broker = broker().await;
    let key = fake::rsa_key();
    broker.github.tenant_app(&key);
    let (status, set) = broker
        .studio(
            "tenant-a",
            Method::PUT,
            wire::route::APP,
            json!({"manifest": {"code": "created"}}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{set}");
    for secret in [fake::TENANT_CLIENT_SECRET, key.as_str()] {
        assert!(!set.to_string().contains(secret));
    }
    // Its own App, with no shared callback: GitHub returns to the tenant's own host.
    let own = broker.held("tenant-a").await;
    assert_eq!(
        (own.app_id, own.slug.as_str(), own.callback_url, own.own),
        (fake::TENANT_APP_ID, fake::TENANT_SLUG, None, Some(true))
    );
    assert_eq!(broker.held("tenant-b").await.own, Some(false));
    assert_eq!(broker.held("tenant-b").await.app_id, 1);
    let stored: Vec<_> = std::fs::read_dir(broker.fixture.app.config.state_dir.clone())
        .expect("state")
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("github-app-")
        })
        .collect();
    assert_eq!(stored.len(), 1);
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = stored[0].metadata().expect("metadata").permissions().mode();
        assert_eq!(mode & 0o077, 0);
    }

    // A member links through the tenant's App, whose own client secret refreshes it.
    broker.linked().await;
    assert_eq!(
        broker.record("tenant-a").links[&MEMBER].reach,
        [(9, [2, 3].into())].into()
    );
    let writes = broker
        .fixture
        .state
        .provider_writes
        .lock()
        .expect("writes")
        .clone();
    assert_eq!(
        writes.last().expect("refresh").2["client_secret"],
        fake::TENANT_CLIENT_SECRET
    );
    let (status, decided) = broker
        .studio(
            "tenant-a",
            Method::POST,
            wire::route::TOKENS,
            json!({"installation": 9, "binders": [{"repositoryId": 2, "member": MEMBER}]}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{decided}");
    assert!(decided["token"]["token"].is_string());
    // The other tenant still links through the platform App.
    broker.link_as("tenant-b", "writer", STRANGER).await;
    assert_eq!(
        broker.record("tenant-b").links[&STRANGER].reach,
        [(7, [2, 3].into())].into()
    );

    // Deleting the tenant deletes its App with it.
    broker
        .fixture
        .app
        .store
        .remove("tenant-a")
        .expect("removed");
    assert!(
        broker
            .fixture
            .app
            .store
            .tenant_app("tenant-a")
            .expect("read")
            .is_none()
    );
}

#[tokio::test]
async fn switching_apps_starts_the_tenants_record_over_and_a_new_key_keeps_it() {
    let broker = broker().await;
    let key = fake::rsa_key();
    broker.github.tenant_app(&key);
    broker.linked().await;
    assert!(!broker.record("tenant-a").links.is_empty());
    let (status, _) = broker
        .studio(
            "tenant-a",
            Method::PUT,
            wire::route::APP,
            credentials(fake::TENANT_APP_ID, &key),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(broker.record("tenant-a").links.is_empty());
    // The same App again, as after rotating its key: links stay.
    broker.linked().await;
    let (status, _) = broker
        .studio(
            "tenant-a",
            Method::PUT,
            wire::route::APP,
            credentials(fake::TENANT_APP_ID, &key),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!broker.record("tenant-a").links.is_empty());
    // Back to the platform App: the record starts over again.
    let (status, _) = broker
        .studio("tenant-a", Method::DELETE, wire::route::APP, Value::Null)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(broker.record("tenant-a").links.is_empty());
    let platform = broker.held("tenant-a").await;
    assert_eq!((platform.app_id, platform.own), (1, Some(false)));
    // Returning twice changes nothing.
    broker.linked().await;
    let (status, _) = broker
        .studio("tenant-a", Method::DELETE, wire::route::APP, Value::Null)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!broker.record("tenant-a").links.is_empty());
}

#[tokio::test]
async fn an_app_github_does_not_accept_changes_nothing() {
    let broker = broker().await;
    let key = fake::rsa_key();
    broker.github.tenant_app(&key);
    broker.linked().await;
    for refused in [
        credentials(fake::TENANT_APP_ID, "not a key"),
        // A key GitHub does not know under that App ID.
        credentials(3, &key),
        json!({"credentials": {
            "appId": fake::TENANT_APP_ID, "clientId": fake::TENANT_CLIENT_ID, "slug": "not a slug",
            "privateKey": key, "clientSecret": fake::TENANT_CLIENT_SECRET,
        }}),
        // A client secret that is not the App's own.
        json!({"credentials": {
            "appId": fake::TENANT_APP_ID, "clientId": fake::TENANT_CLIENT_ID, "slug": fake::TENANT_SLUG,
            "privateKey": key, "clientSecret": "mistyped",
        }}),
        json!({"manifest": {"code": fake::SPENT_CODE}}),
    ] {
        let (status, body) = broker
            .studio("tenant-a", Method::PUT, wire::route::APP, refused)
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], Refusal::AppRefused.code());
    }
    let held = broker.held("tenant-a").await;
    assert_eq!((held.app_id, held.own), (1, Some(false)));
    assert!(broker.record("tenant-a").links.contains_key(&MEMBER));
    assert!(
        broker
            .fixture
            .app
            .store
            .tenant_app("tenant-a")
            .expect("read")
            .is_none()
    );
}

#[tokio::test]
async fn a_change_of_app_is_the_app_the_tenant_gets_next() {
    let broker = broker().await;
    let key = fake::rsa_key();
    broker.github.tenant_app(&key);
    // Studio learns the App before it changes it, so the one held is kept in
    // memory each time. A change must not answer from it.
    assert_eq!(broker.held("tenant-a").await.own, Some(false));
    let (status, _) = broker
        .studio(
            "tenant-a",
            Method::PUT,
            wire::route::APP,
            credentials(fake::TENANT_APP_ID, &key),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(broker.held("tenant-a").await.own, Some(true));
    let (status, _) = broker
        .studio("tenant-a", Method::DELETE, wire::route::APP, Value::Null)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(broker.held("tenant-a").await.own, Some(false));
}

#[tokio::test]
async fn a_change_of_app_that_fails_part_way_is_finished_by_asking_again() {
    use sha2::{Digest, Sha256};
    let broker = broker().await;
    let key = fake::rsa_key();
    broker.github.tenant_app(&key);
    broker.linked().await;
    let set = || {
        broker.studio(
            "tenant-a",
            Method::PUT,
            wire::route::APP,
            credentials(fake::TENANT_APP_ID, &key),
        )
    };
    // The tenant's record cannot be cleared: a directory stands in its place.
    let record = broker.fixture.app.config.state_dir.join(format!(
        "github-{}.json",
        hex::encode(Sha256::digest(b"tenant-a"))
    ));
    let links = std::fs::read(&record).expect("record");
    std::fs::remove_file(&record).expect("removed");
    std::fs::create_dir(&record).expect("directory");
    let (status, body) = set().await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    std::fs::remove_dir(&record).expect("removed");
    std::fs::write(&record, links).expect("record");
    // The App did not change, and asking again changes it and starts the
    // record over.
    assert_eq!(broker.held("tenant-a").await.own, Some(false));
    assert_eq!(set().await.0, StatusCode::OK);
    assert_eq!(broker.held("tenant-a").await.own, Some(true));
    assert!(broker.record("tenant-a").links.is_empty());
}

#[tokio::test]
async fn only_a_tenant_studio_sets_its_app() {
    let broker = broker().await;
    let key = fake::rsa_key();
    broker.github.tenant_app(&key);
    let (status, body) = broker
        .call(
            "tenant:tenant-a",
            Method::PUT,
            wire::route::APP,
            credentials(fake::TENANT_APP_ID, &key),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "studio_required");
    assert_eq!(broker.held("tenant-a").await.own, Some(false));
}

#[tokio::test]
async fn without_a_platform_app_a_tenant_holds_none_and_returning_to_it_changes_nothing() {
    let broker = broker_with(|config, _| config.github = None).await;
    let (status, body) = broker
        .studio("tenant-a", Method::GET, wire::route::APP, Value::Null)
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"]["code"], Refusal::GitHubNotConfigured.code());
    // A tenant may still return to the platform App it has none of.
    let (status, _) = broker
        .studio("tenant-a", Method::DELETE, wire::route::APP, Value::Null)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn the_app_lookup_is_outside_the_tenants_github_window() {
    let broker = broker().await;
    let links = || broker.studio("tenant-a", Method::GET, wire::route::LINKS, Value::Null);
    for _ in 0..crate::limits::LIFECYCLE_LIMIT {
        broker.held("tenant-a").await;
        assert_eq!(links().await.0, StatusCode::OK);
    }
    // The window is spent by the calls that count; the lookup still answers.
    assert_eq!(links().await.0, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(broker.held("tenant-a").await.app_id, 1);
}
