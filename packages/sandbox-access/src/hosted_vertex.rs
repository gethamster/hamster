//! Provision the tenant's installation provider using OpenShell's ordinary refresh lifecycle,
//! and keep the standard gateway's copy following the primary gateway's renewals.
use crate::{
    ApiError, App,
    proto::openshell::{
        datamodel::v1::{ObjectMeta, Provider, WorkspaceSelector},
        v1::{open_shell_client::OpenShellClient, *},
    },
    provision::{admin_client_for, scope},
    runtime::Runtime,
    store::Binding,
};
use axum::http::StatusCode;
use prost_types::Timestamp;
use std::{
    collections::HashMap,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tonic::transport::Channel;

const PROVIDER: &str = "hosted-vertex";
const KEY: &str = "GOOGLE_VERTEX_AI_TOKEN";
/// The primary is asked to renew a token with this little life left...
const RENEW_WHEN: Duration = Duration::from_secs(15 * 60);
/// ...for at least this much, as the relay asks when a sandbox fetches it.
const RENEW_FOR: Duration = Duration::from_secs(20 * 60);
/// The least a renewal moves a due expiry: it was asked for at most `RENEW_WHEN` before
/// expiry and succeeds only with `RENEW_FOR` of life. A refused renewal still stores the
/// primary's refreshed copy of the same upstream token, whose expiry moves by seconds.
const RENEWAL_MOVES: Duration = Duration::from_secs(RENEW_FOR.as_secs() - RENEW_WHEN.as_secs());

pub(crate) async fn ensure(
    app: &App,
    binding: &Binding,
    host: &str,
    secret: &str,
) -> Result<(), ApiError> {
    if secret.len() < 32 || secret.len() > 256 || !secret.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "invalid_model_credential",
        ));
    }
    if host.is_empty()
        || host.len() > 63
        || !host
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(ApiError(StatusCode::BAD_REQUEST, "invalid_model_host"));
    }
    let mut gateway = crate::provision::admin_client(app).await?;
    let workspace = crate::provision::scope(&binding.workspace_id);
    converge_profile(&mut gateway, &workspace, profile(app, host)?).await?;
    let failure =
        |_: tonic::Status| ApiError(StatusCode::BAD_GATEWAY, "vertex_provider_setup_failed");
    match gateway
        .create_provider(CreateProviderRequest {
            provider: Some(Provider {
                metadata: Some(ObjectMeta {
                    name: PROVIDER.into(),
                    ..Default::default()
                }),
                r#type: PROVIDER.into(),
                profile_workspace: binding.workspace_id.clone(),
                credentials: [(
                    KEY.into(),
                    if app.config.selected_runtime == Runtime::Standard {
                        "openshell:shared-credential"
                    } else {
                        "pending-credential-refresh"
                    }
                    .into(),
                )]
                .into(),
                ..Default::default()
            }),
            workspace_scope: workspace.clone(),
            request_id: uuid::Uuid::new_v4().to_string(),
        })
        .await
    {
        Ok(_) => {}
        Err(error) if error.code() == tonic::Code::AlreadyExists => {}
        Err(error) => return Err(failure(error)),
    }
    // The standard gateway resolves the primary gateway's refreshed credential.
    if app.config.selected_runtime == Runtime::Standard {
        return Ok(());
    }
    gateway
        .configure_provider_refresh(ConfigureProviderRefreshRequest {
            provider: PROVIDER.into(),
            credential_key: KEY.into(),
            strategy: ProviderCredentialRefreshStrategy::Oauth2ClientCredentials as i32,
            material: [
                ("client_id".into(), binding.tenant_id.clone()),
                ("client_secret".into(), secret.into()),
            ]
            .into(),
            secret_material_keys: vec!["client_secret".into()],
            expiration_time: Some(prost_types::Timestamp {
                seconds: 1,
                nanos: 0,
            }),
            workspace_scope: workspace,
            request_id: uuid::Uuid::new_v4().to_string(),
        })
        .await
        .map_err(failure)?;
    Ok(())
}

