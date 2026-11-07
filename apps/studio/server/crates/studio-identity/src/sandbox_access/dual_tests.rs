//! Dual-runtime fixed-profile writes against a fake sandbox-access that applies
//! Studio's profile policy: only connection-owned profiles may be read or imported.
use super::RawCodec;
use crate::sandbox_access::{CreateProvider, Error, SandboxAccess, UpdateProvider};
use prost::Message;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use system_provider_library::wire;
use uuid::Uuid;

const SHARED: &str = "openshell:shared-credential";
/// Imported by the operator into both gateways (`distribution/cloud/README.md`).
const FIXED_PROFILES: [&str; 3] = ["github-user", "github-installation", "claude-subscription"];

#[derive(Default)]
struct Gateways {
    /// (runtime, provider) → (profile, credential value).
    providers: BTreeMap<(String, String), (String, String)>,
    /// (runtime, method, target) of every forwarded call.
    calls: Vec<(String, String, String)>,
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
            "GetProviderProfile" | "ImportProviderProfiles" => {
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
                return Err(tonic::Status::unimplemented("connection profiles"));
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
    }
    assert_eq!(gateways.providers.len(), saves.len() * 2);
    let profile_reads: Vec<_> = gateways
        .calls
        .iter()
        .filter(|(_, method, _)| method.contains("ProviderProfile"))
        .collect();
    assert!(profile_reads.is_empty(), "{profile_reads:?}");
}
