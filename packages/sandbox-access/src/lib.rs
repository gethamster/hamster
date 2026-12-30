//! Private tenant authorization and streaming transport for the OpenShell gateway.
pub mod config;
pub mod drain;
mod federation;
pub mod fences;
mod fixed_profiles;
mod github;
pub mod handover;
mod hosted_vertex;
pub mod identity;
pub mod image_registry;
pub mod limits;
pub mod local_image;
pub mod network_profile;
mod own_origin;
mod owner_workloads;
pub mod policy;
mod power;
mod preparation_targets;
pub mod provider_credentials;
pub mod provision;
pub mod proxy;
mod recheck;
pub mod runtime;
pub mod sizes;
mod snapshot;
mod source_credentials;
pub mod start_image;
pub mod store;
mod stream_token;
mod studio_trust;
mod templates;
mod thread_image;

pub use hosted_vertex::follow_hosted_vertex_renewals;

#[cfg(any(test, feature = "test-util"))]
extern crate self as system_sandbox_access;
#[cfg(any(test, feature = "test-util"))]
#[path = "../tests/proxy.rs"]
mod test_fixture;

#[cfg(feature = "test-util")]
pub mod test_util;

#[cfg(test)]
mod live_identity;
#[cfg(test)]
mod local_dogfood;
#[cfg(test)]
mod stream_token_tests;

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
    routing::{delete, get, post, put},
};
use std::sync::Arc;
use system_github_authority::wire::route;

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
    pub github_apps: github::TenantApps,
    /// Members' device authorizations in progress, for every tenant.
    pub device_flows: Arc<system_github_authority::DeviceFlows>,
    /// Hosted model calls in progress, which a stop waits for.
    pub drain: drain::Drain,
    pub provider_credentials: provider_credentials::Gateway,
}

impl App {
    pub(crate) fn for_runtime(&self, runtime: runtime::Runtime) -> Result<Self, ApiError> {
        let mut app = self.clone();
        app.config = Arc::new(self.config.for_runtime(runtime).map_err(|_| {
            ApiError(
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                "runtime_unavailable",
            )
        })?);
        Ok(app)
    }

    /// This app with the tenant's own owner images (its release track's delivery
    /// thread images) in place of the operator images, and its release's standard
    /// owner policies accepted beside the operator's. Without them it is unchanged.
    /// A stored policy record that cannot be read or no longer validates adds
    /// nothing: the tenant keeps the operator's policies, as with no record.
    pub(crate) fn for_tenant(&self, tenant: &str) -> Result<Self, ApiError> {
        let images = self.store.owner_images(tenant).map_err(|_| {
            ApiError(
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                "store_unavailable",
            )
        })?;
        let mut app = self.clone();
        if let Some(images) = images {
            app.config = Arc::new(app.config.with_owner_images(&images).map_err(|_| {
                ApiError(
                    axum::http::StatusCode::CONFLICT,
                    "owner_images_outside_operator_ceiling",
                )
            })?);
        }
        // Only a fixed class of the reason is logged: a parser's message can quote
        // the record (a wrong-typed policy, an unknown key).
        let refusal = match self.store.owner_policies(tenant) {
            Ok(None) => None,
            Ok(Some(policies)) => match app.config.with_owner_policies(&policies) {
                Ok(config) => {
                    app.config = Arc::new(config);
                    None
                }
                Err(_) => Some(("record_invalid", None)),
            },
            Err(error) if error.is::<serde_json::Error>() => Some(("record_unparsable", None)),
            Err(error) => Some((
                "record_unreadable",
                error
                    .downcast_ref::<std::io::Error>()
                    .map(std::io::Error::kind),
            )),
        };
        match refusal {
            None => self.store.clear_owner_policies_refusal(tenant),
            Some((reason, io_error)) if self.store.first_owner_policies_refusal(tenant) => {
                tracing::error!(
                    %tenant,
                    %reason,
                    io_error = ?io_error,
                    "stored owner policies refused; the operator's policies alone apply"
                );
            }
            Some(_) => {}
        }
        Ok(app)
    }
}

/// The `sandbox-access-gateway` levels this build serves, as `contracts/interfaces.json`
/// declares them (a test keeps the two equal). Studio reads them on `GET /version`, because
/// another version can run here while Studio does. Level 3 is an Our Git connection that names
/// its `repository`.
const SANDBOX_ACCESS_GATEWAY: (u64, u64) = (1, 3);

fn version() -> system_service_lifecycle::version::Version {
    let mut version =
        system_service_lifecycle::version::Version::of("sandbox-access", option_env!("GIT_SHA"));
    let (min, max) = SANDBOX_ACCESS_GATEWAY;
    version.interfaces.insert(
        "sandbox-access-gateway".into(),
        serde_json::json!({"serves": {"min": min, "max": max}}),
    );
    version
}

