use super::*;
use crate::test_fixture::{Fixture, fixture, mint, register};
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
    github_api: String,
}

const MEMBER: Uuid = Uuid::from_u128(0x1111_1111_1111_4111_8111_1111_1111_1111);
const STRANGER: Uuid = Uuid::from_u128(0x2222_2222_2222_4222_8222_2222_2222_2222);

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
        github_api: url,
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
async fn a_repository_the_member_gains_write_on_after_linking_lists_and_mints_without_a_relink() {
    let broker = broker().await;
    // Linked when they could push to acme/two only; then acme/three is theirs too.
    broker.link_as("tenant-a", "two-only", MEMBER).await;
    broker.github.answer("two-only", "write");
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
    assert_eq!(names, vec!["acme/two", "acme/three"]);
    // The stored reach is unchanged; the mint decides on GitHub's answer now.
    assert_eq!(
        broker.record("tenant-a").links[&MEMBER].reach.get(&7),
        Some(&[2].into())
    );
    let (status, decided) = broker
        .studio(
            "tenant-a",
            Method::POST,
            "/v1/github/tokens",
            binders(&[(3, MEMBER)]),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{decided}");
    assert_eq!(decided["outcomes"], json!(["write"]));
    assert_eq!(broker.github.minted().last(), Some(&vec![3]));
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

impl Broker {
    async fn app(&self, method: Method, body: Value) -> (StatusCode, Value) {
        self.studio("tenant-a", method, wire::route::APP, body)
            .await
    }

    async fn unlink(&self, member: Uuid) -> (StatusCode, Value) {
        let path = wire::path(wire::route::MEMBER, &[("member", &member.to_string())]);
        self.studio("tenant-a", Method::DELETE, &path, Value::Null)
            .await
    }

    /// The operator's provider writes the gateways saw, by method.
    fn provider_writes(&self) -> Vec<String> {
        let writes = self.fixture.state.provider_writes.lock().expect("writes");
        writes.iter().map(|(method, ..)| method.clone()).collect()
    }

    /// Answer the operator's `method` provider calls with this gRPC status;
    /// none to answer them again. `{gateway}/{method}` names one gateway.
    fn refuse_provider(&self, method: &'static str, status: Option<u32>) {
        let mut refusals = self
            .fixture
            .state
            .provider_refusals
            .lock()
            .expect("refusals");
        match status {
            Some(status) => refusals.insert(method.to_owned(), status),
            None => refusals.remove(method),
        };
    }
}

/// A change of App refused because a member is linked.
fn connected(answer: &(StatusCode, Value)) -> bool {
    answer.0 == StatusCode::CONFLICT && answer.1["error"]["code"] == Refusal::AppConnected.code()
}

#[tokio::test]
async fn the_app_changes_only_while_no_member_is_linked_and_a_new_key_keeps_the_links() {
    let broker = broker().await;
    let key = fake::rsa_key();
    broker.github.tenant_app(&key);
    let own = |key: &str| broker.app(Method::PUT, credentials(fake::TENANT_APP_ID, key));
    let mint = || {
        broker.studio(
            "tenant-a",
            Method::POST,
            wire::route::TOKENS,
            json!({"installation": 9, "binders": [{"repositoryId": 2, "member": MEMBER}]}),
        )
    };
    // A member is linked through the platform App: no other App is taken, and
    // a manifest code is not spent.
    broker.linked().await;
    assert!(connected(&own(&key).await));
    let created = broker.app(Method::PUT, json!({"manifest": {"code": "created"}}));
    assert!(connected(&created.await));
    assert!(broker.github.calls("POST", "/conversions").is_empty());
    assert_eq!(broker.held("tenant-a").await.own, Some(false));
    assert!(broker.record("tenant-a").links.contains_key(&MEMBER));
    // With no member linked, the App changes.
    assert_eq!(broker.unlink(MEMBER).await.0, StatusCode::NO_CONTENT);
    assert_eq!(own(&key).await.0, StatusCode::OK);
    assert_eq!(broker.held("tenant-a").await.own, Some(true));

    // The same App again, after its key was rotated on GitHub: links stay, and
    // the next token is signed with the new key. The retired key is refused.
    broker.linked().await;
    let rotated = fake::rsa_key();
    broker.github.tenant_app(&rotated);
    assert_eq!(own(&rotated).await.0, StatusCode::OK);
    assert!(broker.record("tenant-a").links.contains_key(&MEMBER));
    let (status, decided) = mint().await;
    assert_eq!(status, StatusCode::OK, "{decided}");
    assert!(decided["token"]["token"].is_string());
    let (status, body) = own(&key).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], Refusal::AppRefused.code());
    assert_eq!(mint().await.0, StatusCode::OK);

    // Back to the platform App: only while no member is linked.
    assert!(connected(&broker.app(Method::DELETE, Value::Null).await));
    assert_eq!(broker.held("tenant-a").await.own, Some(true));
    assert_eq!(broker.unlink(MEMBER).await.0, StatusCode::NO_CONTENT);
    let returned = broker.app(Method::DELETE, Value::Null).await;
    assert_eq!(returned.0, StatusCode::NO_CONTENT);
    let platform = broker.held("tenant-a").await;
    assert_eq!((platform.app_id, platform.own), (1, Some(false)));
    // Returning twice changes nothing, so it needs no clean state.
    broker.linked().await;
    let returned = broker.app(Method::DELETE, Value::Null).await;
    assert_eq!(returned.0, StatusCode::NO_CONTENT);
    assert!(broker.record("tenant-a").links.contains_key(&MEMBER));
}

