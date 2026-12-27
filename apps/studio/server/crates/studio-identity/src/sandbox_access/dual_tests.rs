//! Dual-runtime fixed-profile writes against a fake sandbox-access that applies
//! Studio's profile policy: only connection-owned profiles may be read or imported.
use super::RawCodec;
use crate::sandbox_access::{CreateProvider, Error, SandboxAccess, UpdateProvider};
use prost::Message;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use system_provider_library::{EndpointReach, ExecutionScope, OUR_GIT_TOKEN_KEY, wire};
use uuid::Uuid;

const SHARED: &str = "openshell:shared-credential";
/// Imported by the operator into both gateways (`distribution/cloud/README.md`).
const FIXED_PROFILES: [&str; 3] = ["github-user", "github-installation", "claude-subscription"];

#[derive(Default)]
struct Gateways {
    /// (runtime, provider) → (profile, credential value).
    providers: BTreeMap<(String, String), (String, String)>,
    /// (runtime, profile) → stored profile and resource version.
    profiles: BTreeMap<(String, String), Value>,
    /// (runtime, method, target) of every forwarded call.
    calls: Vec<(String, String, String)>,
    /// (runtime, provider) a sandbox holds: OpenShell refuses to delete those.
    attached: Vec<(String, String)>,
}

#[derive(Clone)]
struct Call {
    gateways: Arc<Mutex<Gateways>>,
    runtime: String,
    method: String,
}

impl tonic::server::UnaryService<Vec<u8>> for Call {
    type Response = Vec<u8>;
    type Future = std::future::Ready<Result<tonic::Response<Vec<u8>>, tonic::Status>>;
    fn call(&mut self, request: tonic::Request<Vec<u8>>) -> Self::Future {
        std::future::ready(self.answer(request.get_ref()).map(tonic::Response::new))
    }
}

