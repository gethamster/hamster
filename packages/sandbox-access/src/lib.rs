//! Private tenant authorization and streaming transport for the OpenShell gateway.
pub mod config;
pub mod fences;
pub mod identity;
pub mod limits;
pub mod local_operator;
#[cfg(test)]
mod local_operator_tests;
pub mod network_profile;
pub mod policy;
pub mod provision;
pub mod proxy;
mod snapshot;
pub mod store;
mod templates;

#[cfg(test)]
extern crate self as system_sandbox_access;
#[cfg(test)]
#[path = "../tests/proxy.rs"]
mod test_fixture;

#[cfg(test)]
mod local_dogfood;

/// Unmodified OpenShell v0.1.6 wire contracts.
#[allow(clippy::all, rustdoc::invalid_html_tags)]
pub mod proto {
    pub mod openshell {
        pub mod datamodel {
            pub mod v1 {
                tonic::include_proto!("openshell.datamodel.v1");
            }
        }
        pub mod options {
            pub mod v1 {
                tonic::include_proto!("openshell.options.v1");
            }
        }
        pub mod sandbox {
            pub mod v1 {
                tonic::include_proto!("openshell.sandbox.v1");
            }
        }
        pub mod v1 {
            tonic::include_proto!("openshell.v1");
        }
    }
}

use axum::{
    Router,
    routing::{get, post, put},
};
use std::sync::Arc;

/// Shared server state; secrets are excluded from diagnostics.
#[derive(Clone)]
pub struct App {
    pub config: Arc<config::Config>,
    pub store: store::Store,
    pub identity: identity::Identity,
    pub http: reqwest::Client,
    pub upstream: proxy::Upstream,
    pub limits: limits::Limits,
    pub fences: fences::Fences,
}

impl App {
    /// Initialize the existing signer, private store and verified gateway transports.
    pub fn from_config(config: config::Config) -> anyhow::Result<Self> {
        config.validate()?;
        let ca = std::fs::read(&config.private_ca_file)?;
        let http = reqwest::Client::builder()
            .add_root_certificate(reqwest::Certificate::from_pem(&ca)?)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(10))
            .build()?;
        Ok(Self {
            store: store::Store::open_for_profile(&config.state_dir, config.deployment_profile)?,
            identity: identity::Identity::load(&config)?,
            http,
            upstream: proxy::Upstream::new(&ca)?,
            config: Arc::new(config),
            limits: Default::default(),
            fences: Default::default(),
        })
    }
}

/// Construct private provisioning, identity discovery, and bounded gRPC routes.
pub fn router(app: App) -> Router {
    let router = Router::new()
        .route(
            "/healthz",
            get(|| async { axum::http::StatusCode::NO_CONTENT }),
        )
        .route(
            "/health",
            get(|| async { axum::http::StatusCode::NO_CONTENT }),
        )
        .route("/ready", get(provision::ready))
        .route(
            "/.well-known/openid-configuration",
            get(identity::discovery),
        )
        .route("/.well-known/jwks.json", get(identity::jwks))
        .route("/openshell.v1.OpenShell/{method}", post(proxy::forward));
    let router = if app.config.deployment_profile == config::DeploymentProfile::StandaloneLocal {
        router
    } else {
        router.route(
            "/v1/tenants/{tenant}/workspace",
            put(provision::enroll)
                .delete(provision::remove)
                .get(snapshot::read),
        )
    };
    router.with_state(app)
}

/// A deliberately terse public error that never includes provider details or tokens.
#[derive(Debug)]
pub struct ApiError(pub axum::http::StatusCode, pub &'static str);
impl axum::response::IntoResponse for ApiError {
    fn into_response(self) -> axum::response::Response {
        (
            self.0,
            axum::Json(serde_json::json!({"error":{"code":self.1,"message":self.1}})),
        )
            .into_response()
    }
}

#[cfg(test)]
#[path = "snapshot_tests.rs"]
mod snapshot_tests;
