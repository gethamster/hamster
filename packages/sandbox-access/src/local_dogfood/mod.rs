//! Explicit local test stack: production access service, real OpenShell gateway,
//! and a scoped fixture authorization authority. Never compiled into the server.
mod authority;
mod seed;
mod tls;

use crate::{
    App,
    config::{Config, SandboxResourceProfile},
    identity::Identity,
    proxy::Upstream,
    store::Store,
};
use anyhow::{Context, Result, ensure};
use axum::{Router, routing::post};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    io::Write,
    net::SocketAddr,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio_util::sync::CancellationToken;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FixtureConfig {
    root: PathBuf,
    listen: SocketAddr,
    gateway_endpoint: String,
    gateway_ca_file: PathBuf,
    operator_certificate_file: PathBuf,
    operator_key_file: PathBuf,
    tls_certificate_file: PathBuf,
    tls_key_file: PathBuf,
    sandbox_image: String,
    #[serde(default)]
    standard_gateway_endpoint: Option<String>,
    #[serde(default)]
    standard_sandbox_image: Option<String>,
    #[serde(default)]
    network_profile_file: Option<PathBuf>,
}
fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::File::open(path.parent().context("private file parent missing")?)?.sync_all()?;
    Ok(())
}
impl FixtureConfig {
    fn load() -> Result<Self> {
        let path = std::env::var_os("SANDBOX_DOGFOOD_CONFIG")
            .context("SANDBOX_DOGFOOD_CONFIG must name the private local fixture configuration")?;
        let value: Self = serde_json::from_slice(&fs::read(path)?)?;
        ensure!(
            value.root.is_absolute() && !value.root.exists(),
            "fixture root must be a new absolute directory"
        );
        ensure!(
            value.listen.ip().is_loopback() && value.listen.port() != 0,
            "fixture listener must use a fixed loopback port"
        );
        let endpoint = url::Url::parse(&value.gateway_endpoint)?;
        ensure!(
            endpoint.scheme() == "https"
                && endpoint
                    .host_str()
                    .and_then(|host| host.parse::<std::net::IpAddr>().ok())
                    .is_some_and(|ip| ip.is_loopback()),
            "fixture gateway must use verified TLS on numeric loopback"
        );
        ensure!(
            value.standard_gateway_endpoint.is_some() == value.standard_sandbox_image.is_some(),
            "normal gateway and image must be supplied together"
        );
        if let Some(endpoint) = &value.standard_gateway_endpoint {
            let parsed = url::Url::parse(endpoint)?;
            ensure!(
                parsed.scheme() == "https"
                    && parsed
                        .host_str()
                        .and_then(|host| host.parse::<std::net::IpAddr>().ok())
                        .is_some_and(|ip| ip.is_loopback())
                    && endpoint != &value.gateway_endpoint,
                "normal gateway must be distinct verified loopback TLS"
            );
        }
        for path in [
            &value.gateway_ca_file,
            &value.operator_certificate_file,
            &value.operator_key_file,
            &value.tls_certificate_file,
            &value.tls_key_file,
        ] {
            ensure!(
                path.is_absolute() && path.is_file(),
                "fixture PKI paths must be existing absolute files"
            );
        }
        tls::validate_operator_key(&value.operator_key_file)?;
        Ok(value)
    }
    fn app_config(&self) -> Result<Config> {
        let service_identity_file: PathBuf = std::env::var("SYSTEM_SERVICE_IDENTITY_FILE")?.into();
        let policy_identity_file: PathBuf = std::env::var("SYSTEM_POLICY_IDENTITY_FILE")?.into();
        let identity = system_identity::ServiceClient::load(&service_identity_file)?;
        let issuer = identity.principal().issuer().to_owned();
        let access_origin = format!("https://{}", self.listen);
        let mut config = Config {
            listen: self.listen,
            issuer: issuer.clone(),
            audience: identity.audience().into(),
            gateway_endpoint: self.gateway_endpoint.clone(),
            standard_runtime: None,
            selected_runtime: Default::default(),
            sandbox_image: self.sandbox_image.clone(),
            deployment_profile: crate::config::DeploymentProfile::Local,
            provider_execution_scope: Default::default(),
            instance_id: Some("local-dogfood".into()),
            sandbox_resource_profile: SandboxResourceProfile::Local1Cpu2Gib,
            network_profile_file: self.network_profile_file.clone(),
            network_profile: self
                .network_profile_file
                .as_deref()
                .map(crate::network_profile::Profile::load)
                .transpose()?,
            owner_placements: crate::config::test_owner_placements().0,
            owner_policies: crate::config::test_owner_placements().1,
            image_read: None,
            owner_installation_providers: Default::default(),
            owner_image_repository: None,
            tenant_issuer_transport_origin_template: None,
            tenant_issuer_transport_namespaces: None,
            local_images: None,
            studio_endpoint_template: format!(
                "{access_origin}/dogfood/tenant/{{tenant}}/internal/sandbox/authorize"
            ),
            google_audience: access_origin,
            local_provisioner_token_file: None,
            provisioner_token_file: None,
            provisioner_emails: BTreeSet::from([
                "unused-local-provisioner@example.iam.gserviceaccount.com".into(),
            ]),
            state_dir: self.root.join("access-state"),
            service_identity_file,
            policy_identity_file,
            private_ca_file: self.gateway_ca_file.clone(),
            admin_client_cert_file: self.operator_certificate_file.clone(),
            admin_client_key_file: self.operator_key_file.clone(),
            authorization_recheck_seconds: 1,
            github_app: None,
            github: None,
            github_api_override: None,
        };
        if let (Some(endpoint), Some(image)) = (
            &self.standard_gateway_endpoint,
            &self.standard_sandbox_image,
        ) {
            config.standard_runtime = Some(crate::runtime::StandardRuntime {
                gateway_endpoint: endpoint.clone(),
                sandbox_image: image.clone(),
                sandbox_resource_profile: SandboxResourceProfile::Local1Cpu2Gib,
                owner_placements: config.owner_placements.clone(),
                owner_policies: config.owner_policies.clone(),
            });
        }
        config.validate()?;
        Ok(config)
    }
}