impl Call {
    fn answer(&self, body: &[u8]) -> Result<Vec<u8>, tonic::Status> {
        let mut gateways = self.gateways.lock().unwrap();
        let (provider, update) = match self.method.as_str() {
            "GetProviderProfile" | "ImportProviderProfiles" | "UpdateProviderProfiles" => {
                let request = wire::decode(&format!("{}Request", self.method), body)
                    .map_err(tonic::Status::invalid_argument)?;
                let id = request["id"]
                    .as_str()
                    .or(request["profiles"][0]["profile"]["id"].as_str())
                    .unwrap_or_default()
                    .to_owned();
                gateways
                    .calls
                    .push((self.runtime.clone(), self.method.clone(), id.clone()));
                if system_provider_library::profile_id(&id).is_none() {
                    return Err(tonic::Status::permission_denied(
                        "only connection-owned profiles",
                    ));
                }
                let key = (self.runtime.clone(), id);
                let (response_name, response) = match self.method.as_str() {
                    "GetProviderProfile" => (
                        "ProviderProfileResponse",
                        json!({"profile":gateways.profiles.get(&key).ok_or_else(|| tonic::Status::not_found("profile"))?}),
                    ),
                    "UpdateProviderProfiles" => {
                        let current = gateways
                            .profiles
                            .get_mut(&key)
                            .ok_or_else(|| tonic::Status::not_found("profile"))?;
                        if current["resourceVersion"] != request["expectedResourceVersion"] {
                            return Err(tonic::Status::aborted("profile version changed"));
                        }
                        *current = request["profile"]["profile"].clone();
                        current["resourceVersion"] = json!("2");
                        ("UpdateProviderProfilesResponse", json!({"updated":true}))
                    }
                    _ => return Err(tonic::Status::unimplemented("profile import")),
                };
                return wire::encode(response_name, &response)
                    .map_err(tonic::Status::invalid_argument);
            }
            "DeleteProvider" => {
                let name = super::super::DeleteProvider::decode(body)
                    .map_err(|_| tonic::Status::invalid_argument("body"))?
                    .name;
                gateways
                    .calls
                    .push((self.runtime.clone(), self.method.clone(), name.clone()));
                let key = (self.runtime.clone(), name);
                if gateways.attached.contains(&key) {
                    return Err(tonic::Status::failed_precondition(
                        "provider is attached to sandbox(es)",
                    ));
                }
                gateways.providers.remove(&key);
                return Ok(Vec::new());
            }
            "DeleteProviderProfile" => {
                let request = wire::decode("DeleteProviderProfileRequest", body)
                    .map_err(tonic::Status::invalid_argument)?;
                let id = request["id"].as_str().unwrap_or_default().to_owned();
                gateways
                    .calls
                    .push((self.runtime.clone(), self.method.clone(), id.clone()));
                gateways.profiles.remove(&(self.runtime.clone(), id));
                return wire::encode("DeleteProviderProfileResponse", &json!({}))
                    .map_err(tonic::Status::invalid_argument);
            }
            "CreateProvider" => (
                CreateProvider::decode(body)
                    .map_err(|_| tonic::Status::invalid_argument("body"))?
                    .provider,
                false,
            ),
            "UpdateProvider" => (
                UpdateProvider::decode(body)
                    .map_err(|_| tonic::Status::invalid_argument("body"))?
                    .provider,
                true,
            ),
            other => return Err(tonic::Status::unimplemented(other.to_owned())),
        };
        let provider = provider.ok_or_else(|| tonic::Status::invalid_argument("provider"))?;
        let name = provider.metadata.unwrap_or_default().name;
        let (credential, value) = provider
            .credentials
            .into_iter()
            .next()
            .ok_or_else(|| tonic::Status::invalid_argument("credential"))?;
        gateways
            .calls
            .push((self.runtime.clone(), self.method.clone(), name.clone()));
        let key = (self.runtime.clone(), name);
        let profile = if update {
            gateways
                .providers
                .get(&key)
                .ok_or_else(|| tonic::Status::not_found("provider"))?
                .0
                .clone()
        } else {
            if gateways.providers.contains_key(&key) {
                return Err(tonic::Status::already_exists("provider"));
            }
            if !FIXED_PROFILES.contains(&provider.r#type.as_str()) {
                return Err(tonic::Status::invalid_argument("unknown profile"));
            }
            provider.r#type
        };
        if self.runtime == "standard" && value != SHARED {
            return Err(tonic::Status::invalid_argument(format!(
                "{credential} must be a relay reference"
            )));
        }
        gateways.providers.insert(key, (profile, value));
        Ok(Vec::new())
    }
}

#[tokio::test]
async fn our_git_updates_both_profile_aliases_without_writing_credentials() {
    for change_endpoint in [false, true] {
        our_git_profile_refresh(change_endpoint).await;
    }
}

