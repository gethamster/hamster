//! Real Sandbox Access routes and gateway storage for cross-crate GitHub tests.
use crate::test_fixture::{Fixture, fixture, register};
use axum::Router;
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
};
use system_github_authority::{App as GitHubApp, DeviceFlows, TestClock};
use uuid::Uuid;

/// Owns the real router, its issuer, gateway, and temporary identity files.
/// Keep this alive until clients and any Studio subprocess have stopped.
pub struct GitHubHolder {
    fixture: Fixture,
    router: Router,
    identity_file: PathBuf,
}

impl GitHubHolder {
    /// Use the same manual clock as the enforcing OAuth upstream. `api` serves
    /// both OAuth and GitHub metadata, exactly as `GitHubApp::fixture` expects.
    pub async fn new(clock: TestClock, api: &str) -> Self {
        let fixture = fixture().await;
        register(&fixture, "tenant");
        let mut config = (*fixture.app.config).clone();
        config.github = Some(Arc::new(GitHubApp::fixture(1, api)));
        let app = crate::App {
            config: Arc::new(config),
            device_flows: Arc::new(DeviceFlows::with_clock(clock)),
            ..fixture.app.clone()
        };
        let identity_file = fixture._dir.path().join("studio-identity.json");
        let directory = fixture._dir.path();
        std::fs::write(
            &identity_file,
            serde_json::json!({
                "issuer": app.config.issuer,
                "subject": "studio:tenant",
                "audience": app.config.audience,
                "client_id": "studio",
                "client_secret_file": directory.join("secret"),
                "introspection_client_id": "api",
                "introspection_client_secret_file": directory.join("secret"),
                "issuer_ca_file": directory.join("server.crt"),
                "scopes": ["openid"]
            })
            .to_string(),
        )
        .expect("Studio test identity");
        std::fs::set_permissions(&identity_file, std::fs::Permissions::from_mode(0o600))
            .expect("private Studio test identity");
        let router = crate::router(app);
        Self {
            fixture,
            router,
            identity_file,
        }
    }

    /// The actual service router, for in-process requests or recording middleware.
    pub fn router(&self) -> Router {
        self.router.clone()
    }

    /// OIDC service identity with the fixture's issuer CA, audience, and subject.
    /// Unlike an unrelated gateway fixture's identity, it authenticates here.
    pub fn identity_file(&self) -> &Path {
        &self.identity_file
    }

    /// The access token actually saved by the real device handler to its gateway.
    pub async fn credential(&self, member: Uuid) -> Option<String> {
        let binding = self
            .fixture
            .app
            .store
            .binding("tenant")
            .expect("holder binding")
            .expect("registered tenant");
        let name = system_github_authority::user_provider(member);
        self.fixture
            .state
            .providers
            .lock()
            .await
            .get(&format!("docker/{}/{name}", binding.workspace_id))
            .and_then(|provider| {
                provider
                    .credentials
                    .get(system_github_authority::USER_CREDENTIAL)
            })
            .cloned()
    }
}

/// Real tenant-authenticated export with a test gateway, for Studio relay checks.
pub struct ProviderHolder {
    fixture: Fixture,
    identity_file: PathBuf,
}
impl ProviderHolder {
    pub async fn new() -> Self {
        let fixture = fixture().await;
        register(&fixture, "tenant");
        let directory = fixture._dir.path();
        let identity_file = directory.join("provider-studio-identity.json");
        std::fs::write(&identity_file, serde_json::json!({
            "issuer": fixture.app.config.issuer,
            "subject": "studio:tenant", "audience": fixture.app.config.audience,
            "client_id":"studio", "client_secret_file":directory.join("secret"),
            "introspection_client_id":"api", "introspection_client_secret_file":directory.join("secret"),
            "issuer_ca_file":directory.join("server.crt"), "scopes":["openid"]
        }).to_string()).expect("test Studio identity");
        std::fs::set_permissions(&identity_file, std::fs::Permissions::from_mode(0o600))
            .expect("private identity");
        Self {
            fixture,
            identity_file,
        }
    }
    pub fn router(&self) -> Router {
        crate::router(self.fixture.app.clone())
    }
    pub fn identity_file(&self) -> &Path {
        &self.identity_file
    }
    /// Existing Standalone relay configuration against this same primary gateway.
    pub fn primary_config(&self) -> PathBuf {
        let config = &self.fixture.app.config;
        let dir = self.fixture._dir.path();
        let path = dir.join("primary-relay.json");
        std::fs::write(&path, serde_json::json!({
            "socket":dir.join("unused.sock"), "state_dir":dir.join("relay"),
            "primary_endpoint":config.gateway_endpoint, "ca_file":config.private_ca_file,
            "client_cert_file":config.admin_client_cert_file, "client_key_file":config.admin_client_key_file,
            "minimum_remaining_lifetime_seconds":300
        }).to_string()).expect("test primary config");
        path
    }
    pub async fn save(&self, name: &str, key: &str, value: &str) {
        self.fixture.state.providers.lock().await.insert(
            format!("docker/tenant/{name}"),
            crate::proto::openshell::datamodel::v1::Provider {
                credentials: [(key.into(), value.into())].into(),
                ..Default::default()
            },
        );
    }
}