#[tokio::test]
async fn unlinking_removes_the_members_credential_and_then_the_link() {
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
    let deletes = || {
        let writes = broker.provider_writes();
        writes
            .iter()
            .filter(|method| *method == "DeleteProvider")
            .count()
    };
    // Studio removed the credential, the member linked again, and only then
    // is the member forgotten here: the credential the relink stored goes too.
    broker.linked().await;
    broker.linked().await;
    assert_eq!(broker.unlink(MEMBER).await.0, StatusCode::NO_CONTENT);
    assert!(broker.record("tenant-a").links.is_empty());
    // On both gateways, after everything the links stored.
    assert_eq!(deletes(), 2);
    let writes = broker.provider_writes();
    assert_eq!(
        writes[writes.len() - 2..],
        ["DeleteProvider", "DeleteProvider"]
    );

    // While a sandbox still uses the credential, or the gateway cannot say,
    // the member stays linked and the answer says which.
    broker.linked().await;
    for (status, answer) in [
        (tonic::Code::FailedPrecondition, Refusal::CredentialAttached),
        (tonic::Code::Unavailable, Refusal::CredentialStoreFailed),
    ] {
        broker.refuse_provider("DeleteProvider", Some(status as u32));
        let (refused, body) = broker.unlink(MEMBER).await;
        assert_eq!(refused, answer.status(), "{body}");
        assert_eq!(body["error"]["code"], answer.code());
        assert!(broker.record("tenant-a").links.contains_key(&MEMBER));
    }
    broker.refuse_provider("DeleteProvider", None);
    assert_eq!(broker.unlink(MEMBER).await.0, StatusCode::NO_CONTENT);
    assert!(broker.record("tenant-a").links.is_empty());
    // A member with no credential and no link is unlinked already.
    assert_eq!(broker.unlink(STRANGER).await.0, StatusCode::NO_CONTENT);

    // The normal gateway's reference goes and the primary's credential does
    // not: the member stays linked, the App does not change, and asking
    // again removes both, the reference first.
    let removed_from = || {
        let writes = broker.fixture.state.provider_writes.lock().expect("writes");
        let deletes = writes
            .iter()
            .filter(|(method, ..)| method == "DeleteProvider");
        deletes
            .map(|(.., at)| at["gateway"].clone())
            .collect::<Vec<_>>()
    };
    broker.linked().await;
    let before = removed_from().len();
    broker.refuse_provider("docker/DeleteProvider", Some(tonic::Code::Internal as u32));
    let (refused, body) = broker.unlink(MEMBER).await;
    assert_eq!(refused, Refusal::CredentialStoreFailed.status(), "{body}");
    assert_eq!(removed_from()[before..], ["standard"]);
    assert!(broker.record("tenant-a").links.contains_key(&MEMBER));
    let key = fake::rsa_key();
    broker.github.tenant_app(&key);
    let own = broker.app(Method::PUT, credentials(fake::TENANT_APP_ID, &key));
    assert!(connected(&own.await));
    broker.refuse_provider("docker/DeleteProvider", None);
    assert_eq!(broker.unlink(MEMBER).await.0, StatusCode::NO_CONTENT);
    assert_eq!(removed_from()[before + 1..], ["standard", "docker"]);
    assert!(broker.record("tenant-a").links.is_empty());
}