async fn our_git_profile_refresh(change_endpoint: bool) {
    let identity = system_identity::test_util::IdentityFixture::start().await;
    let id = "0123456789abcdef0123456789abcdef";
    let public = [(
        "remote".into(),
        "https://git.example.test/team/app.git".into(),
    )]
    .into();
    let resolve = |scope| {
        system_provider_library::resolve_for_scope("our-git", "token", id, &public, scope).unwrap()
    };
    let profile_id = system_provider_library::profile_name(id);
    let mut fixtures = Gateways::default();
    let runtimes = [
        ("docker", ExecutionScope::Sandbox, "existing-token"),
        ("standard", ExecutionScope::Process, SHARED),
    ];
    for (runtime, scope, value) in runtimes {
        let mut previous = resolve(scope).profile;
        if change_endpoint {
            let old_public = [(
                "remote".into(),
                "https://old-git.example.test/team/app.git".into(),
            )]
            .into();
            previous = system_provider_library::resolve_for_scope(
                "our-git",
                "token",
                id,
                &old_public,
                scope,
            )
            .unwrap()
            .profile;
        } else {
            previous["credentials"][0]["envVars"] = json!([OUR_GIT_TOKEN_KEY]);
        }
        previous["resourceVersion"] = json!("1");
        fixtures
            .profiles
            .insert((runtime.into(), profile_id.clone()), previous);
        fixtures.providers.insert(
            (runtime.into(), system_provider_library::connection_name(id)),
            (profile_id.clone(), value.into()),
        );
    }
    let gateways = Arc::new(Mutex::new(fixtures));
    let access = SandboxAccess {
        endpoint: serve(gateways.clone()).await,
        workspace: "tenant".into(),
        ca_file: None,
        identity_file: identity.path.clone(),
        runtime: None,
        dual: true,
    };
    let resolved = resolve(ExecutionScope::Sandbox);
    let (actor, organization) = (Uuid::new_v4(), Uuid::new_v4());
    for _ in 0..2 {
        access
            .ensure_our_git_profile(&resolved, actor, organization)
            .await
            .unwrap();
    }
    let gateways = gateways.lock().unwrap();
    for (runtime, scope, value) in runtimes {
        let mut expected = resolve(scope).profile;
        expected["resourceVersion"] = json!("2");
        let encoded = wire::encode("ProviderProfile", &expected).unwrap();
        assert_eq!(
            gateways.profiles[&(runtime.into(), profile_id.clone())],
            wire::decode("ProviderProfile", &encoded).unwrap()
        );
        assert_eq!(
            gateways.providers[&(runtime.into(), system_provider_library::connection_name(id))],
            (profile_id.clone(), value.into())
        );
    }
    assert_eq!(
        gateways
            .calls
            .iter()
            .map(|(_, method, _)| method.as_str())
            .collect::<Vec<_>>(),
        // Each gateway's first pass updates its profile, then reads it back so Access
        // rekeys the retained token (77251d39); the second pass only reads.
        [
            "GetProviderProfile",
            "UpdateProviderProfiles",
            "GetProviderProfile",
            "GetProviderProfile",
            "UpdateProviderProfiles",
            "GetProviderProfile",
            "GetProviderProfile",
            "GetProviderProfile",
        ]
    );
}

/// The stored rule of a model server on the installation's own computer names OpenShell's
/// host alias. A new key is saved against it, on one gateway and on two. A stored rule that
/// differs from the connection's own recipe still refuses the key, and so does an
/// installation that may not reach its own computer.
#[tokio::test]
async fn a_new_key_is_saved_for_a_model_server_on_this_computer() {
    let identity = system_identity::test_util::IdentityFixture::start().await;
    let id = "0123456789abcdef0123456789abcdef";
    let name = system_provider_library::connection_name(id);
    let profile_id = system_provider_library::profile_name(id);
    let public = [("endpoint".into(), "http://127.0.0.1:11434/v1".into())].into();
    let resolve = |scope, reach| {
        system_provider_library::resolve_for_reach(
            "openai-compatible",
            "api-key",
            id,
            &public,
            scope,
            reach,
        )
    };
    assert!(resolve(ExecutionScope::Process, EndpointReach::Public).is_err());
    let one = [("primary", ExecutionScope::Process, "new-key")];
    let two = [
        ("docker", ExecutionScope::Sandbox, "new-key"),
        ("standard", ExecutionScope::Process, SHARED),
    ];
    for (runtimes, dual) in [(&one[..], false), (&two[..], true)] {
        for (change, reach, saved) in [
            (None, EndpointReach::Host, true),
            (None, EndpointReach::Public, false),
            (Some(("port", json!(22))), EndpointReach::Host, false),
            (
                Some(("host", json!("private.example"))),
                EndpointReach::Host,
                false,
            ),
        ] {
            let case = format!("dual: {dual}, change: {change:?}, reach: {reach:?}");
            let mut fixtures = Gateways::default();
            for (runtime, scope, _) in runtimes {
                let mut stored = resolve(*scope, EndpointReach::Host).unwrap().profile;
                stored["resourceVersion"] = json!("1");
                if let Some((field, value)) = &change {
                    stored["endpoints"][0][*field] = value.clone();
                }
                fixtures
                    .profiles
                    .insert(((*runtime).into(), profile_id.clone()), stored);
                fixtures.providers.insert(
                    ((*runtime).into(), name.clone()),
                    (profile_id.clone(), "old-key".into()),
                );
            }
            let gateways = Arc::new(Mutex::new(fixtures));
            let access = SandboxAccess {
                endpoint: serve(gateways.clone()).await,
                workspace: "tenant".into(),
                ca_file: None,
                identity_file: identity.path.clone(),
                runtime: None,
                dual,
            };
            let mut resolved = resolve(runtimes[0].1, EndpointReach::Host).unwrap();
            resolved.endpoint_reach = reach;
            let result = access
                .connect_provider(
                    &name,
                    &resolved,
                    [("OPENAI_API_KEY".into(), "new-key".into())].into(),
                    BTreeMap::new(),
                    None,
                    2,
                    Uuid::new_v4(),
                    Uuid::new_v4(),
                )
                .await;
            assert_eq!(result.is_ok(), saved, "{case}");
            let gateways = gateways.lock().unwrap();
            for (runtime, _, key) in runtimes {
                let expected = if saved { *key } else { "old-key" };
                assert_eq!(
                    gateways.providers[&((*runtime).to_owned(), name.clone())].1,
                    expected,
                    "{case}, {runtime}"
                );
            }
            // The stored rule itself is only read.
            assert!(
                gateways
                    .calls
                    .iter()
                    .filter(|(_, method, _)| method.contains("Profile"))
                    .all(|(_, method, _)| method == "GetProviderProfile"),
                "{case}"
            );
        }
    }
}