#[tokio::test]
#[ignore = "requires explicit local TLS PKI, real OpenShell gateway, adapter and Kata VM; serves until root/stop exists"]
async fn serve_real_gateway() -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let fixture = FixtureConfig::load()?;
    fs::DirBuilder::new().mode(0o700).create(&fixture.root)?;
    let config = fixture.app_config()?;
    let ca = fs::read(&config.private_ca_file)?;
    let store = Store::open_for_profile(
        &config.state_dir,
        config.deployment_profile,
        config.instance_id.as_deref(),
    )?;
    let mut binding = store.prepare("local-dogfood")?;
    binding.studio_ca_pem = Some(String::from_utf8(ca.clone())?);
    let service = system_identity::ServiceClient::load(&config.service_identity_file)?;
    binding.tenant_principal = service.principal().gateway_subject();
    binding.policy_principal = system_identity::ServiceClient::load(&config.policy_identity_file)?
        .principal()
        .gateway_subject();
    store.register_identity(
        &binding.tenant_id,
        &crate::store::Registration {
            owner_subject: None,
            studio_subject: None,
            principal: service.principal().clone(),
            audience: service.audience().to_owned(),
            issuer_ca_pem: Some(fs::read_to_string(&config.private_ca_file)?),
        },
    )?;
    let app = App {
        identity: Identity::load(&config)?,
        http: reqwest::Client::builder()
            .add_root_certificate(reqwest::Certificate::from_pem(&ca)?)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()?,
        upstream: Upstream::new(&ca)?,
        store,
        config: Arc::new(config),
        limits: Default::default(),
        fences: Default::default(),
        github_apps: Default::default(),
        device_flows: Default::default(),
        drain: Default::default(),
        provider_credentials: Default::default(),
    };
    let authority = authority::Authority::new(
        binding.tenant_id.clone(),
        service,
        fixture.root.join("revoked"),
        app.clone(),
    );
    let captured = authority.clone();
    let routes = crate::router(app.clone()).merge(Router::new().route(
        "/dogfood/tenant/{tenant}/internal/sandbox/authorize",
        post(move |path, headers, body| {
            let authority = captured.clone();
            async move { authority.authorize(path, headers, body).await }
        }),
    ));
    let listener = tokio::net::TcpListener::bind(fixture.listen).await?;
    let cancel = CancellationToken::new();
    let server = tls::serve(
        listener,
        &fixture.tls_certificate_file,
        &fixture.tls_key_file,
        routes,
        cancel.clone(),
    )?;
    println!(
        "{}",
        json!({"event":"issuer-ready","issuer":app.config.issuer})
    );
    let outcome=async {
        let deadline=tokio::time::Instant::now()+Duration::from_secs(120);
        let template_version=loop {
            match seed::seed(&app,&binding,crate::runtime::Runtime::Docker).await {
                Ok(version)=>break version,
                Err(_) if tokio::time::Instant::now()<deadline=>tokio::time::sleep(Duration::from_millis(500)).await,
                Err(error)=>return Err(error.context("real gateway operator enrollment failed")),
            }
        };
        let standard_version = if app.config.standard_runtime.is_some() {
            Some(seed::seed(&app,&binding,crate::runtime::Runtime::Standard).await?)
        } else { None };
        let mut options=authority.session_options();
        if let Some(profile)=&app.config.network_profile {
            options["networkPolicy"]="managed-public-tcp-v1".into();
            options["networkProfileSha256"]=profile.digest()?.into();
        }
        let mut environment=json!({
            "SYSTEM_AGENT_OPENSHELL_ENDPOINT":format!("https://{}",fixture.listen),
            "SYSTEM_AGENT_OPENSHELL_WORKSPACE":binding.workspace_id,
            "SYSTEM_AGENT_OPENSHELL_WORKLOAD_TEMPLATE":"system-agent",
            "SYSTEM_AGENT_OPENSHELL_WORKLOAD_TEMPLATE_VERSION":template_version,
            "SYSTEM_AGENT_OPENSHELL_IMAGE":app.config.sandbox_image,
            "SYSTEM_SERVICE_IDENTITY_FILE":app.config.service_identity_file,
            "SYSTEM_AGENT_OPENSHELL_CA_FILE":fixture.gateway_ca_file,
            "SYSTEM_AGENT_STATE_DIR":fixture.root.join("system-state"),
            "SYSTEM_TEST_OPENSHELL_SESSION_OPTIONS":options.to_string(),
        });
        if let Some(version) = standard_version {
            let standard = app.config.standard_runtime.as_ref().context("normal runtime missing")?;
            environment["SYSTEM_AGENT_OPENSHELL_DOCKER_WORKLOAD_TEMPLATE"] = json!("system-agent");
            environment["SYSTEM_AGENT_OPENSHELL_DOCKER_WORKLOAD_TEMPLATE_VERSION"] = json!(template_version);
            environment["SYSTEM_AGENT_OPENSHELL_DOCKER_IMAGE"] = json!(app.config.sandbox_image);
            environment["SYSTEM_AGENT_OPENSHELL_WORKLOAD_TEMPLATE_VERSION"] = json!(version);
            environment["SYSTEM_AGENT_OPENSHELL_IMAGE"] = json!(standard.sandbox_image);
        }
        if let Some(path)=&fixture.network_profile_file {
            environment["SYSTEM_AGENT_OPENSHELL_NETWORK_PROFILE_FILE"]=json!(path);
        }
        fs::DirBuilder::new().mode(0o700).create(fixture.root.join("system-state"))?;
        write_private(&fixture.root.join("consumer-env.json"),&serde_json::to_vec_pretty(&environment)?)?;
        println!("{}",json!({"event":"enrollment-ready","receipt":fixture.root.join("consumer-env.json"),"template_version":template_version}));
        let deadline=tokio::time::Instant::now()+Duration::from_secs(1800);
        while !fixture.root.join("stop").exists() {
            ensure!(tokio::time::Instant::now()<deadline,"local dogfood fixture lifetime expired");
            ensure!(!server.is_finished(),"fixture TLS server stopped unexpectedly");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        write_private(&fixture.root.join("authority-evidence.json"),&serde_json::to_vec_pretty(&authority.counts())?)?;
        Ok(())
    }.await;
    cancel.cancel();
    server.await?;
    outcome
}