#[tokio::test]
async fn a_link_whose_credential_may_be_stored_is_a_link_that_can_be_disconnected() {
    use sha2::{Digest, Sha256};
    let broker = broker().await;
    let key = fake::rsa_key();
    broker.github.tenant_app(&key);
    let link = || {
        let body = link("writer", MEMBER, None);
        broker.studio("tenant-a", Method::POST, wire::route::LINK, body)
    };
    // The record cannot be written: a directory stands in its place. No
    // credential is stored for a link that is not recorded.
    let record = broker.fixture.app.config.state_dir.join(format!(
        "github-{}.json",
        hex::encode(Sha256::digest(b"tenant-a"))
    ));
    std::fs::create_dir(&record).expect("directory");
    let (status, body) = link().await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(broker.provider_writes().is_empty());
    std::fs::remove_dir(&record).expect("removed");

    // The gateway stores the credential but refuses its refresh: the link is
    // recorded, so the tenant is connected and the App does not change.
    broker.refuse_provider(
        "ConfigureProviderRefresh",
        Some(tonic::Code::Internal as u32),
    );
    let (status, body) = link().await;
    assert_eq!(status, Refusal::CredentialStoreFailed.status(), "{body}");
    assert_eq!(broker.provider_writes(), ["CreateProvider"]);
    assert!(broker.record("tenant-a").links.contains_key(&MEMBER));
    let own = broker.app(Method::PUT, credentials(fake::TENANT_APP_ID, &key));
    assert!(connected(&own.await));
    // Unlinking removes that credential with the link.
    assert_eq!(broker.unlink(MEMBER).await.0, StatusCode::NO_CONTENT);
    assert!(broker.record("tenant-a").links.is_empty());
    assert_eq!(
        broker.provider_writes(),
        ["CreateProvider", "DeleteProvider"]
    );
}

#[tokio::test]
async fn a_link_that_finishes_after_the_app_changed_writes_nothing() {
    use crate::test_fixture::HeaderHold;
    let broker = broker().await;
    let key = fake::rsa_key();
    broker.github.tenant_app(&key);
    let own = || broker.app(Method::PUT, credentials(fake::TENANT_APP_ID, &key));
    let link = || {
        let body = link("writer", MEMBER, None);
        broker.studio("tenant-a", Method::POST, wire::route::LINK, body)
    };
    // The link started with the platform App and waits on the gateway. The
    // App changes meanwhile, then the link goes on.
    let hold = HeaderHold {
        method: "GetProviderProfile",
        entered: Default::default(),
        release: Default::default(),
    };
    let held = &broker.fixture.state.header_hold;
    *held.lock().expect("hold") = Some(hold.clone());
    let change = async {
        hold.entered.notified().await;
        *held.lock().expect("hold") = None;
        let changed = own().await;
        hold.release.notify_one();
        changed
    };
    let ((status, body), changed) = tokio::join!(link(), change);
    assert_eq!(changed.0, StatusCode::OK, "{}", changed.1);
    // The member authorizes again: nothing of the earlier App was written.
    assert_eq!(status, Refusal::CodeRefused.status(), "{body}");
    assert_eq!(body["error"]["code"], Refusal::CodeRefused.code());
    assert!(broker.record("tenant-a").links.is_empty());
    assert!(broker.provider_writes().is_empty());
    assert_eq!(broker.held("tenant-a").await.own, Some(true));

    // The other order: the link is written first, so the App does not change.
    assert_eq!(link().await.0, StatusCode::OK);
    assert!(connected(&broker.app(Method::DELETE, Value::Null).await));
    assert_eq!(broker.held("tenant-a").await.own, Some(true));
    assert!(broker.record("tenant-a").links.contains_key(&MEMBER));
}