async fn serve(gateways: Arc<Mutex<Gateways>>) -> String {
    let app = axum::Router::new().fallback(move |request: axum::extract::Request| {
        let gateways = gateways.clone();
        async move {
            let runtime = request
                .headers()
                .get("x-openshell-runtime")
                .and_then(|value| value.to_str().ok())
                .unwrap_or("primary")
                .to_owned();
            let method = request
                .uri()
                .path()
                .trim_start_matches("/openshell.v1.OpenShell/")
                .to_owned();
            tonic::server::Grpc::new(RawCodec)
                .unary(
                    Call {
                        gateways,
                        runtime,
                        method,
                    },
                    request,
                )
                .await
                .map(axum::body::Body::new)
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    endpoint
}

/// Live on a dual tenant: two "Connect installations" attempts each wrote the member's
/// GitHub provider to the primary gateway, then failed reading the `github-user`
/// profile from the normal gateway. A retry must replace the primary provider in place,
/// give the normal gateway its relay reference, and never read a fixed profile.
#[tokio::test]
async fn dual_fixed_profile_saves_retry_after_a_partial_save_without_reading_profiles() {
    let identity = system_identity::test_util::IdentityFixture::start().await;
    let gateways = Arc::new(Mutex::new(Gateways::default()));
    let access = SandboxAccess {
        endpoint: serve(gateways.clone()).await,
        workspace: "tenant".into(),
        ca_file: None,
        identity_file: identity.path.clone(),
        runtime: None,
        dual: true,
    };
    let (member, organization) = (Uuid::new_v4(), Uuid::new_v4());
    let saves = [
        (
            "github-user-0123456789ab",
            "github-user",
            "GITHUB_USER_TOKEN",
        ),
        (
            "github-repo-0123456789ab",
            "github-installation",
            "GITHUB_INSTALLATION_TOKEN",
        ),
        (
            "claude-sub-0123456789ab",
            "claude-subscription",
            "CLAUDE_CODE_OAUTH_TOKEN",
        ),
    ];
    // What the failed attempts left behind: the primary provider only.
    for (provider, profile, _) in saves {
        gateways.lock().unwrap().providers.insert(
            ("docker".into(), provider.into()),
            (profile.into(), "earlier-token".into()),
        );
    }
    for attempt in ["retry", "relink"] {
        for (provider, profile, credential) in saves {
            access
                .save(provider, profile, credential, attempt, member, organization)
                .await
                .unwrap_or_else(|error: Error| panic!("{attempt} {profile}: {error}"));
        }
    }
    access
        .mirror_shared(
            "github-user-0123456789ab",
            "github-user",
            "GITHUB_USER_TOKEN",
            member,
            organization,
        )
        .await
        .expect("hourly reconciliation");

    let gateways = gateways.lock().unwrap();
    for (provider, profile, _) in saves {
        assert_eq!(
            gateways.providers[&("docker".to_owned(), provider.to_owned())],
            (profile.to_owned(), "relink".to_owned())
        );
        assert_eq!(
            gateways.providers[&("standard".to_owned(), provider.to_owned())],
            (profile.to_owned(), SHARED.to_owned())
        );
        let writes = |runtime| {
            gateways
                .calls
                .iter()
                .filter(|(target, _, name)| target == runtime && name == provider)
                .map(|(_, method, _)| method.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(writes("docker"), ["UpdateProvider", "UpdateProvider"]);
        let mut expected = vec!["UpdateProvider", "CreateProvider", "UpdateProvider"];
        if profile == "github-user" {
            expected.push("UpdateProvider");
        }
        assert_eq!(writes("standard"), expected);
    }
    assert_eq!(gateways.providers.len(), saves.len() * 2);
    let profile_reads: Vec<_> = gateways
        .calls
        .iter()
        .filter(|(_, method, _)| method.contains("ProviderProfile"))
        .collect();
    assert!(profile_reads.is_empty(), "{profile_reads:?}");
}

/// Hosted, 27 Nov 2026: a revoke deleted the provider on the primary gateway first, while
/// a team workspace on the normal gateway still held its relay reference. The normal
/// delete was refused, and every later start of that workspace failed: its reference
/// resolved to nothing. The normal gateway's reference goes first; while a sandbox holds
/// it, the primary keeps the credential, and a retry finishes once it is detached.
#[tokio::test]
async fn a_revoke_keeps_the_primary_credential_while_a_normal_sandbox_holds_it() {
    let identity = system_identity::test_util::IdentityFixture::start().await;
    let gateways = Arc::new(Mutex::new(Gateways::default()));
    let access = SandboxAccess {
        endpoint: serve(gateways.clone()).await,
        workspace: "tenant".into(),
        ca_file: None,
        identity_file: identity.path.clone(),
        runtime: None,
        dual: true,
    };
    let name = "system-provider-0123456789abcdef0123456789abcdef";
    let profile = "connection-0123456789abcdef0123456789abcdef";
    {
        let mut held = gateways.lock().unwrap();
        for runtime in ["docker", "standard"] {
            held.providers.insert(
                (runtime.into(), name.into()),
                (profile.into(), SHARED.into()),
            );
        }
        held.attached.push(("standard".into(), name.into()));
    }
    let (member, organization) = (Uuid::new_v4(), Uuid::new_v4());
    let refused = access
        .revoke_provider(name, profile, 2, member, organization)
        .await;
    assert!(
        matches!(refused, Err(Error::Status(tonic::Code::FailedPrecondition))),
        "{refused:?}"
    );
    {
        let held = gateways.lock().unwrap();
        assert!(
            held.providers.contains_key(&("docker".into(), name.into())),
            "the primary keeps the credential the attached reference resolves"
        );
        assert!(
            held.calls.iter().all(|(runtime, ..)| runtime == "standard"),
            "{:?}",
            held.calls
        );
    }
    gateways.lock().unwrap().attached.clear();
    access
        .revoke_provider(name, profile, 2, member, organization)
        .await
        .unwrap();
    let held = gateways.lock().unwrap();
    assert!(held.providers.is_empty(), "{:?}", held.providers);
    let deletes: Vec<_> = held
        .calls
        .iter()
        .filter(|(_, method, _)| method == "DeleteProvider")
        .map(|(runtime, ..)| runtime.as_str())
        .collect();
    assert_eq!(deletes, ["standard", "standard", "docker"]);
}