/// The fixed profile for this app's gateway. `host` appears only in the refresh block,
/// which the standard gateway's copy does not carry.
fn profile(app: &App, host: &str) -> Result<ProviderProfile, ApiError> {
    let mut profile = crate::fixed_profiles::parse(
        &include_str!(
            "../../../apps/studio/server/examples/thread-minion/hosted-vertex.profile.yaml"
        )
        .replace("HOSTED_TENANT", host),
    )
    .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "invalid_vertex_profile"))?;
    if app.config.provider_execution_scope == system_provider_library::ExecutionScope::Sandbox {
        profile.binaries =
            vec![crate::proto::openshell::sandbox::v1::NetworkBinary { path: "/**".into() }];
        profile
            .annotations
            .insert("system.provider-execution-scope".into(), "sandbox".into());
    }
    if app.config.selected_runtime == Runtime::Standard {
        standard_profile(&mut profile);
    }
    Ok(profile)
}

/// The standard gateway never refreshes this credential. `mirror` copies each renewal's
/// expiry onto its record, and the stable placeholder lets a running sandbox resolve the
/// new token. The gateway refuses the placeholder on a credential it refreshes itself.
fn standard_profile(profile: &mut ProviderProfile) {
    for credential in &mut profile.credentials {
        credential.refresh = None;
        credential.stable_placeholder = true;
    }
}

/// Import the profile, or update the stored one when any part of it differs.
async fn converge_profile(
    gateway: &mut OpenShellClient<Channel>,
    workspace: &Option<WorkspaceSelector>,
    profile: ProviderProfile,
) -> Result<(), ApiError> {
    let failure =
        |_: tonic::Status| ApiError(StatusCode::BAD_GATEWAY, "vertex_provider_setup_failed");
    let existing = match gateway
        .get_provider_profile(GetProviderProfileRequest {
            workspace_scope: workspace.clone(),
            id: profile.id.clone(),
        })
        .await
    {
        Ok(existing) => Some(
            existing
                .into_inner()
                .profile
                .ok_or_else(|| failure(tonic::Status::internal("missing profile")))?,
        ),
        Err(error) if error.code() == tonic::Code::NotFound => None,
        Err(error) => return Err(failure(error)),
    };
    if let Some(existing) = &existing {
        // Fields the gateway sets on what it stores are not part of the profile.
        let mut stored = existing.clone();
        stored.resource_version = 0;
        stored.source.clear();
        stored.scope.clear();
        for credential in &mut stored.credentials {
            credential.token_grant_owners.clear();
        }
        if stored == profile {
            return Ok(());
        }
    }
    let item = ProviderProfileImportItem {
        profile: Some(profile.clone()),
        source: "system-sandbox-access".into(),
    };
    // An older gateway would silently drop the placeholder and keep a token per revision.
    if profile.credentials.iter().any(|c| c.stable_placeholder)
        && !gateway
            .lint_provider_profiles(LintProviderProfilesRequest {
                workspace_scope: workspace.clone(),
                profiles: vec![item.clone()],
            })
            .await
            .map_err(failure)?
            .into_inner()
            .supports_stable_placeholder
    {
        return Err(ApiError(
            StatusCode::BAD_GATEWAY,
            "vertex_stable_placeholder_unsupported",
        ));
    }
    if let Some(existing) = existing {
        let updated = gateway
            .update_provider_profiles(UpdateProviderProfilesRequest {
                workspace_scope: workspace.clone(),
                id: profile.id,
                expected_resource_version: existing.resource_version,
                profile: Some(item),
                request_id: String::new(),
            })
            .await
            .map_err(failure)?
            .into_inner();
        if !updated.updated {
            return Err(failure(tonic::Status::internal("profile update refused")));
        }
    } else {
        let imported = gateway
            .import_provider_profiles(ImportProviderProfilesRequest {
                workspace_scope: workspace.clone(),
                profiles: vec![item],
                request_id: String::new(),
            })
            .await
            .map_err(failure)?
            .into_inner();
        if !imported.imported {
            return Err(failure(tonic::Status::internal("profile import refused")));
        }
    }
    Ok(())
}

/// What one tenant's mirror pass could not do. Nothing after the failed step was changed.
#[derive(Debug)]
pub(crate) struct Missed {
    step: &'static str,
    code: String,
    /// Set when the primary refused to renew a due token: the expiry it still holds.
    refused_at: Option<Timestamp>,
}

impl Missed {
    fn status(step: &'static str, status: &tonic::Status) -> Self {
        Self {
            step,
            code: format!("{:?}", status.code()),
            refused_at: None,
        }
    }
    fn api(step: &'static str, error: &ApiError) -> Self {
        Self {
            step,
            code: error.1.into(),
            refused_at: None,
        }
    }
}