#[tokio::test]
async fn an_app_github_does_not_accept_changes_nothing() {
    let broker = broker().await;
    let key = fake::rsa_key();
    broker.github.tenant_app(&key);
    for refused in [
        credentials(fake::TENANT_APP_ID, "not a key"),
        // Another RSA key than the one GitHub has under that App ID.
        credentials(fake::TENANT_APP_ID, &fake::rsa_key()),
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

#[tokio::test]
async fn a_device_authorization_links_only_for_the_tenant_and_member_that_started_it() {
    let broker = broker().await;
    let (status, started) = broker
        .studio(
            "tenant-a",
            Method::POST,
            wire::route::DEVICE,
            json!({"member": MEMBER}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{started}");
    let started: wire::DeviceStarted = serde_json::from_value(started).expect("started");
    assert_eq!(started.user_code, "WDJB-MJHT");
    let poll = |tenant: &'static str, member: Uuid| {
        let handle = started.handle.clone();
        let broker = &broker;
        async move {
            broker
                .studio(
                    tenant,
                    Method::POST,
                    wire::route::DEVICE_LINK,
                    json!({"handle": handle, "member": member}),
                )
                .await
        }
    };
    // Another tenant or member never reaches the device code.
    let (status, refused) = poll("tenant-b", MEMBER).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(
        refused["error"]["code"],
        wire::Refusal::DevicePending.code()
    );
    assert_eq!(refused["error"]["deviceState"], "not_held");
    let (status, refused) = poll("tenant-a", STRANGER).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        refused["error"]["code"],
        wire::Refusal::DevicePending.code()
    );
    assert_eq!(refused["error"]["deviceState"], "not_held");
    let (status, linked) = poll("tenant-a", MEMBER).await;
    assert_eq!(status, StatusCode::OK, "{linked}");
    let linked: wire::Linked = serde_json::from_value(linked).expect("linked");
    assert_eq!(linked.account.login, "writer");
    assert_eq!(
        broker.record("tenant-a").links[&MEMBER].account.login,
        "writer"
    );
    // GitHub answers a device code once: it is forgotten.
    let (status, refused) = poll("tenant-a", MEMBER).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        refused["error"]["code"],
        wire::Refusal::DevicePending.code()
    );
    assert_eq!(refused["error"]["deviceState"], "not_held");
}

#[tokio::test]
async fn checks_serves_additive_levels_only_when_opted_in_and_tokens_omits_them() {
    let broker = broker().await;
    broker.link_as("tenant-a", "writer", MEMBER).await;
    broker.github.answer("writer", "read");

    // Level-1 caller (no ?levels=1): response omits `levels` so older Studios with
    // `deny_unknown_fields` deserialize `Decided` cleanly.
    let (status, legacy) = broker
        .studio(
            "tenant-a",
            Method::POST,
            wire::route::CHECKS,
            binders(&[(2, MEMBER)]),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{legacy}");
    assert_eq!(legacy["outcomes"], json!(["denied"]));
    assert!(
        legacy.get("levels").is_none(),
        "level-1 checks must omit levels: {legacy}"
    );

    // Level-2 caller (?levels=1): response includes `levels`.
    let (status, level2) = broker
        .studio(
            "tenant-a",
            Method::POST,
            wire::route::CHECKS_WITH_LEVELS,
            binders(&[(2, MEMBER)]),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{level2}");
    assert_eq!(level2["outcomes"], json!(["denied"]));
    assert_eq!(level2["levels"], json!(["read"]));

    // /tokens always omits `levels`.
    broker.github.answer("writer", "write");
    let (status, minted) = broker
        .studio(
            "tenant-a",
            Method::POST,
            wire::route::TOKENS,
            binders(&[(2, MEMBER)]),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{minted}");
    assert!(
        minted.get("levels").is_none(),
        "/tokens must omit levels: {minted}"
    );
}

fn pull_request(api: &str, member: Uuid) -> Value {
    json!({
        "member": member,
        "repositoryId": 2,
        "api": api,
        "fullName": "acme/two",
        "head": "feat/phase3a",
        "base": "main",
        "title": "Open pull request as member",
        "body": "Summary of changes",
    })
}

#[tokio::test]
async fn open_pull_request_opens_as_linked_member_and_requests_60s_lifetime() {
    let broker = broker().await;
    broker.linked().await;
    let (status, opened) = broker
        .studio(
            "tenant-a",
            Method::POST,
            wire::route::PULLS,
            pull_request(&broker.github_api, MEMBER),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{opened}");
    let opened: wire::OpenedPullRequest = serde_json::from_value(opened).expect("opened");
    assert_eq!(
        opened,
        wire::OpenedPullRequest {
            number: 1,
            url: "https://github.com/acme/two/pull/1".into(),
            author_id: fake::user_id("writer"),
        }
    );
    let reads = broker
        .fixture
        .state
        .credential_reads
        .lock()
        .expect("credential reads")
        .clone();
    assert_eq!(reads, vec![(authority::user_provider(MEMBER), 60)]);
}

#[tokio::test]
async fn open_pull_request_refuses_non_studio_callers_other_tenants_and_wrong_providers() {
    let broker = broker().await;
    broker.linked().await;
    let payload = pull_request(&broker.github_api, MEMBER);

    // Register an owner subject for tenant-a (in both registration and binding)
    // so both runtime and owner callers authenticate and are refused with studio_required (403).
    let mut registration = broker
        .fixture
        .app
        .store
        .registration("tenant-a")
        .expect("registration")
        .expect("tenant-a registered");
    registration.owner_subject = Some("owner:tenant-a".into());
    let owner_gateway_subject = registration
        .owner()
        .expect("owner principal")
        .expect("owner set")
        .gateway_subject();
    broker
        .fixture
        .app
        .store
        .register_identity("tenant-a", &registration)
        .expect("register owner");
    let mut binding = broker
        .fixture
        .app
        .store
        .binding("tenant-a")
        .expect("binding")
        .expect("tenant-a bound");
    binding.owner_principal = Some(owner_gateway_subject);
    broker
        .fixture
        .app
        .store
        .publish(binding)
        .expect("publish owner binding");

    // Runtime and owner callers are refused with studio_required.
    for subject in ["tenant:tenant-a", "owner:tenant-a"] {
        let (status, body) = broker
            .call(subject, Method::POST, wire::route::PULLS, payload.clone())
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{subject}: {body}");
        assert_eq!(body["error"]["code"], "studio_required");
    }

    // Tenant B's Studio naming Tenant A's linked member is refused with member_not_linked.
    let (status, body) = broker
        .studio(
            "tenant-b",
            Method::POST,
            wire::route::PULLS,
            payload.clone(),
        )
        .await;
    assert_eq!(status, Refusal::MemberNotLinked.status(), "{body}");
    assert_eq!(body["error"]["code"], Refusal::MemberNotLinked.code());

    // Unlinked member in Tenant A is refused with member_not_linked.
    let (status, body) = broker
        .studio(
            "tenant-a",
            Method::POST,
            wire::route::PULLS,
            pull_request(&broker.github_api, STRANGER),
        )
        .await;
    assert_eq!(status, Refusal::MemberNotLinked.status(), "{body}");
    assert_eq!(body["error"]["code"], Refusal::MemberNotLinked.code());

    // A provider in Tenant A's workspace with wrong type or wrong profile_workspace is refused.
    let provider_key = format!("docker/tenant-a/{}", authority::user_provider(MEMBER));
    {
        let mut providers = broker.fixture.state.providers.lock().await;
        providers
            .get_mut(&provider_key)
            .expect("stored provider")
            .profile_workspace = "tenant-b".into();
    }
    let (status, body) = broker
        .studio(
            "tenant-a",
            Method::POST,
            wire::route::PULLS,
            payload.clone(),
        )
        .await;
    assert_eq!(status, Refusal::MemberNotLinked.status(), "{body}");
    assert_eq!(body["error"]["code"], Refusal::MemberNotLinked.code());
    {
        let mut providers = broker.fixture.state.providers.lock().await;
        let provider = providers.get_mut(&provider_key).expect("stored provider");
        provider.profile_workspace = "tenant-a".into();
        provider.r#type = "not-github-user".into();
    }
    let (status, body) = broker
        .studio("tenant-a", Method::POST, wire::route::PULLS, payload)
        .await;
    assert_eq!(status, Refusal::MemberNotLinked.status(), "{body}");
    assert_eq!(body["error"]["code"], Refusal::MemberNotLinked.code());
}

#[tokio::test]
async fn open_pull_request_validates_fields_and_api_host_before_reading_credentials() {
    let broker = broker().await;
    broker.linked().await;

    // Mismatched API host refused before any gateway read.
    let (status, body) = broker
        .studio(
            "tenant-a",
            Method::POST,
            wire::route::PULLS,
            pull_request("https://evil.example", MEMBER),
        )
        .await;
    assert_eq!(status, Refusal::InvalidRequest.status(), "{body}");
    assert_eq!(body["error"]["code"], Refusal::InvalidRequest.code());

    // Fork head (`owner:branch`) refused before any gateway read.
    let mut fork = pull_request(&broker.github_api, MEMBER);
    fork["head"] = json!("forker:feat");
    let (status, body) = broker
        .studio("tenant-a", Method::POST, wire::route::PULLS, fork)
        .await;
    assert_eq!(status, Refusal::InvalidRequest.status(), "{body}");
    assert_eq!(body["error"]["code"], Refusal::InvalidRequest.code());

    assert!(
        broker
            .fixture
            .state
            .credential_reads
            .lock()
            .expect("credential reads")
            .is_empty(),
        "invalid requests must never read credentials from the gateway"
    );
}

#[tokio::test]
async fn open_pull_request_maps_gateway_and_github_errors_without_leaking_secrets() {
    use std::io::Write;
    use tracing::Instrument;

    #[derive(Clone, Default)]
    struct LogBuffer(Arc<Mutex<Vec<u8>>>);
    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuffer {
        type Writer = LogWriter;
        fn make_writer(&'a self) -> Self::Writer {
            LogWriter(self.0.clone())
        }
    }
    struct LogWriter(Arc<Mutex<Vec<u8>>>);
    impl Write for LogWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if let Ok(mut out) = self.0.lock() {
                out.extend_from_slice(buf);
            }
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let logs = LogBuffer::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_max_level(tracing::Level::DEBUG)
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let broker = broker().await;
    broker.linked().await;
    let payload = pull_request(&broker.github_api, MEMBER);

    // Gateway errors on GetProviderCredentials.
    for (grpc_code, expected) in [
        (tonic::Code::NotFound, Refusal::MemberNotLinked),
        (
            tonic::Code::FailedPrecondition,
            Refusal::MemberCredentialUnusable,
        ),
        (tonic::Code::Aborted, Refusal::GitHubUnavailable),
        (tonic::Code::Unavailable, Refusal::GitHubUnavailable),
    ] {
        broker.refuse_provider("GetProviderCredentials", Some(grpc_code as u32));
        let (status, body) = broker
            .studio(
                "tenant-a",
                Method::POST,
                wire::route::PULLS,
                payload.clone(),
            )
            .instrument(tracing::info_span!("test_gateway_error"))
            .await;
        assert_eq!(status, expected.status(), "{grpc_code:?}: {body}");
        assert_eq!(body["error"]["code"], expected.code(), "{grpc_code:?}");
    }
    broker.refuse_provider("GetProviderCredentials", None);

    // GitHub HTTP status errors with a secret body marker that must never leak.
    let raw_marker = "RAW_GITHUB_RESPONSE_BODY_SECRET";
    for (gh_status, gh_body, expected) in [
        (
            StatusCode::UNAUTHORIZED,
            json!({"message": format!("Bad credentials {raw_marker}")}),
            Refusal::MemberCredentialUnusable,
        ),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "message": "Validation Failed",
                "errors": [{"message": format!("A pull request already exists for acme:feat/phase3a {raw_marker}")}]
            }),
            Refusal::PullRequestExists,
        ),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "message": "Validation Failed",
                "errors": [{"message": format!("No commits between main and feat/phase3a {raw_marker}")}]
            }),
            Refusal::PullRequestRefused,
        ),
        (
            StatusCode::FORBIDDEN,
            json!({"message": raw_marker}),
            Refusal::GitHubRefused,
        ),
        (
            StatusCode::NOT_FOUND,
            json!({"message": raw_marker}),
            Refusal::GitHubNotFound,
        ),
        (
            StatusCode::BAD_GATEWAY,
            json!({"message": raw_marker}),
            Refusal::GitHubUnavailable,
        ),
    ] {
        broker.github.answer_pulls(Some((gh_status, None, gh_body)));
        let (status, body) = broker
            .studio(
                "tenant-a",
                Method::POST,
                wire::route::PULLS,
                payload.clone(),
            )
            .instrument(tracing::info_span!("test_github_error"))
            .await;
        assert_eq!(status, expected.status(), "{gh_status}: {body}");
        assert_eq!(body["error"]["code"], expected.code(), "{gh_status}");
        assert!(
            !body.to_string().contains(raw_marker),
            "raw GitHub body leaked in response: {body}"
        );
    }

    let captured = String::from_utf8_lossy(&logs.0.lock().expect("logs")).into_owned();
    assert!(
        !captured.contains("ghu_"),
        "user token leaked in logs: {captured}"
    );
    assert!(
        !captured.contains(raw_marker),
        "raw GitHub response body leaked in logs: {captured}"
    );
}

