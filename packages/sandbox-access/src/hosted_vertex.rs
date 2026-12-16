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
/// ...for at least this much, which the gateway requires of the renewed token
/// (oss-openshell `grpc/provider_credentials.rs:302-305`). A sandbox's relay asks only
/// 300 seconds (`packages/sandbox-credential-relay/README.md`).
const RENEW_FOR: Duration = Duration::from_secs(20 * 60);
/// The least a renewal moves a due expiry: it was asked for at most `RENEW_WHEN` before
/// expiry and succeeds only with `RENEW_FOR` of life. A refused renewal still stores the
/// primary's refreshed copy of the same upstream token, whose expiry moves by seconds.
const RENEWAL_MOVES: Duration = Duration::from_secs(RENEW_FOR.as_secs() - RENEW_WHEN.as_secs());
/// The least life a sandbox's relay asks the primary for
/// (`packages/sandbox-credential-relay/src/lib.rs:28-33`).
const RELAY_MINIMUM: Duration = Duration::from_secs(300);
/// The primary's whole message when it refreshed a due token but the shared upstream token
/// has not rotated, quoted from oss-openshell v0.1.6-system.6
/// `crates/openshell-server/src/grpc/provider_credentials.rs:303-305`. Its other
/// `FailedPrecondition`s, such as a failed refresh (sanitised at :129-136), are failures.
const NOT_ROTATED: &str = "credential cannot meet the requested remaining lifetime";
/// How long a tenant's passes may fail in a row before it is logged as an error, once per
/// streak (`FAILING_PASSES`): leaving ten minutes of the `RENEW_WHEN` window before a due
/// token expires.
const FAILING_AFTER: Duration = Duration::from_secs(5 * 60);
const FAILING_PASSES: u32 = (FAILING_AFTER.as_secs() / PASS.as_secs()) as u32;
/// Time between two mirror passes.
const PASS: Duration = Duration::from_secs(60);
/// Consecutive refusals after which a tenant's refusal is logged as an error, once per
/// streak: twice the passes of a run-up. A healthy run-up is refused from when the token
/// falls due, `RENEW_WHEN` before it expires, until the shared token rotates before that
/// expiry; a refusal that lasts another `RENEW_WHEN` cannot be one. The gateway refuses
/// with the same message when the credential has no refresh state at all
/// (oss-openshell `grpc/provider_credentials.rs:245-247`), which never clears.
const REFUSED_PASSES: u32 = (2 * RENEW_WHEN.as_secs() / PASS.as_secs()) as u32;
/// A running sandbox's supervisor fetches its environment again at a deadline it sets on
/// each install: `expiry - min(remaining / 5, 300 s)` (oss-openshell at dc8262187,
/// `crates/openshell-supervisor/src/provider_readiness.rs:26,138-145`). Installed when the
/// previous renewal was copied, about an hour ahead, that is 300 seconds before expiry:
/// just when the relay stops serving the token, as it asks the primary for `RELAY_MINIMUM`,
/// and before the shared upstream token rotates, observed 269 to 295 seconds before
/// expiry. That fetch fails and revokes all of the sandbox's credentials until it rotates.
/// So while a renewal is refused, the standard record is written once per expiry, with its
/// own unchanged expiry, when more than `NUDGE_UNTIL` and at most `NUDGE_FROM` of it is
/// left: the write changes the record's resource version, and with it the revision every
/// running sandbox polls (`crates/openshell-server/src/grpc/policy.rs:3359-3411` at
/// v0.1.6-system.6). The supervisor polls every 10 seconds, so the fetch it makes has
/// 470 to 660 seconds left, more than the relay asks, and the deadline it then sets is
/// `remaining / 5`, 94 to 132 seconds before expiry: after the rotation. A change to the
/// supervisor's lead, the relay's minimum or the rotation point must revisit these.
///
/// The least life left at the write: the relay's minimum, plus three passes for the
/// supervisor's poll, a late pass and the seconds the primary's held copy moves.
const NUDGE_UNTIL: Duration = Duration::from_secs(RELAY_MINIMUM.as_secs() + 3 * PASS.as_secs());
/// The most life left at the write: three passes after `NUDGE_UNTIL`, so a pass that is
/// late or skipped twice still makes it. `NUDGE_FROM / 5` stays under the rotation's lead.
const NUDGE_FROM: Duration = Duration::from_secs(NUDGE_UNTIL.as_secs() + 3 * PASS.as_secs());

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

/// What one tenant's mirror pass could not do. Steps after a failed connect, read or write
/// were not run; a failed renewal is reported last, after the standard record may have
/// been written.
#[derive(Debug)]
pub(crate) struct Missed {
    step: &'static str,
    code: String,
    /// The primary refused to renew a due token only because the shared upstream token
    /// has not rotated yet.
    refused: bool,
}