/// Construct private provisioning, identity discovery, and bounded gRPC routes.
pub fn router(app: App) -> Router {
    Router::new()
        .merge(system_service_lifecycle::version::route(version()))
        .route(
            "/healthz",
            get(|| async { axum::http::StatusCode::NO_CONTENT }),
        )
        .route(
            "/health",
            get(|| async { axum::http::StatusCode::NO_CONTENT }),
        )
        .route("/ready", get(provision::ready))
        .route("/v1/federation/issuers", get(federation::registry))
        .route(
            "/v1/tenants/{tenant}/workspace",
            put(provision::enroll)
                .delete(provision::remove)
                .get(snapshot::read),
        )
        .route("/v1/tenants/{tenant}/workspace/idle", get(provision::idle))
        .route(
            "/v1/tenants/{tenant}/workspace/studio-trust",
            put(studio_trust::replace),
        )
        .route(
            "/v1/tenants/{tenant}/workspace/owner-images",
            put(owner_workloads::assign),
        )
        .route(
            "/v1/tenants/{tenant}/workspace/owner-policies",
            put(owner_workloads::assign_policies),
        )
        .route(
            "/v1/tenants/{tenant}/workspace/suspend",
            post(power::suspend),
        )
        .route("/v1/tenants/{tenant}/workspace/resume", post(power::resume))
        .route(
            "/v1/tenants/{tenant}/workspace/deletion",
            get(provision::verify_removed),
        )
        .route(
            "/v1/owner/preparation-targets",
            get(preparation_targets::targets),
        )
        .route("/v1/owner/thread-image", get(thread_image::download))
        .route("/v1/owner/workloads", post(owner_workloads::refresh))
        .route("/v1/owner/model-calls", post(drain::hold))
        .route(
            "/v1/provider-credentials",
            post(provider_credentials::export),
        )
        .route(
            route::APP,
            get(github::identity)
                .put(github::set_app)
                .delete(github::remove_app),
        )
        .route(route::LINK, post(github::link))
        .route(route::DEVICE, post(github::device))
        .route(route::DEVICE_LINK, post(github::device_link))
        .route(route::LINKS, get(github::links))
        .route(route::MEMBER, delete(github::unlink))
        .route(route::MEMBER_SYNC, post(github::sync))
        .route(route::REPOSITORIES, get(github::repositories))
        .route(
            route::INSTALLATION,
            get(github::installation).delete(github::disconnect),
        )
        .route(route::TOKENS, post(github::token))
        .route(route::CHECKS, post(github::checks))
        .route(route::PULLS, post(github::open_pull_request))
        .route("/openshell.v1.OpenShell/{method}", post(proxy::forward))
        .layer(axum::middleware::from_fn(platform_telemetry::observe_http))
        .with_state(app)
}

/// Serves `app` on `listener` until `stop` resolves (the platform's stop request, see
/// [`drain::stop_requests`]) and the hosted model calls in progress have their
/// responses ([`drain`]). A stop request does not close the listener: every caller is
/// served during that wait, for at most [`drain::BOUND`]. Returning then ends the
/// streams still open, as any exit does.
pub async fn serve(
    listener: tokio::net::TcpListener,
    app: App,
    stop: impl Future<Output = ()>,
) -> std::io::Result<()> {
    serve_handing_over(listener, app, stop, std::time::Duration::ZERO).await
}

/// As [`serve`], for a platform that starts the next instance beside this one. After a
/// stop request this instance first serves as before for the `handover` time
/// ([`handover`]). Then the stop goes on as in [`serve`].
pub async fn serve_handing_over(
    listener: tokio::net::TcpListener,
    app: App,
    stop: impl Future<Output = ()>,
    handover: std::time::Duration,
) -> std::io::Result<()> {
    let drain = app.drain.clone();
    let serve = axum::serve(listener, router(app));
    let stop = async {
        stop.await;
        handover::hand_over(handover).await;
    };
    tokio::select! {
        served = async { serve.await } => served,
        () = drain::stopped(&drain, stop) => Ok(()),
    }
}

/// A deliberately terse public error that never includes provider details or tokens.
#[derive(Debug)]
pub struct ApiError(pub axum::http::StatusCode, pub &'static str);
impl axum::response::IntoResponse for ApiError {
    fn into_response(self) -> axum::response::Response {
        self.response(None)
    }
}
impl ApiError {
    fn response(self, runtime: Option<runtime::Runtime>) -> axum::response::Response {
        use axum::response::IntoResponse;
        platform_telemetry::failure(
            if self.0.is_server_error() {
                "platform_error"
            } else {
                "rejected"
            },
            self.1,
            "sandbox-access",
            self.1,
        );
        let mut error = serde_json::json!({"code":self.1,"message":self.1});
        if let Some(runtime) = runtime {
            error["runtime"] = serde_json::json!(runtime);
        }
        (self.0, axum::Json(serde_json::json!({"error":error}))).into_response()
    }
}

#[cfg(test)]
#[path = "snapshot_tests.rs"]
mod snapshot_tests;

#[cfg(test)]
mod version_tests {
    #[test]
    fn version_reports_the_declared_gateway_levels() {
        let declared: serde_json::Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../contracts/interfaces.json"
        )))
        .expect("interface declaration");
        let reported = serde_json::to_value(super::version()).expect("version");
        assert_eq!(reported["component"], "sandbox-access");
        assert_eq!(
            reported["interfaces"]["sandbox-access-gateway"]["serves"],
            declared["interfaces"]["sandbox-access-gateway"]["serves"],
            "raise SANDBOX_ACCESS_GATEWAY with the contract's sandbox-access-gateway serves"
        );
    }
}