#[tokio::test]
async fn open_pull_request_works_in_key_mode_without_held_app() {
    let broker = broker_with(|config, _| {
        let fake_api = config
            .github
            .as_ref()
            .expect("fake app")
            .hosts()
            .0
            .to_owned();
        config.github = None;
        config.github_api_override = Some(fake_api);
    })
    .await;

    // Confirm sandbox access holds no GitHub App in key mode.
    let (status, body) = broker
        .studio("tenant-a", Method::GET, wire::route::APP, Value::Null)
        .await;
    assert_eq!(status, Refusal::GitHubNotConfigured.status(), "{body}");
    assert_eq!(body["error"]["code"], Refusal::GitHubNotConfigured.code());
    assert!(broker.record("tenant-a").links.is_empty());

    // Seed the member's github-user-<member> provider in Tenant A's gateway workspace,
    // as key-mode Studio creates it at link time.
    let provider_name = authority::user_provider(MEMBER);
    broker.fixture.state.providers.lock().await.insert(
        format!("docker/tenant-a/{provider_name}"),
        Provider {
            metadata: Some(ObjectMeta {
                name: provider_name,
                resource_version: 1,
                ..Default::default()
            }),
            r#type: authority::USER_PROVIDER_TYPE.into(),
            credentials: [(authority::USER_CREDENTIAL.into(), "ghu_writer".into())].into(),
            profile_workspace: "tenant-a".into(),
            ..Default::default()
        },
    );

    let (status, opened) = broker
        .studio(
            "tenant-a",
            Method::POST,
            wire::route::PULLS,
            pull_request(&broker.github_api, MEMBER),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{opened}");
    let opened: wire::OpenedPullRequest = serde_json::from_value(opened).expect("opened");
    assert_eq!(
        opened,
        wire::OpenedPullRequest {
            number: 1,
            url: "https://github.com/acme/two/pull/1".into(),
            author_id: fake::user_id("writer"),
        }
    );
}

#[tokio::test]
async fn sync_refreshes_member_installations_and_reach_from_stored_token() {
    let broker = broker().await;
    broker.link_as("tenant-a", "writer", MEMBER).await;
    // Simulate a tenant whose recorded reach is missing installation 7 before sync.
    let sync_path = wire::path(wire::route::MEMBER_SYNC, &[("member", &MEMBER.to_string())]);
    let (status, _) = broker
        .studio(
            "tenant-a",
            Method::DELETE,
            &wire::path(wire::route::INSTALLATION, &[("id", "7")]),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(broker.record("tenant-a").links[&MEMBER].reach.is_empty());

    // POST /v1/github/links/{member}/sync reads the stored user token and restores installation 7.
    let (status, synced) = broker
        .studio("tenant-a", Method::POST, &sync_path, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{synced}");
    let synced: wire::Linked = serde_json::from_value(synced).expect("synced");
    assert_eq!(synced.account.login, "writer");
    assert_eq!(synced.installations.len(), 1);
    assert_eq!(synced.installations[0].id, 7);
    assert!(
        broker.record("tenant-a").links[&MEMBER]
            .reach
            .contains_key(&7)
    );

    // Unlinked member returns member_not_linked.
    let missing_path = wire::path(
        wire::route::MEMBER_SYNC,
        &[("member", &STRANGER.to_string())],
    );
    let (status, refused) = broker
        .studio("tenant-a", Method::POST, &missing_path, Value::Null)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{refused}");
    assert_eq!(
        refused["error"]["code"],
        wire::Refusal::MemberNotLinked.code()
    );
}

#[tokio::test]
async fn sync_does_not_resurrect_a_member_unlinked_while_github_answers() {
    let broker = broker().await;
    broker.link_as("tenant-a", "writer", MEMBER).await;
    // Slow GitHub so sync reads the token and waits on GitHub while unlink completes.
    broker.github.slow(std::time::Duration::from_millis(120));
    let sync_path = wire::path(wire::route::MEMBER_SYNC, &[("member", &MEMBER.to_string())]);
    let unlink_path = wire::path(wire::route::MEMBER, &[("member", &MEMBER.to_string())]);

    let ((sync_status, sync_body), (unlink_status, _)) = tokio::join!(
        broker.studio("tenant-a", Method::POST, &sync_path, Value::Null),
        async {
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            broker
                .studio("tenant-a", Method::DELETE, &unlink_path, Value::Null)
                .await
        }
    );

    assert_eq!(unlink_status, StatusCode::NO_CONTENT);
    assert_eq!(sync_status, StatusCode::NOT_FOUND, "{sync_body}");
    assert_eq!(
        sync_body["error"]["code"],
        wire::Refusal::MemberNotLinked.code()
    );
    assert!(
        !broker.record("tenant-a").links.contains_key(&MEMBER),
        "sync must not resurrect a member who unlinked while GitHub answered"
    );
}