impl Missed {
    fn status(step: &'static str, status: &tonic::Status) -> Self {
        Self {
            step,
            code: format!("{:?}", status.code()),
            refused: false,
        }
    }
    fn api(step: &'static str, error: &ApiError) -> Self {
        Self {
            step,
            code: error.1.into(),
            refused: false,
        }
    }
}

/// Copy the primary gateway's expiry for the hosted model token onto the standard
/// gateway's record, renewing a due token first. Each copy changes the record's resource
/// version, so the sandbox's supervisor fetches again and the stable placeholder resolves
/// the renewed token. Only the expiry crosses: the token is dropped unread. A due renewal
/// makes the primary refresh and store its token; nothing else on the primary, and no
/// other provider, is written.
pub(crate) async fn mirror(app: &App, binding: &Binding) -> Result<(), Missed> {
    let workspace = scope(&binding.workspace_id);
    let mut primary = admin_client_for(app, Runtime::Docker)
        .await
        .map_err(|error| Missed::api("connect_primary", &error))?;
    let Some(mut expiry) = read_record(&mut primary, &workspace, "read_primary")
        .await?
        .and_then(|record| record.credential_expiration_times.get(KEY).copied())
    else {
        return Ok(());
    };
    // Set when a due token was not renewed: the code, and whether the primary refused it
    // only because the shared upstream token has not rotated.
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
            Ok(None) => unrenewed = Some(("NoExpiry".to_owned(), false)),
            Err(status) => {
                let refused = status.code() == tonic::Code::FailedPrecondition
                    && status.message() == NOT_ROTATED;
                unrenewed = Some((format!("{:?}", status.code()), refused));
            }
        }
    }
    let mut standard = admin_client_for(app, Runtime::Standard)
        .await
        .map_err(|error| Missed::api("connect_standard", &error))?;
    let record = read_record(&mut standard, &workspace, "read_standard").await?;
    if let Some(record) = record {
        if record.r#type != PROVIDER || record.profile_workspace != binding.workspace_id {
            return Err(Missed {
                step: "read_standard",
                code: "UnexpectedProvider".into(),
                refused: false,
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
        // Only a live expiry is copied: from its enrollment until its first refresh the
        // primary holds a placeholder in 1970, and a sandbox's fetch against an expired
        // credential fails and revokes its credentials.
        // While a renewal fails, an expiry with less life left than a sandbox's relay asks
        // (`RELAY_MINIMUM`) is not copied either: the fetch it causes is refused, and that
        // revokes the sandbox's credentials.
        let copy = live(&expiry)
            && (unrenewed.is_none() || expiry.seconds >= now() + RELAY_MINIMUM.as_secs() as i64)
            && match record.credential_expiration_times.get(KEY) {
                None => true,
                // Without a renewal, the expiry read before it is copied only when it moved
                // forward as a renewal does: the primary may have renewed by itself. A copy
                // of each refusal's seconds-scale move would make every running sandbox
                // fetch again each minute, also in the last minutes before expiry, when
                // that fetch fails.
                Some(held) if unrenewed.is_some() => {
                    expiry.seconds >= held.seconds + RENEWAL_MOVES.as_secs() as i64
                }
                // A renewed or not yet due expiry is the live token's, also when it moved
                // back, as on a restored record.
                Some(held) => *held != expiry,
            };
        if copy {
            write_expiry(&mut standard, workspace, &record, expiry).await?;
        }
    }
    match unrenewed {
        Some((code, refused)) => Err(Missed {
            step: "renew_primary",
            code,
            refused,
        }),
        None => Ok(()),
    }
}

/// Write `expiry` onto the standard record as read, refused if the record changed since.
async fn write_expiry(
    standard: &mut OpenShellClient<Channel>,
    workspace: Option<WorkspaceSelector>,
    record: &Provider,
    expiry: Timestamp,
) -> Result<(), Missed> {
    let resource_version = record
        .metadata
        .as_ref()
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
        .map(drop)
        .map_err(|status| Missed::status("write_standard", &status))
}

/// Read a gateway's record of the provider; `None` when it has none.
async fn read_record(
    gateway: &mut OpenShellClient<Channel>,
    workspace: &Option<WorkspaceSelector>,
    step: &'static str,
) -> Result<Option<Provider>, Missed> {
    match gateway
        .get_provider(GetProviderRequest {
            workspace_scope: workspace.clone(),
            name: PROVIDER.into(),
        })
        .await
    {
        Ok(reply) => Ok(reply.into_inner().provider),
        Err(status) if status.code() == tonic::Code::NotFound => Ok(None),
        Err(status) => Err(Missed::status(step, &status)),
    }
}

/// After a pass whose renewal was refused, write the standard record's own expiry back
/// unchanged, once per expiry, while it has more than `NUDGE_UNTIL` and at most
/// `NUDGE_FROM` left, so every running sandbox fetches before its deadline falls inside
/// the relay's minimum, and say whether it wrote. `nudged` holds the expiry each tenant
/// was last written for. The primary serves that fetch from the token it holds, so it
/// must hold as long.
async fn nudge(
    app: &App,
    binding: &Binding,
    nudged: &mut HashMap<String, i64>,
) -> Result<bool, Missed> {
    let workspace = scope(&binding.workspace_id);
    let mut standard = admin_client_for(app, Runtime::Standard)
        .await
        .map_err(|error| Missed::api("connect_standard", &error))?;
    let Some(record) = read_record(&mut standard, &workspace, "read_standard").await? else {
        return Ok(false);
    };
    let Some(held) = record.credential_expiration_times.get(KEY).copied() else {
        return Ok(false);
    };
    if !nudge_due(&held) || nudged.get(&binding.tenant_id) == Some(&held.seconds) {
        return Ok(false);
    }
    let mut primary = admin_client_for(app, Runtime::Docker)
        .await
        .map_err(|error| Missed::api("connect_primary", &error))?;
    let serves = read_record(&mut primary, &workspace, "read_primary")
        .await?
        .and_then(|record| record.credential_expiration_times.get(KEY).copied())
        .is_some_and(|expiry| expiry.seconds > now() + NUDGE_UNTIL.as_secs() as i64);
    if !serves {
        return Ok(false);
    }
    write_expiry(&mut standard, workspace, &record, held).await?;
    nudged.insert(binding.tenant_id.clone(), held.seconds);
    Ok(true)
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn due(expiry: &Timestamp) -> bool {
    expiry.seconds <= now() + RENEW_WHEN.as_secs() as i64
}

fn live(expiry: &Timestamp) -> bool {
    expiry.seconds > now()
}

fn nudge_due(expiry: &Timestamp) -> bool {
    let left = expiry.seconds - now();
    left > NUDGE_UNTIL.as_secs() as i64 && left <= NUDGE_FROM.as_secs() as i64
}

/// How a missed pass is logged.
#[derive(Debug, PartialEq)]
enum Report {
    Quiet,
    Warn,
    Error,
}

/// Each tenant's current refusal and failure streaks. A refusal repeats every minute until
/// the shared upstream token rotates, so it is reported when it starts and when it clears,
/// and as an error once when it lasts `REFUSED_PASSES` in a row. Any other failure is
/// reported every time, and as an error once per streak of `FAILING_PASSES` in a row.
#[derive(Default)]
struct Reports {
    refused: HashMap<String, u32>,
    failing: HashMap<String, u32>,
}

impl Reports {
    fn report(&mut self, tenant: &str, missed: &Missed) -> Report {
        if missed.refused {
            // A refusal is returned only after every other step of the pass worked.
            self.failing.remove(tenant);
            let refused = self.refused.entry(tenant.to_owned()).or_default();
            *refused += 1;
            return match *refused {
                1 => Report::Warn,
                REFUSED_PASSES => Report::Error,
                _ => Report::Quiet,
            };
        }
        let failing = self.failing.entry(tenant.to_owned()).or_default();
        *failing += 1;
        if *failing == FAILING_PASSES {
            Report::Error
        } else {
            Report::Warn
        }
    }

    /// Whether the tenant was refused until a pass that completed.
    fn clear(&mut self, tenant: &str) -> bool {
        self.failing.remove(tenant);
        self.refused.remove(tenant).is_some()
    }
}

/// Copy the primary's expiry onto the standard record as soon as a suspended tenant
/// resumes, so a sandbox started right after its wake resolves the token the wake's
/// enrollment renewed, without waiting up to a `PASS`. A miss is left to the next pass.
pub(crate) async fn resume_tenant(app: &App, binding: &Binding) {
    if app.config.standard_runtime.is_none() {
        return;
    }
    if let Err(missed) = mirror(app, binding).await {
        tracing::warn!(
            tenant = %binding.tenant_id,
            step = missed.step,
            code = %missed.code,
            "hosted Vertex expiry not copied at resume; the next pass tries again"
        );
    }
}

/// Mirror every tenant once a minute, except suspended ones. Run only beside a standard
/// runtime.
pub async fn follow_hosted_vertex_renewals(app: App) {
    let mut interval = tokio::time::interval(PASS);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut reports = Reports::default();
    // The standard expiry each tenant's sandboxes were last made to fetch for; see `nudge`.
    let mut nudged = HashMap::new();
    loop {
        interval.tick().await;
        let started = std::time::Instant::now();
        nudged.retain(|_, expiry: &mut i64| *expiry > now());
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
            // A suspended tenant's Studio is scaled to zero, so its token endpoint answers
            // the shared ingress's 404 and the primary cannot renew: every pass would be
            // refused. Its sandboxes are stopped. Its wake enrolls the provider again, which
            // renews at once, and `resume_tenant` copies that renewal. A gate that cannot be
            // read is mirrored as before.
            if app.store.compute_suspended(tenant).unwrap_or(false) {
                reports.clear(tenant);
                continue;
            }
            match mirror(&app, &binding).await {
                Ok(()) => {
                    if reports.clear(tenant) {
                        tracing::warn!(
                            tenant,
                            step = "renew_primary",
                            "hosted Vertex expiry mirror no longer refused"
                        );
                    }
                }
                Err(missed) => {
                    match reports.report(tenant, &missed) {
                        Report::Quiet => {}
                        Report::Warn => tracing::warn!(
                            tenant,
                            step = missed.step,
                            code = %missed.code,
                            "hosted Vertex expiry mirror incomplete"
                        ),
                        Report::Error => tracing::error!(
                            tenant,
                            step = missed.step,
                            code = %missed.code,
                            passes = if missed.refused {
                                REFUSED_PASSES
                            } else {
                                FAILING_PASSES
                            },
                            "hosted Vertex expiry mirror failing; the tenant's sandboxes lose the model token when it expires"
                        ),
                    }
                    // Only a refusal shows the primary answering and holding the token.
                    if missed.refused {
                        match nudge(&app, &binding, &mut nudged).await {
                            Ok(false) => {}
                            Ok(true) => tracing::info!(
                                tenant,
                                "hosted Vertex sandboxes made to fetch before the relay minimum"
                            ),
                            Err(missed) => tracing::warn!(
                                tenant,
                                step = missed.step,
                                code = %missed.code,
                                "hosted Vertex early fetch not made"
                            ),
                        }
                    }
                }
            }
        }
        // Each tenant is visited once per pass; a walk longer than a pass skips the next
        // tick, and the nudge window and failure streaks assume about one pass a `PASS`.
        if started.elapsed() > PASS {
            tracing::warn!(
                tenants = tenants.len(),
                walked_ms = started.elapsed().as_millis() as u64,
                pass_seconds = PASS.as_secs(),
                "hosted Vertex expiry mirror pass outlasted its interval"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn standard_provider_references_the_primary_refresh_authority() {
        let fixture = crate::test_fixture::fixture().await;
        let binding = fixture
            .app
            .store
            .prepare("tenant-a")
            .expect("prepare binding");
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
            .expect("configure provider");
        let standard = app
            .for_runtime(crate::runtime::Runtime::Standard)
            .expect("standard runtime");
        super::ensure(&standard, &binding, "tenant-a", &secret)
            .await
            .expect("configure standard provider");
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
        let writes = fixture
            .state
            .provider_writes
            .lock()
            .expect("provider writes");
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
    async fn follower_leaves_a_suspended_tenant_alone() {
        let (fixture, app, binding) = enrolled().await;
        // Due, so an awake tenant's pass asks for a renewal and nudges its sandboxes.
        let expiry = in_minutes(10);
        hold(&fixture, &binding, "docker", expiry).await;
        hold(&fixture, &binding, "standard", expiry).await;
        app.store
            .set_compute_suspended(&binding.tenant_id, true)
            .expect("valid test fixture");
        let follower = tokio::spawn(super::follow_hosted_vertex_renewals(app));
        // Its first pass starts at once and walks one tenant.
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        follower.abort();
        assert!(
            fixture
                .state
                .credential_reads
                .lock()
                .expect("valid test fixture")
                .is_empty(),
            "no renewal asked"
        );
        assert!(writes(&fixture).is_empty());
    }

    #[tokio::test]
    async fn resume_copies_the_renewed_expiry_at_once() {
        let (fixture, app, binding) = enrolled().await;
        // The standard record still holds the expiry from before the suspension; the
        // wake's enrollment has renewed the primary.
        hold(&fixture, &binding, "standard", in_minutes(-7 * 24 * 60)).await;
        let renewed = in_minutes(55);
        hold(&fixture, &binding, "docker", renewed).await;
        super::resume_tenant(&app, &binding).await;
        let standard = record(&fixture, &binding, "standard").await;
        assert_eq!(standard.credential_expiration_times[super::KEY], renewed);
        assert_eq!(writes(&fixture), ["UpdateProvider"]);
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
            (missed.step, missed.code.as_str(), missed.refused),
            ("renew_primary", "FailedPrecondition", true)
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
        let mut reports = super::Reports::default();
        for _ in 0..2 {
            let missed = super::mirror(&app, &binding).await.expect_err("refused");
            assert!(missed.refused);
            reports.report("tenant-a", &missed);
        }
        let missed = super::mirror(&app, &binding).await.expect_err("refused");
        assert_eq!(
            reports.report("tenant-a", &missed),
            super::Report::Quiet,
            "reported once per run-up"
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
        let mut reports = super::Reports::default();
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
            if reports.report("tenant-a", &missed) != super::Report::Quiet {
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
        let mut refusals = super::Reports::default();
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
        assert!(missed.refused);
        assert_eq!(writes(&fixture), ["UpdateProvider"]);
        let standard = record(&fixture, &binding, "standard").await;
        assert_eq!(standard.credential_expiration_times[super::KEY], expiry);
    }

    #[test]
    fn reports_a_run_up_once_and_other_failures_every_time() {
        use super::Report::{Quiet, Warn};
        let missed = |code: &str, refused: bool| super::Missed {
            step: "renew_primary",
            code: code.into(),
            refused,
        };
        let mut reports = super::Reports::default();
        assert_eq!(
            reports.report("tenant-a", &missed("FailedPrecondition", true)),
            Warn
        );
        assert_eq!(
            reports.report("tenant-a", &missed("FailedPrecondition", true)),
            Quiet
        );
        assert_eq!(
            reports.report("tenant-a", &missed("Unavailable", false)),
            Warn
        );
        assert_eq!(
            reports.report("tenant-a", &missed("Unavailable", false)),
            Warn
        );
        assert_eq!(
            reports.report("tenant-a", &missed("FailedPrecondition", true)),
            Quiet
        );
        // Neither another FailedPrecondition nor a reply without an expiry is the run-up.
        assert_eq!(
            reports.report("tenant-a", &missed("FailedPrecondition", false)),
            Warn
        );
        assert_eq!(
            reports.report("tenant-a", &missed("FailedPrecondition", false)),
            Warn
        );
        assert_eq!(reports.report("tenant-a", &missed("NoExpiry", false)), Warn);
        assert_eq!(
            reports.report("tenant-b", &missed("FailedPrecondition", true)),
            Warn
        );
        assert!(reports.clear("tenant-a"));
        assert!(!reports.clear("tenant-a"));
        assert_eq!(
            reports.report("tenant-a", &missed("FailedPrecondition", true)),
            Warn
        );
    }

    /// A failure that persists is raised to an error once per streak, so it reaches the
    /// telemetry, which forwards errors only. The run-up's refusal never is.
    #[test]
    fn reports_raise_a_failure_streak_to_an_error_once() {
        use super::Report::{Error, Quiet, Warn};
        let failed = super::Missed {
            step: "write_standard",
            code: "Unavailable".into(),
            refused: false,
        };
        let refused = super::Missed {
            step: "renew_primary",
            code: "FailedPrecondition".into(),
            refused: true,
        };
        let mut reports = super::Reports::default();
        let levels: Vec<_> = (0..7)
            .map(|_| reports.report("tenant-a", &failed))
            .collect();
        assert_eq!(levels, [Warn, Warn, Warn, Warn, Error, Warn, Warn]);
        assert_eq!(super::FAILING_PASSES, 5);
        // A pass that completed ends the streak.
        reports.clear("tenant-a");
        for _ in 1..super::FAILING_PASSES {
            assert_eq!(reports.report("tenant-a", &failed), Warn);
        }
        // So does a refusal: every other step of its pass worked.
        assert_eq!(reports.report("tenant-a", &refused), Warn);
        for _ in 0..20 {
            assert_eq!(reports.report("tenant-a", &refused), Quiet);
        }
        for _ in 1..super::FAILING_PASSES {
            assert_eq!(reports.report("tenant-a", &failed), Warn);
        }
        assert_eq!(reports.report("tenant-a", &failed), Error);
        assert_eq!(reports.report("tenant-b", &failed), Warn);
    }

    /// A `FailedPrecondition` other than the run-up's, as a failed refresh answers for an
    /// organization out of funds, a revoked secret or a malformed token reply (sanitised
    /// by oss-openshell `grpc/provider_credentials.rs:129-136`), is reported every pass.
    #[tokio::test]
    async fn mirror_reports_other_failed_preconditions_every_pass() {
        // oss-openshell v0.1.6-system.6 crates/openshell-server/src/grpc/provider_credentials.rs:303-305:
        // Status::failed_precondition("credential cannot meet the requested remaining lifetime")
        assert_eq!(
            super::NOT_ROTATED,
            "credential cannot meet the requested remaining lifetime"
        );
        let (fixture, app, binding) = enrolled().await;
        let expiry = in_minutes(10);
        hold(&fixture, &binding, "docker", expiry).await;
        hold(&fixture, &binding, "standard", expiry).await;
        fixture
            .state
            .provider_refusals
            .lock()
            .expect("valid test fixture")
            .insert("docker/GetProviderCredentials".into(), 9);
        let mut reports = super::Reports::default();
        for _ in 0..3 {
            let missed = super::mirror(&app, &binding).await.expect_err("failed");
            assert_eq!(
                (missed.step, missed.code.as_str(), missed.refused),
                ("renew_primary", "FailedPrecondition", false)
            );
            assert_eq!(reports.report("tenant-a", &missed), super::Report::Warn);
        }
        assert!(writes(&fixture).is_empty());
    }

    /// The expiry `ensure` sets on the primary until its first refresh; the gateway stores
    /// it on the record (oss-openshell `grpc/provider.rs:5197-5216`), and a re-enrollment
    /// sets it again.
    fn placeholder() -> prost_types::Timestamp {
        prost_types::Timestamp {
            seconds: 1,
            nanos: 0,
        }
    }

    /// A pass that reads the placeholder and whose renewal fails never copies it, whether
    /// the standard record holds an expiry or not, and whether the refused renewal stored
    /// the shared token's short expiry, stored nothing, or the primary was unavailable.
    #[tokio::test]
    async fn mirror_never_copies_the_enrollment_placeholder() {
        for held in [None, Some(in_minutes(10))] {
            for (stored, unavailable) in
                [(None, false), (Some(in_minutes(10)), false), (None, true)]
            {
                let (fixture, app, binding) = enrolled().await;
                hold(&fixture, &binding, "docker", placeholder()).await;
                if let Some(held) = held {
                    hold(&fixture, &binding, "standard", held).await;
                }
                *fixture
                    .state
                    .credential_renewal
                    .lock()
                    .expect("valid test fixture") = stored;
                if unavailable {
                    fixture
                        .state
                        .provider_refusals
                        .lock()
                        .expect("valid test fixture")
                        .insert("docker/GetProviderCredentials".into(), 14);
                }
                let missed = super::mirror(&app, &binding)
                    .await
                    .expect_err("not renewed");
                assert_eq!(missed.step, "renew_primary");
                assert_eq!(
                    record(&fixture, &binding, "standard")
                        .await
                        .credential_expiration_times
                        .get(super::KEY),
                    held.as_ref(),
                    "held {held:?}, stored {stored:?}, unavailable {unavailable}"
                );
                assert!(writes(&fixture).is_empty());
            }
        }
    }

    /// A newly enrolled tenant's first pass in the run-up writes nothing; the first
    /// renewal afterwards writes the real expiry.
    #[tokio::test]
    async fn mirror_copies_the_first_renewal_after_an_enrollment() {
        let (fixture, app, binding) = enrolled().await;
        hold(&fixture, &binding, "docker", placeholder()).await;
        let missed = super::mirror(&app, &binding).await.expect_err("refused");
        assert!(missed.refused);
        assert!(writes(&fixture).is_empty());
        let renewed = in_minutes(58);
        renew_to(&fixture, renewed);
        super::mirror(&app, &binding)
            .await
            .expect("valid test fixture");
        assert_eq!(writes(&fixture), ["UpdateProvider"]);
        let standard = record(&fixture, &binding, "standard").await;
        assert_eq!(standard.credential_expiration_times[super::KEY], renewed);
    }

    /// An expiry that moved back, as on a restored primary record, is copied when it was
    /// read without a renewal or renewed, and not while a renewal fails: then it cannot be
    /// told from a stale read, and the next renewal copies whatever it renews to.
    #[tokio::test]
    async fn mirror_copies_a_backward_move_only_without_a_failed_renewal() {
        let (fixture, app, binding) = enrolled().await;
        hold(&fixture, &binding, "standard", in_minutes(50)).await;
        let restored = in_minutes(40);
        hold(&fixture, &binding, "docker", restored).await;
        super::mirror(&app, &binding)
            .await
            .expect("valid test fixture");
        let standard = record(&fixture, &binding, "standard").await;
        assert_eq!(standard.credential_expiration_times[super::KEY], restored);
        hold(&fixture, &binding, "docker", in_minutes(10)).await;
        let missed = super::mirror(&app, &binding).await.expect_err("refused");
        assert!(missed.refused);
        assert_eq!(writes(&fixture), ["UpdateProvider"]);
        assert_eq!(record(&fixture, &binding, "standard").await, standard);
        let renewed = in_minutes(30);
        renew_to(&fixture, renewed);
        super::mirror(&app, &binding)
            .await
            .expect("valid test fixture");
        let standard = record(&fixture, &binding, "standard").await;
        assert_eq!(standard.credential_expiration_times[super::KEY], renewed);
    }

    /// Runs `passes` refused passes over a due token, each moving the primary's expiry by
    /// seconds as a refused renewal does, and returns how each was reported.
    async fn refused_passes(
        fixture: &crate::test_fixture::Fixture,
        app: &crate::App,
        binding: &crate::store::Binding,
        reports: &mut super::Reports,
        passes: i64,
    ) -> Vec<super::Report> {
        let expiry = record(fixture, binding, "docker")
            .await
            .credential_expiration_times[super::KEY];
        let mut levels = Vec::new();
        for pass in 1..=passes {
            renew_to(
                fixture,
                prost_types::Timestamp {
                    seconds: expiry.seconds + pass,
                    nanos: 0,
                },
            );
            let missed = super::mirror(app, binding).await.expect_err("refused");
            assert!(missed.refused);
            levels.push(reports.report("tenant-a", &missed));
        }
        levels
    }

    /// A healthy run-up, refused on every pass from the moment the token falls due until
    /// the shared token rotates, is never an error, and neither is the next one.
    #[tokio::test]
    async fn reports_no_error_for_a_full_healthy_run_up() {
        use super::Report::{Quiet, Warn};
        let (fixture, app, binding) = enrolled().await;
        let mut reports = super::Reports::default();
        // Every pass of `RENEW_WHEN`, and one more at its edge.
        let passes = (super::RENEW_WHEN.as_secs() / super::PASS.as_secs()) as i64 + 1;
        for _ in 0..2 {
            // Due on every pass, though each refusal moves the held expiry by a second.
            let expiry = in_minutes(14);
            hold(&fixture, &binding, "docker", expiry).await;
            hold(&fixture, &binding, "standard", expiry).await;
            let levels = refused_passes(&fixture, &app, &binding, &mut reports, passes).await;
            let expected: Vec<_> = (0..passes)
                .map(|pass| if pass == 0 { Warn } else { Quiet })
                .collect();
            assert_eq!(levels, expected);
            renew_to(&fixture, in_minutes(58));
            super::mirror(&app, &binding)
                .await
                .expect("valid test fixture");
            assert!(reports.clear("tenant-a"));
        }
    }

    /// The gateway refuses with the run-up's message also when the credential has no
    /// refresh state, and that never clears: a refusal that outlasts any run-up is logged
    /// as an error once, then the tenant is quiet again.
    #[tokio::test]
    async fn reports_a_refusal_that_never_clears_as_an_error_once() {
        use super::Report::{Error, Quiet, Warn};
        let (fixture, app, binding) = enrolled().await;
        let expiry = in_minutes(10);
        hold(&fixture, &binding, "docker", expiry).await;
        hold(&fixture, &binding, "standard", expiry).await;
        let mut reports = super::Reports::default();
        let levels = refused_passes(&fixture, &app, &binding, &mut reports, 40).await;
        assert_eq!(super::REFUSED_PASSES, 30);
        let expected: Vec<_> = (1..=40)
            .map(|pass| match pass {
                1 => Warn,
                30 => Error,
                _ => Quiet,
            })
            .collect();
        assert_eq!(levels, expected);
    }

    /// While a renewal fails, an expiry with less life left than a sandbox's relay asks is
    /// not copied: the fetch it would cause is refused and revokes the sandbox's
    /// credentials. That holds over an empty standard record and over one whose expiry
    /// passed, as after the mirror was down for longer than a token's life.
    #[tokio::test]
    async fn mirror_copies_no_expiry_a_sandbox_could_not_fetch_while_refused() {
        let short = prost_types::Timestamp {
            seconds: in_minutes(0).seconds + 200,
            nanos: 0,
        };
        for held in [None, Some(in_minutes(-30))] {
            let (fixture, app, binding) = enrolled().await;
            hold(&fixture, &binding, "docker", short).await;
            if let Some(held) = held {
                hold(&fixture, &binding, "standard", held).await;
            }
            let missed = super::mirror(&app, &binding).await.expect_err("refused");
            assert!(missed.refused);
            assert_eq!(
                record(&fixture, &binding, "standard")
                    .await
                    .credential_expiration_times
                    .get(super::KEY),
                held.as_ref(),
                "held {held:?}"
            );
            assert!(writes(&fixture).is_empty());
        }
    }

    /// The follower's pass over a tenant whose renewal is refused ten minutes before its
    /// token expires writes the standard record's own expiry back unchanged: every running
    /// sandbox fetches while the relay still serves the token, and sets its next deadline
    /// after the shared token rotates.
    #[tokio::test]
    async fn follower_makes_sandboxes_fetch_before_the_relay_minimum() {
        let (fixture, app, binding) = enrolled().await;
        let expiry = in_minutes(10);
        hold(&fixture, &binding, "docker", expiry).await;
        hold(&fixture, &binding, "standard", expiry).await;
        let read = version(&record(&fixture, &binding, "standard").await);
        // Its first pass starts at once.
        let follower = tokio::spawn(super::follow_hosted_vertex_renewals(app));
        for _ in 0..100 {
            if !writes(&fixture).is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        follower.abort();
        assert_eq!(
            *fixture
                .state
                .credential_reads
                .lock()
                .expect("valid test fixture"),
            [("hosted-vertex".to_owned(), 20 * 60)],
            "one refused renewal"
        );
        assert_eq!(writes(&fixture), ["UpdateProvider"]);
        let updates = fixture
            .state
            .provider_updates
            .lock()
            .expect("valid test fixture")
            .clone();
        assert_eq!(
            updates[0].credential_expiration_times,
            std::collections::HashMap::from([(super::KEY.to_owned(), expiry)])
        );
        let standard = record(&fixture, &binding, "standard").await;
        assert_eq!(standard.credential_expiration_times[super::KEY], expiry);
        assert_eq!(version(&standard), read + 1);
    }

    /// Holds `expiry` on both gateways, runs a refused pass, then the nudge after it, and
    /// returns whether the nudge wrote.
    async fn refused_pass_then_nudge(
        fixture: &crate::test_fixture::Fixture,
        app: &crate::App,
        binding: &crate::store::Binding,
        nudged: &mut std::collections::HashMap<String, i64>,
        expiry: prost_types::Timestamp,
    ) -> bool {
        hold(fixture, binding, "docker", expiry).await;
        hold(fixture, binding, "standard", expiry).await;
        let missed = super::mirror(app, binding).await.expect_err("refused");
        assert!(missed.refused);
        super::nudge(app, binding, nudged)
            .await
            .expect("valid test fixture")
    }

    /// Once per expiry, the nudge writes the same expiry at about ten minutes left, not
    /// at fourteen, when the deadline it causes would fall before the rotation, nor at
    /// five, when the fetch it causes would be refused.
    #[tokio::test]
    async fn nudge_writes_the_same_expiry_once_ten_minutes_before_it() {
        let (fixture, app, binding) = enrolled().await;
        let mut nudged = std::collections::HashMap::new();
        let early = in_minutes(14);
        assert!(!refused_pass_then_nudge(&fixture, &app, &binding, &mut nudged, early).await);
        assert!(writes(&fixture).is_empty());
        let expiry = in_minutes(10);
        let read = version(&record(&fixture, &binding, "standard").await);
        assert!(refused_pass_then_nudge(&fixture, &app, &binding, &mut nudged, expiry).await);
        assert_eq!(writes(&fixture), ["UpdateProvider"]);
        let sent = fixture
            .state
            .provider_updates
            .lock()
            .expect("valid test fixture")[0]
            .credential_expiration_times
            .clone();
        assert_eq!(
            sent,
            std::collections::HashMap::from([(super::KEY.to_owned(), expiry)])
        );
        let standard = record(&fixture, &binding, "standard").await;
        assert_eq!(standard.credential_expiration_times[super::KEY], expiry);
        assert_eq!(version(&standard), read + 1);
        // Not twice for the same expiry.
        assert!(!refused_pass_then_nudge(&fixture, &app, &binding, &mut nudged, expiry).await);
        assert_eq!(writes(&fixture), ["UpdateProvider"]);
        // Not with five minutes left, even for an expiry not yet written for.
        let late = in_minutes(5);
        let mut fresh = std::collections::HashMap::new();
        assert!(!refused_pass_then_nudge(&fixture, &app, &binding, &mut fresh, late).await);
        assert_eq!(writes(&fixture), ["UpdateProvider"]);
        // Again for the next expiry.
        let next = prost_types::Timestamp {
            seconds: expiry.seconds + 30,
            nanos: 0,
        };
        assert!(refused_pass_then_nudge(&fixture, &app, &binding, &mut nudged, next).await);
        assert_eq!(writes(&fixture), ["UpdateProvider", "UpdateProvider"]);
        assert_eq!(
            record(&fixture, &binding, "standard")
                .await
                .credential_expiration_times[super::KEY],
            next
        );
    }

    /// No nudge for a standard record with no expiry, a past one or the enrollment
    /// placeholder, nor while the primary holds too little for the relay to serve.
    #[tokio::test]
    async fn nudge_skips_an_expiry_a_sandbox_could_not_fetch() {
        for (held, primary) in [
            (None, in_minutes(10)),
            (Some(in_minutes(-30)), in_minutes(10)),
            (Some(placeholder()), in_minutes(10)),
            (Some(in_minutes(10)), in_minutes(5)),
        ] {
            let (fixture, app, binding) = enrolled().await;
            hold(&fixture, &binding, "docker", primary).await;
            if let Some(held) = held {
                hold(&fixture, &binding, "standard", held).await;
            }
            let mut nudged = std::collections::HashMap::new();
            assert!(
                !super::nudge(&app, &binding, &mut nudged)
                    .await
                    .expect("valid test fixture"),
                "held {held:?}, primary {primary:?}"
            );
            assert!(writes(&fixture).is_empty());
            assert!(nudged.is_empty());
        }
    }

    /// For every life left at which a pass can nudge, and every supervisor poll delay up to
    /// its 10 seconds, the fetch has more than the relay's minimum left, and the deadline
    /// it then sets (oss-openshell `provider_readiness.rs:138-145`) falls after the
    /// earliest rotation observed, 269 seconds before expiry, and before expiry.
    #[test]
    fn nudge_window_lands_between_the_relay_minimum_and_the_rotation() {
        let relay = super::RELAY_MINIMUM.as_secs();
        assert_eq!(
            (super::NUDGE_UNTIL.as_secs(), super::NUDGE_FROM.as_secs()),
            (480, 660)
        );
        for left in super::NUDGE_UNTIL.as_secs() + 1..=super::NUDGE_FROM.as_secs() {
            for poll in 0..=10 {
                let fetched = left - poll;
                assert!(fetched >= relay + 150, "{left}s left, {poll}s poll");
                let lead = (fetched / 5).min(300);
                assert!((90..=140).contains(&lead), "{left}s left, {poll}s poll");
                assert!(lead + 120 < 269, "{left}s left, {poll}s poll");
            }
        }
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
        .expect("profile fixture");
        assert!(profile.inference_capable);
        assert_eq!(profile.endpoints.len(), 1);
        assert_eq!(profile.endpoints[0].host, "aiplatform.googleapis.com");
        let refresh = profile.credentials[0]
            .refresh
            .as_ref()
            .expect("refresh configuration");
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