/// Copy the primary gateway's expiry for the hosted model token onto the standard
/// gateway's record, renewing a due token first. Each copy changes the record's resource
/// version, so the sandbox's supervisor fetches again and the stable placeholder resolves
/// the renewed token. Only the expiry crosses: the token is dropped unread, and nothing on
/// the primary or on any other provider is written.
pub(crate) async fn mirror(app: &App, binding: &Binding) -> Result<(), Missed> {
    let workspace = scope(&binding.workspace_id);
    let mut primary = admin_client_for(app, Runtime::Docker)
        .await
        .map_err(|error| Missed::api("connect_primary", &error))?;
    let record = match primary
        .get_provider(GetProviderRequest {
            workspace_scope: workspace.clone(),
            name: PROVIDER.into(),
        })
        .await
    {
        Ok(reply) => reply.into_inner().provider,
        Err(status) if status.code() == tonic::Code::NotFound => return Ok(()),
        Err(status) => return Err(Missed::status("read_primary", &status)),
    };
    let Some(mut expiry) =
        record.and_then(|record| record.credential_expiration_times.get(KEY).copied())
    else {
        return Ok(());
    };
    // Set when a due token was not renewed: the code, and whether the primary refused it.
    let mut unrenewed = None;
    if due(&expiry) {
        let renewal = primary
            .get_provider_credentials(GetProviderCredentialsRequest {
                workspace_scope: workspace.clone(),
                name: PROVIDER.into(),
                credential_keys: vec![KEY.into()],
                minimum_remaining_lifetime: Some(prost_types::Duration {
                    seconds: RENEW_FOR.as_secs() as i64,
                    nanos: 0,
                }),
            })
            .await
            .map(|reply| {
                reply
                    .into_inner()
                    .credentials
                    .remove(KEY)
                    .and_then(|credential| credential.expiration_time)
            });
        match renewal {
            Ok(Some(renewed)) => expiry = renewed,
            Ok(None) => unrenewed = Some(("NoExpiry".to_owned(), true)),
            Err(status) => {
                let refused = status.code() == tonic::Code::FailedPrecondition;
                unrenewed = Some((format!("{:?}", status.code()), refused));
            }
        }
    }
    let mut standard = admin_client_for(app, Runtime::Standard)
        .await
        .map_err(|error| Missed::api("connect_standard", &error))?;
    let record = match standard
        .get_provider(GetProviderRequest {
            workspace_scope: workspace.clone(),
            name: PROVIDER.into(),
        })
        .await
    {
        Ok(reply) => reply.into_inner().provider,
        Err(status) if status.code() == tonic::Code::NotFound => None,
        Err(status) => return Err(Missed::status("read_standard", &status)),
    };
    if let Some(record) = record {
        if record.r#type != PROVIDER || record.profile_workspace != binding.workspace_id {
            return Err(Missed {
                step: "read_standard",
                code: "UnexpectedProvider".into(),
                refused_at: None,
            });
        }
        let standard_app = app
            .for_runtime(Runtime::Standard)
            .map_err(|error| Missed::api("converge_profile", &error))?;
        let wanted = profile(&standard_app, &binding.tenant_id)
            .map_err(|error| Missed::api("converge_profile", &error))?;
        converge_profile(&mut standard, &workspace, wanted)
            .await
            .map_err(|error| Missed::api("converge_profile", &error))?;
        let copy = match record.credential_expiration_times.get(KEY) {
            None => true,
            // Without a renewal, the expiry the primary holds is copied only when it moved
            // as a renewal does: it may have renewed by itself. A copy of each refusal's
            // seconds-scale move would make every running sandbox fetch again each minute,
            // also in the last minutes before expiry, when that fetch fails.
            Some(held) if unrenewed.is_some() => {
                held.seconds.abs_diff(expiry.seconds) >= RENEWAL_MOVES.as_secs()
            }
            Some(held) => *held != expiry,
        };
        if copy {
            let resource_version = record
                .metadata
                .map_or(0, |metadata| metadata.resource_version);
            standard
                .update_provider(UpdateProviderRequest {
                    provider: Some(Provider {
                        metadata: Some(ObjectMeta {
                            name: PROVIDER.into(),
                            resource_version,
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    workspace_scope: workspace,
                    credential_expiration_times: [(KEY.to_owned(), expiry)].into(),
                    clear_credential_expiration_keys: Vec::new(),
                    request_id: uuid::Uuid::new_v4().to_string(),
                })
                .await
                .map_err(|status| Missed::status("write_standard", &status))?;
        }
    }
    match unrenewed {
        Some((code, refused)) => Err(Missed {
            step: "renew_primary",
            code,
            refused_at: refused.then_some(expiry),
        }),
        None => Ok(()),
    }
}

fn due(expiry: &Timestamp) -> bool {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    expiry.seconds <= now + RENEW_WHEN.as_secs() as i64
}

/// Each tenant's current refusal. A refusal repeats every minute until the shared upstream
/// token rotates, so it is reported when it starts, when its reason changes and when it
/// clears. Any other failure is reported every time.
#[derive(Default)]
struct Refusals(HashMap<String, String>);

impl Refusals {
    fn report(&mut self, tenant: &str, missed: &Missed) -> bool {
        match missed.refused_at {
            Some(_) => {
                let previous = self.0.insert(tenant.to_owned(), missed.code.clone());
                previous.as_ref() != Some(&missed.code)
            }
            None => true,
        }
    }

    /// Whether the tenant was refused until a pass that completed.
    fn clear(&mut self, tenant: &str) -> bool {
        self.0.remove(tenant).is_some()
    }
}

/// Mirror every tenant once a minute. Run only beside a standard runtime.
pub async fn follow_hosted_vertex_renewals(app: App) {
    let mut interval = tokio::time::interval(Duration::from_secs(60));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut refusals = Refusals::default();
    loop {
        interval.tick().await;
        let tenants = match app.store.principals() {
            Ok(tenants) => tenants,
            Err(_) => {
                tracing::warn!(step = "read_tenants", "hosted Vertex expiry mirror skipped");
                continue;
            }
        };
        for tenant in tenants.keys() {
            let binding = match app.store.binding(tenant) {
                Ok(Some(binding)) => binding,
                Ok(None) => continue,
                Err(_) => {
                    tracing::warn!(
                        tenant,
                        step = "read_binding",
                        "hosted Vertex expiry mirror skipped"
                    );
                    continue;
                }
            };
            match mirror(&app, &binding).await {
                Ok(()) => {
                    if refusals.clear(tenant) {
                        tracing::warn!(
                            tenant,
                            step = "renew_primary",
                            "hosted Vertex expiry mirror no longer refused"
                        );
                    }
                }
                Err(missed) => {
                    if refusals.report(tenant, &missed) {
                        tracing::warn!(
                            tenant,
                            step = missed.step,
                            code = %missed.code,
                            "hosted Vertex expiry mirror incomplete"
                        );
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn standard_provider_references_the_primary_refresh_authority() {
        let fixture = crate::test_fixture::fixture().await;
        let binding = fixture.app.store.prepare("tenant-a").unwrap();
        let mut app = fixture.app.clone();
        let mut config = (*app.config).clone();
        config.standard_runtime = Some(crate::runtime::StandardRuntime {
            gateway_endpoint: fixture.standard_endpoint.clone(),
            sandbox_image: config.sandbox_image.clone(),
            sandbox_resource_profile: config.sandbox_resource_profile,
            owner_placements: config.owner_placements.clone(),
            owner_policies: config.owner_policies.clone(),
        });
        app.config = std::sync::Arc::new(config);
        let secret = "a".repeat(64);
        super::ensure(&app, &binding, "tenant-a", &secret)
            .await
            .unwrap();
        let standard = app.for_runtime(crate::runtime::Runtime::Standard).unwrap();
        super::ensure(&standard, &binding, "tenant-a", &secret)
            .await
            .unwrap();
        let providers = fixture.state.providers.lock().await;
        let primary = &providers[&format!("docker/{}/hosted-vertex", binding.workspace_id)];
        let secondary = &providers[&format!("standard/{}/hosted-vertex", binding.workspace_id)];
        assert_eq!(
            primary.credentials["GOOGLE_VERTEX_AI_TOKEN"],
            "pending-credential-refresh"
        );
        assert_eq!(
            secondary.credentials["GOOGLE_VERTEX_AI_TOKEN"],
            "openshell:shared-credential"
        );
        let writes = fixture.state.provider_writes.lock().unwrap();
        assert_eq!(
            writes
                .iter()
                .map(|write| write.0.as_str())
                .collect::<Vec<_>>(),
            [
                "CreateProvider",
                "ConfigureProviderRefresh",
                "CreateProvider"
            ]
        );
        assert_eq!(writes[1].2["client_secret"], secret);
    }

    /// A tenant enrolled on both gateways, its fixture, and the standard app.
    async fn enrolled() -> (
        crate::test_fixture::Fixture,
        crate::App,
        crate::store::Binding,
    ) {
        let fixture = crate::test_fixture::fixture().await;
        let binding = fixture
            .app
            .store
            .prepare("tenant-a")
            .expect("valid test fixture");
        let mut app = fixture.app.clone();
        let mut config = (*app.config).clone();
        config.standard_runtime = Some(crate::runtime::StandardRuntime {
            gateway_endpoint: fixture.standard_endpoint.clone(),
            sandbox_image: config.sandbox_image.clone(),
            sandbox_resource_profile: config.sandbox_resource_profile,
            owner_placements: config.owner_placements.clone(),
            owner_policies: config.owner_policies.clone(),
        });
        app.config = std::sync::Arc::new(config);
        let secret = "a".repeat(64);
        super::ensure(&app, &binding, "tenant-a", &secret)
            .await
            .expect("valid test fixture");
        let standard = app
            .for_runtime(crate::runtime::Runtime::Standard)
            .expect("valid test fixture");
        super::ensure(&standard, &binding, "tenant-a", &secret)
            .await
            .expect("valid test fixture");
        fixture
            .state
            .provider_writes
            .lock()
            .expect("valid test fixture")
            .clear();
        (fixture, app, binding)
    }

    fn in_minutes(minutes: i64) -> prost_types::Timestamp {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("valid test fixture")
            .as_secs() as i64;
        prost_types::Timestamp {
            seconds: now + minutes * 60,
            nanos: 0,
        }
    }

    /// Sets the expiry a gateway's record holds, as its refresh or an earlier copy left it.
    async fn hold(
        fixture: &crate::test_fixture::Fixture,
        binding: &crate::store::Binding,
        gateway: &str,
        expiry: prost_types::Timestamp,
    ) {
        fixture
            .state
            .providers
            .lock()
            .await
            .get_mut(&format!("{gateway}/{}/hosted-vertex", binding.workspace_id))
            .expect("valid test fixture")
            .credential_expiration_times
            .insert(super::KEY.into(), expiry);
    }

    async fn record(
        fixture: &crate::test_fixture::Fixture,
        binding: &crate::store::Binding,
        gateway: &str,
    ) -> crate::proto::openshell::datamodel::v1::Provider {
        fixture.state.providers.lock().await
            [&format!("{gateway}/{}/hosted-vertex", binding.workspace_id)]
            .clone()
    }

    fn version(provider: &crate::proto::openshell::datamodel::v1::Provider) -> u64 {
        provider
            .metadata
            .as_ref()
            .expect("valid test fixture")
            .resource_version
    }

    fn writes(fixture: &crate::test_fixture::Fixture) -> Vec<String> {
        let writes = fixture
            .state
            .provider_writes
            .lock()
            .expect("valid test fixture");
        writes.iter().map(|write| write.0.clone()).collect()
    }

    #[tokio::test]
    async fn standard_profile_has_a_stable_placeholder_and_no_refresh() {
        let (fixture, _, binding) = enrolled().await;
        let profiles = fixture.state.profiles.lock().await;
        let primary = &profiles[&format!("docker/{}/hosted-vertex", binding.workspace_id)];
        assert!(primary.credentials[0].refresh.is_some());
        assert!(!primary.credentials[0].stable_placeholder);
        let standard = &profiles[&format!("standard/{}/hosted-vertex", binding.workspace_id)];
        assert!(standard.credentials[0].refresh.is_none());
        assert!(standard.credentials[0].stable_placeholder);
        assert_eq!(standard.credentials[0].env_vars, [super::KEY]);
    }

    #[tokio::test]
    async fn mirror_copies_the_primary_expiry_to_the_standard_record() {
        let (fixture, app, binding) = enrolled().await;
        let expiry = in_minutes(50);
        hold(&fixture, &binding, "docker", expiry).await;
        let primary = record(&fixture, &binding, "docker").await;
        let read = version(&record(&fixture, &binding, "standard").await);
        super::mirror(&app, &binding)
            .await
            .expect("valid test fixture");
        assert_eq!(writes(&fixture), ["UpdateProvider"]);
        let updates = fixture
            .state
            .provider_updates
            .lock()
            .expect("valid test fixture")
            .clone();
        let [update] = updates.as_slice() else {
            panic!("one update");
        };
        let sent = update.provider.as_ref().expect("valid test fixture");
        assert_eq!(version(sent), read);
        assert!(sent.credentials.is_empty() && sent.r#type.is_empty());
        assert_eq!(
            update.credential_expiration_times,
            std::collections::HashMap::from([(super::KEY.to_owned(), expiry)])
        );
        let standard = record(&fixture, &binding, "standard").await;
        assert_eq!(standard.credential_expiration_times[super::KEY], expiry);
        assert_eq!(
            standard.credentials[super::KEY],
            "openshell:shared-credential"
        );
        assert_ne!(version(&standard), read);
        assert_eq!(record(&fixture, &binding, "docker").await, primary);
        assert!(
            fixture
                .state
                .credential_reads
                .lock()
                .expect("valid test fixture")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn mirror_renews_a_due_primary_credential_first() {
        let (fixture, app, binding) = enrolled().await;
        hold(&fixture, &binding, "docker", in_minutes(10)).await;
        let renewed = in_minutes(55);
        *fixture
            .state
            .credential_renewal
            .lock()
            .expect("valid test fixture") = Some(renewed);
        super::mirror(&app, &binding)
            .await
            .expect("valid test fixture");
        assert_eq!(
            *fixture
                .state
                .credential_reads
                .lock()
                .expect("valid test fixture"),
            [("hosted-vertex".to_owned(), 20 * 60)]
        );
        let standard = record(&fixture, &binding, "standard").await;
        assert_eq!(standard.credential_expiration_times[super::KEY], renewed);
    }

    #[tokio::test]
    async fn mirror_leaves_an_unchanged_record_alone() {
        let (fixture, app, binding) = enrolled().await;
        hold(&fixture, &binding, "docker", in_minutes(50)).await;
        super::mirror(&app, &binding)
            .await
            .expect("valid test fixture");
        assert_eq!(writes(&fixture), ["UpdateProvider"]);
        let standard = record(&fixture, &binding, "standard").await;
        let profile = fixture.state.profiles.lock().await
            [&format!("standard/{}/hosted-vertex", binding.workspace_id)]
            .clone();
        super::mirror(&app, &binding)
            .await
            .expect("valid test fixture");
        assert_eq!(writes(&fixture), ["UpdateProvider"]);
        assert_eq!(record(&fixture, &binding, "standard").await, standard);
        assert_eq!(
            fixture.state.profiles.lock().await
                [&format!("standard/{}/hosted-vertex", binding.workspace_id)],
            profile
        );
    }

    #[tokio::test]
    async fn mirror_writes_nothing_when_renewal_is_refused() {
        let (fixture, app, binding) = enrolled().await;
        // The standard record already carries the primary's expiry from an earlier minute.
        let expiry = in_minutes(10);
        hold(&fixture, &binding, "docker", expiry).await;
        hold(&fixture, &binding, "standard", expiry).await;
        let standard = record(&fixture, &binding, "standard").await;
        let missed = super::mirror(&app, &binding).await.expect_err("refused");
        assert_eq!(
            (missed.step, missed.code.as_str(), missed.refused_at),
            ("renew_primary", "FailedPrecondition", Some(expiry))
        );
        assert_eq!(
            fixture
                .state
                .credential_reads
                .lock()
                .expect("valid test fixture")
                .len(),
            1
        );
        assert!(writes(&fixture).is_empty());
        assert_eq!(record(&fixture, &binding, "standard").await, standard);
    }

    #[tokio::test]
    async fn mirror_copies_a_renewal_the_primary_made_after_a_refusal() {
        let (fixture, app, binding) = enrolled().await;
        let expiry = in_minutes(10);
        hold(&fixture, &binding, "docker", expiry).await;
        hold(&fixture, &binding, "standard", expiry).await;
        let mut refusals = super::Refusals::default();
        for _ in 0..2 {
            let missed = super::mirror(&app, &binding).await.expect_err("refused");
            assert_eq!(missed.refused_at, Some(expiry));
            refusals.report("tenant-a", &missed);
        }
        let missed = super::mirror(&app, &binding).await.expect_err("refused");
        assert!(
            !refusals.report("tenant-a", &missed),
            "reported once per expiry"
        );
        // The relay's own fetch renewed the primary once the shared token rotated.
        let renewed = in_minutes(58);
        hold(&fixture, &binding, "docker", renewed).await;
        super::mirror(&app, &binding)
            .await
            .expect("valid test fixture");
        let standard = record(&fixture, &binding, "standard").await;
        assert_eq!(standard.credential_expiration_times[super::KEY], renewed);
        assert_eq!(writes(&fixture), ["UpdateProvider"]);
    }

    /// Sets the expiry the primary stores when it is next asked to renew.
    fn renew_to(fixture: &crate::test_fixture::Fixture, expiry: prost_types::Timestamp) {
        *fixture
            .state
            .credential_renewal
            .lock()
            .expect("valid test fixture") = Some(expiry);
    }

    /// Until the shared upstream token rotates, each refused renewal still stores the
    /// primary's refreshed copy of it, a few seconds off. None of those moves reaches the
    /// standard record, so running sandboxes do not fetch again, and the run-up is
    /// reported once.
    #[tokio::test]
    async fn mirror_ignores_the_expiry_a_refused_renewal_moves() {
        let (fixture, app, binding) = enrolled().await;
        let expiry = in_minutes(14);
        hold(&fixture, &binding, "docker", expiry).await;
        hold(&fixture, &binding, "standard", expiry).await;
        let standard = record(&fixture, &binding, "standard").await;
        let mut refusals = super::Refusals::default();
        let mut reported = 0;
        for pass in 1..=15 {
            renew_to(
                &fixture,
                prost_types::Timestamp {
                    seconds: expiry.seconds + pass * 2,
                    nanos: 0,
                },
            );
            let missed = super::mirror(&app, &binding).await.expect_err("refused");
            assert_eq!(
                (missed.step, missed.code.as_str()),
                ("renew_primary", "FailedPrecondition")
            );
            if refusals.report("tenant-a", &missed) {
                reported += 1;
            }
        }
        assert_eq!(
            fixture
                .state
                .credential_reads
                .lock()
                .expect("valid test fixture")
                .len(),
            15
        );
        assert!(writes(&fixture).is_empty());
        assert_eq!(record(&fixture, &binding, "standard").await, standard);
        assert_eq!(reported, 1);
    }

    #[tokio::test]
    async fn mirror_copies_the_renewal_that_ends_a_refused_run_up() {
        let (fixture, app, binding) = enrolled().await;
        let expiry = in_minutes(10);
        hold(&fixture, &binding, "docker", expiry).await;
        hold(&fixture, &binding, "standard", expiry).await;
        let mut refusals = super::Refusals::default();
        for pass in 1..=3 {
            renew_to(
                &fixture,
                prost_types::Timestamp {
                    seconds: expiry.seconds + pass,
                    nanos: 0,
                },
            );
            let missed = super::mirror(&app, &binding).await.expect_err("refused");
            refusals.report("tenant-a", &missed);
        }
        // The shared upstream token rotated, so the next renewal succeeds.
        let renewed = in_minutes(58);
        renew_to(&fixture, renewed);
        super::mirror(&app, &binding)
            .await
            .expect("valid test fixture");
        assert!(refusals.clear("tenant-a"), "reported when it clears");
        assert_eq!(writes(&fixture), ["UpdateProvider"]);
        let standard = record(&fixture, &binding, "standard").await;
        assert_eq!(standard.credential_expiration_times[super::KEY], renewed);
        super::mirror(&app, &binding)
            .await
            .expect("valid test fixture");
        assert_eq!(writes(&fixture), ["UpdateProvider"]);
        assert!(!refusals.clear("tenant-a"));
    }

    /// The first pass for a tenant whose standard record has no expiry yet sets it, also
    /// while the primary refuses to renew.
    #[tokio::test]
    async fn mirror_sets_a_missing_standard_expiry_while_refused() {
        let (fixture, app, binding) = enrolled().await;
        let expiry = in_minutes(10);
        hold(&fixture, &binding, "docker", expiry).await;
        assert!(
            !record(&fixture, &binding, "standard")
                .await
                .credential_expiration_times
                .contains_key(super::KEY)
        );
        let missed = super::mirror(&app, &binding).await.expect_err("refused");
        assert_eq!(missed.refused_at, Some(expiry));
        assert_eq!(writes(&fixture), ["UpdateProvider"]);
        let standard = record(&fixture, &binding, "standard").await;
        assert_eq!(standard.credential_expiration_times[super::KEY], expiry);
    }

    #[test]
    fn refusals_report_a_run_up_once_and_other_failures_every_time() {
        let missed = |code: &str, refused: bool| super::Missed {
            step: "renew_primary",
            code: code.into(),
            refused_at: refused.then(prost_types::Timestamp::default),
        };
        let mut refusals = super::Refusals::default();
        assert!(refusals.report("tenant-a", &missed("FailedPrecondition", true)));
        assert!(!refusals.report("tenant-a", &missed("FailedPrecondition", true)));
        assert!(refusals.report("tenant-a", &missed("Unavailable", false)));
        assert!(refusals.report("tenant-a", &missed("Unavailable", false)));
        assert!(!refusals.report("tenant-a", &missed("FailedPrecondition", true)));
        assert!(refusals.report("tenant-a", &missed("NoExpiry", true)));
        assert!(refusals.report("tenant-b", &missed("FailedPrecondition", true)));
        assert!(refusals.clear("tenant-a"));
        assert!(!refusals.clear("tenant-a"));
        assert!(refusals.report("tenant-a", &missed("FailedPrecondition", true)));
    }

    #[tokio::test]
    async fn stable_placeholder_is_refused_on_a_gateway_that_drops_it() {
        let fixture = crate::test_fixture::fixture().await;
        let binding = fixture
            .app
            .store
            .prepare("tenant-a")
            .expect("valid test fixture");
        let mut app = fixture.app.clone();
        let mut config = (*app.config).clone();
        config.standard_runtime = Some(crate::runtime::StandardRuntime {
            gateway_endpoint: fixture.standard_endpoint.clone(),
            sandbox_image: config.sandbox_image.clone(),
            sandbox_resource_profile: config.sandbox_resource_profile,
            owner_placements: config.owner_placements.clone(),
            owner_policies: config.owner_policies.clone(),
        });
        app.config = std::sync::Arc::new(config);
        fixture
            .state
            .stable_placeholder_unsupported
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let secret = "a".repeat(64);
        super::ensure(&app, &binding, "tenant-a", &secret)
            .await
            .expect("valid test fixture");
        let standard = app
            .for_runtime(crate::runtime::Runtime::Standard)
            .expect("valid test fixture");
        let refused = super::ensure(&standard, &binding, "tenant-a", &secret)
            .await
            .expect_err("refused");
        assert_eq!(
            (refused.0, refused.1),
            (
                axum::http::StatusCode::BAD_GATEWAY,
                "vertex_stable_placeholder_unsupported"
            )
        );
        assert_eq!(
            *fixture
                .state
                .profile_imports
                .lock()
                .expect("valid test fixture"),
            [format!("docker/{}/hosted-vertex", binding.workspace_id)]
        );
        assert_eq!(
            writes(&fixture),
            ["CreateProvider", "ConfigureProviderRefresh"]
        );
    }

    #[test]
    fn profile_uses_gateway_refresh_and_only_vertex() {
        let profile = crate::fixed_profiles::parse(
            &include_str!(
                "../../../apps/studio/server/examples/thread-minion/hosted-vertex.profile.yaml"
            )
            .replace("HOSTED_TENANT", "example"),
        )
        .unwrap();
        assert!(profile.inference_capable);
        assert_eq!(profile.endpoints.len(), 1);
        assert_eq!(profile.endpoints[0].host, "aiplatform.googleapis.com");
        let refresh = profile.credentials[0].refresh.as_ref().unwrap();
        assert_eq!(
            refresh.strategy,
            crate::proto::openshell::v1::ProviderCredentialRefreshStrategy::Oauth2ClientCredentials
                as i32
        );
        assert_eq!(
            refresh.token_url,
            "https://example.tryhamster.dev/api/models/vertex-token"
        );
    }
}
