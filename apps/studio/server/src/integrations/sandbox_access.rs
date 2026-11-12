//! Fresh Studio authority for the private sandbox access proxy.
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use axum::{Json, Router, extract::State, http::HeaderMap, routing::post};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

#[path = "sandbox_access_owner_reads.rs"]
mod owner_reads;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AuthorizationRequest {
    tenant_id: String,
    actor_id: Uuid,
    organization_id: Uuid,
    conversation_id: Uuid,
    operation_id: Uuid,
    backend_project: Option<String>,
    action: String,
    sandbox_ref: String,
    external_grant_id: Option<Uuid>,
    /// Member subscription providers an owner placement attaches.
    #[serde(default)]
    providers: Vec<String>,
    /// The app port a member's thread preview opens; it must be one the thread's
    /// current generation declared. Only a `tm-` sandbox takes one.
    #[serde(default)]
    port: Option<u16>,
    /// The OpenShell method sandbox access forwards. A member who did not start a
    /// thread reaches its sandbox only for a preview's `GetSandbox` and `ForwardTcp`.
    /// Optional so an older sandbox access still parses; without it that member is
    /// refused.
    #[serde(default)]
    method: Option<String>,
    /// A repository profile update must keep this exact enrolled public configuration.
    our_git_profile_config: Option<Value>,
    /// The loopback port a `ForwardTcp` opens, from sandbox access. A member who did
    /// not start a thread forwards only to a port its current generation declared.
    #[serde(default)]
    forward_port: Option<u16>,
}

/// The preview runtime's question before it opens a thread's app for a member.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PreviewRequest {
    tenant_id: String,
    actor_id: Uuid,
    thread_id: Uuid,
    port: u16,
}

/// System's own actor for a project's team workspace placement (matches the owner).
pub(crate) const SYSTEM_PLACEMENT_ACTOR: Uuid =
    Uuid::from_u128(0x00000000_0000_4000_8000_000000000001);

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/internal/sandbox/authorize", post(authorize))
        .route("/internal/sandbox/preview/resolve", post(resolve_preview))
}

async fn service_tenant(state: &AppState, headers: &HeaderMap) -> AppResult<String> {
    let tenant = studio_core::env::var("STUDIO_SANDBOX_ACCESS_TENANT")
        .map_err(|_| AppError::Unauthorized)?;
    let caller = crate::agent_access::principal_auth(state, headers).await?;
    if studio_core::env::var("SYSTEM_AGENT_SERVICE_SUBJECT")
        .ok()
        .as_deref()
        != Some(caller.subject())
    {
        return Err(AppError::Forbidden);
    }
    Ok(tenant)
}

/// The same caller as a member's sandbox authorization: the runtime has read the
/// member's Studio session, and Studio decides what that member may open.
async fn resolve_preview(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<PreviewRequest>,
) -> AppResult<Json<Value>> {
    if service_tenant(&state, &headers).await? != input.tenant_id {
        return Err(AppError::Forbidden);
    }
    crate::team_work::preview::resolve(&state, input.actor_id, input.thread_id, input.port)
        .await
        .map(Json)
}

async fn authorize(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<AuthorizationRequest>,
) -> AppResult<Json<Value>> {
    let tenant = studio_core::env::var("STUDIO_SANDBOX_ACCESS_TENANT")
        .map_err(|_| AppError::Unauthorized)?;
    // Access forwards each caller's own tenant token; its registered role decides the check.
    let caller = crate::agent_access::principal_auth(&state, &headers).await?;
    let subject = |key: &str| studio_core::env::var(key).ok();
    if Some(caller.subject()) == subject("SYSTEM_AGENT_SERVICE_SUBJECT").as_deref() {
        return authorize_request(&state.pool, &state.authz, &tenant, input)
            .await
            .map(Json);
    }
    // Only a member's preview names a port.
    if input.port.is_some() {
        return Err(AppError::Forbidden);
    }
    if Some(caller.subject()) == subject("SYSTEM_OWNER_SUBJECT").as_deref() {
        return authorize_placement(&state.pool, &tenant, input)
            .await
            .map(Json);
    }
    if caller == crate::agent_access::local_principal()? {
        if input.sandbox_ref.starts_with("ps-") {
            return authorize_sign_in(&state.pool, &tenant, input)
                .await
                .map(Json);
        }
        return authorize_credential(&state.pool, &tenant, input)
            .await
            .map(Json);
    }
    Err(AppError::Forbidden)
}

/// Lowercase hex of the first 12 digits, as the owner names environments and providers.
fn compact(id: Uuid) -> String {
    id.simple().to_string()[..12].to_owned()
}

/// `<compact id>` or a replacement `<compact id>-<generation>`.
fn environment_name(rest: &str, id: Uuid) -> bool {
    rest.strip_prefix(&compact(id)).is_some_and(|suffix| {
        suffix.is_empty()
            || suffix
                .strip_prefix('-')
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// The lifecycle owner places, runs and deletes exactly the environments System
/// recorded: a thread's `tm-` sandbox for its starter's conversation, or a
/// project's `tw-` team workspace under System's own placement actor.
async fn authorize_placement(
    pool: &sqlx::PgPool,
    tenant: &str,
    input: AuthorizationRequest,
) -> AppResult<Value> {
    if input.tenant_id != tenant
        || input.external_grant_id.is_some()
        || !matches!(
            input.action.as_str(),
            "create" | "read" | "execute" | "delete" | "attach_provider" | "detach_provider"
        )
    {
        return Err(AppError::Forbidden);
    }
    if let Some(rest) = input.sandbox_ref.strip_prefix("tm-") {
        let thread: Option<(Uuid, String, Uuid)> = sqlx::query_as("SELECT thread_id,state,project_id FROM team_work WHERE conversation_id=$1 AND org_id=$2 AND actor_id=$3")
            .bind(input.conversation_id).bind(input.organization_id).bind(input.actor_id)
            .fetch_optional(pool).await?;
        let Some((thread, state, project)) = thread else {
            return Err(AppError::Forbidden);
        };
        // A member's subscription is attached only to threads that member started.
        let models = crate::providers::selected(pool, input.organization_id, Some(input.actor_id))
            .await?
            .into_values()
            .collect::<Vec<_>>();
        let github = crate::source::providers_in(pool, thread, input.actor_id).await?;
        if !environment_name(rest, thread)
            || (input.action == "create" && matches!(state.as_str(), "completed" | "stopped"))
            || (input.action != "detach_provider"
                && input
                    .providers
                    .iter()
                    .any(|provider| !models.contains(provider) && !github.contains(provider)))
        {
            return Err(AppError::Forbidden);
        }
        let github_repository = system_github_authority::repo_provider(project);
        let github_member = system_github_authority::user_provider(input.actor_id);
        if input.action == "detach_provider"
            && !crate::providers::can_detach(
                pool,
                input.organization_id,
                Some(input.actor_id),
                &input
                    .providers
                    .iter()
                    .filter(|provider| {
                        !github.contains(provider)
                            && **provider != github_repository
                            && **provider != github_member
                    })
                    .cloned()
                    .collect::<Vec<_>>(),
            )
            .await?
        {
            return Err(AppError::Forbidden);
        }
        return Ok(json!({"authorized":true,"thread_id":thread}));
    }
    if let Some(rest) = input.sandbox_ref.strip_prefix("tw-") {
        let project = input.conversation_id;
        let replacement = environment_name(rest, project);
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM team_workspaces WHERE project_id=$1 AND org_id=$2)",
        )
        .bind(project)
        .bind(input.organization_id)
        .fetch_one(pool)
        .await?;
        let models = crate::providers::selected(pool, input.organization_id, None)
            .await?
            .into_values()
            .collect::<Vec<_>>();
        if input.actor_id != SYSTEM_PLACEMENT_ACTOR
            || !replacement
            || !exists
            || (input.action != "detach_provider"
                && input
                    .providers
                    .iter()
                    .any(|provider| !models.contains(provider)))
        {
            return Err(AppError::Forbidden);
        }
        if input.action == "detach_provider"
            && !crate::providers::can_detach(pool, input.organization_id, None, &input.providers)
                .await?
        {
            return Err(AppError::Forbidden);
        }
        return Ok(json!({"authorized":true,"project_id":project}));
    }
    Err(AppError::Forbidden)
}

/// Studio places, reads, runs and deletes a `ps-` sign-in sandbox only for the
/// member whose attempt recorded it. Creating it or running a client in it needs
/// that member to be active and the attempt to be live; reading and deleting it
/// do not, so an ended attempt's sandbox can always be removed.
async fn authorize_sign_in(
    pool: &sqlx::PgPool,
    tenant: &str,
    input: AuthorizationRequest,
) -> AppResult<Value> {
    if input.tenant_id != tenant
        || input.conversation_id != input.organization_id
        || input.external_grant_id.is_some()
        || !input.providers.is_empty()
        || input.our_git_profile_config.is_some()
        || input.forward_port.is_some()
    {
        return Err(AppError::Forbidden);
    }
    let cleanup = match input.action.as_str() {
        "read" | "delete" => true,
        "create" | "execute" => false,
        _ => return Err(AppError::Forbidden),
    };
    let live: Option<bool> = sqlx::query_scalar(
        "SELECT s.created_at > now() - make_interval(secs => $4)
           AND EXISTS(SELECT 1 FROM memberships m JOIN users u ON u.id=m.user_id
                      WHERE m.org_id=s.org_id AND m.user_id=s.actor_id AND m.active AND u.active)
         FROM oauth_signin_sandboxes s WHERE s.name=$1 AND s.actor_id=$2 AND s.org_id=$3",
    )
    .bind(&input.sandbox_ref)
    .bind(input.actor_id)
    .bind(input.organization_id)
    .bind(crate::providers::SIGN_IN_LIVE_SECONDS as f64)
    .fetch_optional(pool)
    .await?;
    match live {
        Some(live) if live || cleanup => Ok(json!({"authorized":true})),
        _ => Err(AppError::Forbidden),
    }
}

/// Studio writes only an active member's own subscription provider.
async fn authorize_credential(
    pool: &sqlx::PgPool,
    tenant: &str,
    input: AuthorizationRequest,
) -> AppResult<Value> {
    if input.sandbox_ref.starts_with("github-repo-") {
        return authorize_repository_credential(pool, tenant, input).await;
    }
    if system_provider_library::connection_id(&input.sandbox_ref).is_some()
        || system_provider_library::profile_id(&input.sandbox_ref).is_some()
    {
        if input.tenant_id != tenant
            || input.action != "credential"
            || input.conversation_id != input.organization_id
            || input.external_grant_id.is_some()
            || !input.providers.is_empty()
        {
            return Err(AppError::Forbidden);
        }
        let system = input.actor_id == SYSTEM_PLACEMENT_ACTOR;
        if system || input.our_git_profile_config.is_some() {
            let config = input.our_git_profile_config.as_ref();
            if !matches!(
                (input.method.as_deref(), config),
                (Some("GetProviderProfile"), None) | (Some("UpdateProviderProfiles"), Some(_))
            ) {
                return Err(AppError::Forbidden);
            }
            let repository = system_provider_library::connection_id(&input.sandbox_ref)
                .and_then(|id| Uuid::parse_str(id).ok())
                .ok_or(AppError::Forbidden)?;
            let enrolled: Option<Value> = sqlx::query_scalar(
                "SELECT c.public_config FROM provider_connections c
                 JOIN our_git_repositories r ON r.id=c.id
                 JOIN projects p ON p.id=r.project_id AND p.org_id=c.org_id
                 WHERE c.id=$1 AND c.tenant_id=$2 AND c.org_id=$3
                   AND c.library_id='our-git' AND c.method='token'
                   AND c.state IN ('pending','active')
                   AND (NOT $4 OR (r.selected AND c.state='active'))",
            )
            .bind(repository)
            .bind(tenant)
            .bind(input.organization_id)
            .bind(system)
            .fetch_optional(pool)
            .await?;
            if enrolled.is_none() || config.is_some_and(|value| Some(value) != enrolled.as_ref()) {
                return Err(AppError::Forbidden);
            }
            if system {
                return Ok(json!({"authorized":true}));
            }
        }
        crate::providers::authorize_credential(pool, input.actor_id, &input.sandbox_ref).await?;
        return Ok(json!({"authorized":true}));
    }
    let member: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memberships m JOIN users u ON u.id=m.user_id WHERE m.org_id=$1 AND m.user_id=$2 AND m.active AND u.active)")
        .bind(input.organization_id).bind(input.actor_id).fetch_one(pool).await?;
    if input.tenant_id != tenant
        || input.action != "credential"
        || input.conversation_id != input.organization_id
        || input.external_grant_id.is_some()
        || !input.providers.is_empty()
        || !member
    {
        return Err(AppError::Forbidden);
    }
    if input.sandbox_ref != crate::coding_subscriptions::claude_provider(input.actor_id)
        && input.sandbox_ref != system_github_authority::user_provider(input.actor_id)
    {
        crate::model_access::router_providers::authorize_credential(
            pool,
            tenant,
            input.actor_id,
            input.organization_id,
            &input.sandbox_ref,
        )
        .await?;
    }
    Ok(json!({"authorized":true}))
}

/// Studio's rotation writes a project's installation token only while that
/// project has GitHub repositories, or removes it after they are gone.
async fn authorize_repository_credential(
    pool: &sqlx::PgPool,
    tenant: &str,
    input: AuthorizationRequest,
) -> AppResult<Value> {
    if input.tenant_id != tenant
        || input.action != "credential"
        || input.actor_id != SYSTEM_PLACEMENT_ACTOR
        || input.conversation_id != input.organization_id
        || input.external_grant_id.is_some()
        || !input.providers.is_empty()
    {
        return Err(AppError::Forbidden);
    }
    let projects: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM projects WHERE org_id=$1")
        .bind(input.organization_id)
        .fetch_all(pool)
        .await?;
    if !projects
        .iter()
        .any(|project| system_github_authority::repo_provider(*project) == input.sandbox_ref)
    {
        return Err(AppError::Forbidden);
    }
    Ok(json!({"authorized":true}))
}

async fn authorize_request(
    pool: &sqlx::PgPool,
    authz: &crate::authz::Authorization,
    tenant: &str,
    input: AuthorizationRequest,
) -> AppResult<Value> {
    if input.tenant_id != tenant
        || !input.providers.is_empty()
        || input.actor_id.is_nil()
        || input.operation_id.is_nil()
        || input.sandbox_ref.is_empty()
        || input.sandbox_ref.len() > 128
        || !input
            .sandbox_ref
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err(AppError::Forbidden);
    }
    let action = match input.action.as_str() {
        "read" => "read",
        "create" | "execute" | "delete" => "execute",
        _ => return Err(AppError::Forbidden),
    };
    let mut tx = pool.begin().await?;
    let scoped;
    let authz = if let Some(grant) = input.external_grant_id {
        // The grant acts in the conversation's own project when the connection covers it,
        // and otherwise in its home project, where the checks below refuse the conversation.
        let row=sqlx::query("SELECT c.actor_id,c.org_id,COALESCE((SELECT v.project_id FROM agent_conversations v WHERE v.id=$2 AND v.org_id=c.org_id AND agent_connection_covers(c.id,v.project_id)),c.project_id) AS project_id FROM agent_connections c WHERE c.id=$1 AND c.revoked_at IS NULL AND c.expires_at>now() AND c.token_hash IS NOT NULL")
            .bind(grant).bind(input.conversation_id).fetch_optional(&mut *tx).await?.ok_or(AppError::Forbidden)?;
        if row.get::<Uuid, _>("actor_id") != input.actor_id
            || row.get::<Uuid, _>("org_id") != input.organization_id
        {
            return Err(AppError::Forbidden);
        }
        scoped = authz.within_project(input.organization_id, row.get("project_id"), grant);
        &scoped
    } else {
        authz
    };
    let conversation=sqlx::query("SELECT c.project_id,c.execution_tenant,c.execution_project,p.backend_tenant_id,p.backend_project_id FROM agent_conversations c LEFT JOIN projects p ON p.id=c.project_id AND p.org_id=c.org_id WHERE c.id=$1 AND c.org_id=$2")
        .bind(input.conversation_id).bind(input.organization_id).fetch_optional(&mut *tx).await?.ok_or(AppError::Forbidden)?;
    let project: Option<Uuid> = conversation.get("project_id");
    let assigned_tenant: Option<String> = conversation
        .get::<Option<String>, _>("execution_tenant")
        .or_else(|| conversation.get("backend_tenant_id"));
    let backend: Option<String> = conversation
        .get::<Option<String>, _>("execution_project")
        .or_else(|| conversation.get("backend_project_id"));
    if assigned_tenant.as_deref() != Some(tenant)
        || input
            .backend_project
            .as_ref()
            .is_some_and(|v| Some(v) != backend.as_ref())
    {
        return Err(AppError::Forbidden);
    }
    let owner = owner_reads::active(&mut tx, &input, project).await?;
    // A thread's sandbox answers to the thread: a member who can run it, not only
    // the starter whose private conversation drives it, may open its previews. The
    // project check still applies, so a grant on the thread alone never reaches its
    // sandbox. Only `read` and `execute` get here (`owner_reads::active`). Such a
    // member gets the preview runtime's ask for a declared port, and sandbox
    // access's `GetSandbox` and `ForwardTcp`, each checked as running the thread;
    // every other method (exec, SSH, `UpdateConfig`, start, stop) stays with the
    // starter, whose checks are the ones before thread previews.
    let thread = owner.is_some() && input.sandbox_ref.starts_with("tm-");
    if input.port.is_some() && !thread {
        return Err(AppError::Forbidden);
    }
    // A preview's forward opens only a port the thread's current generation declared.
    let preview = thread
        && (input.port.is_some()
            || match input.method.as_deref() {
                Some("GetSandbox") => true,
                Some("ForwardTcp") => owner.as_ref().is_some_and(|owner| owner.forward_declared),
                _ => false,
            });
    let member = owner.as_ref().is_some_and(|owner| !owner.starter);
    if member && !preview {
        return Err(AppError::Forbidden);
    }
    // A current owner placement's read or execute only reads, and sandbox access asks
    // on every preview request, so it shares the organization's revision lock: it
    // still serializes against membership/policy revocation, which takes it
    // exclusively. Reserving a sandbox name below keeps the exclusive lock.
    let reads;
    let authz = if owner.is_some() {
        reads = authz.for_callback_reads();
        &reads
    } else {
        authz
    };
    // A member who did not start the thread gets only the preview, whatever the
    // starter's conversation admits, so only the project and the thread decide it.
    let via_preview = member
        || match authz
            .check_in_tx(
                &mut tx,
                input.actor_id,
                input.organization_id,
                input.conversation_id,
                action,
            )
            .await
        {
            Ok(()) => false,
            Err(AppError::Forbidden) if preview => true,
            Err(error) => return Err(error),
        };
    let action = if via_preview { "execute" } else { action };
    if let Some(project) = project {
        authz
            .check_in_tx(
                &mut tx,
                input.actor_id,
                input.organization_id,
                project,
                action,
            )
            .await?;
    }
    if let Some(owner_reads::Owner {
        resource,
        binding: owner,
        ..
    }) = owner
    {
        authz
            .check_in_tx(
                &mut tx,
                input.actor_id,
                input.organization_id,
                resource,
                action,
            )
            .await?;
        // A preview port is use: while a tab stays open this is its renewal signal.
        // `preview::resolve` stamps it too, on a member's open.
        if input.port.is_some() {
            sqlx::query(
                "UPDATE team_delivery_environments SET last_preview_at=now() WHERE thread_id=$1",
            )
            .bind(resource)
            .execute(&mut *tx)
            .await?;
        }
        let revision: i64 =
            sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1")
                .bind(input.organization_id)
                .fetch_one(&mut *tx)
                .await?;
        tx.commit().await?;
        return Ok(
            json!({"authorized":true,"resource_id":resource,"auth_revision":revision,"owner_binding":owner}),
        );
    }
    if input.action == "create" {
        let resource = Uuid::new_v4();
        // Keep reservation and its resource in one transaction; conflicts are never reassigned.
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id) VALUES($1,$2,$3,$4,'sandbox',false,$5)")
            .bind(resource).bind(input.organization_id).bind(project).bind(input.conversation_id).bind(input.actor_id).execute(&mut *tx).await?;
        let inserted=sqlx::query("INSERT INTO sandbox_access_bindings(tenant_id,sandbox_ref,org_id,project_id,conversation_id,resource_id,creation_operation) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(tenant_id,sandbox_ref) DO NOTHING")
            .bind(tenant).bind(&input.sandbox_ref).bind(input.organization_id).bind(project).bind(input.conversation_id).bind(resource).bind(input.operation_id).execute(&mut *tx).await?;
        if inserted.rows_affected() == 0 {
            sqlx::query("DELETE FROM resources WHERE org_id=$1 AND id=$2")
                .bind(input.organization_id)
                .bind(resource)
                .execute(&mut *tx)
                .await?;
        }
    }
    let binding=sqlx::query("SELECT resource_id,project_id,conversation_id FROM sandbox_access_bindings WHERE tenant_id=$1 AND sandbox_ref=$2 AND org_id=$3")
        .bind(tenant).bind(&input.sandbox_ref).bind(input.organization_id).fetch_optional(&mut *tx).await?.ok_or(AppError::Forbidden)?;
    if binding.get::<Option<Uuid>, _>("project_id") != project
        || binding.get::<Uuid, _>("conversation_id") != input.conversation_id
    {
        return Err(AppError::Forbidden);
    }
    let resource: Uuid = binding.get("resource_id");
    authz
        .check_in_tx(
            &mut tx,
            input.actor_id,
            input.organization_id,
            resource,
            action,
        )
        .await?;
    let revision: i64 = sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1")
        .bind(input.organization_id)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(json!({"authorized":true,"resource_id":resource,"auth_revision":revision}))
}

/// The runtime's member authorization, for contract tests outside this module.
#[cfg(test)]
pub(crate) async fn authorize_member(
    state: &AppState,
    tenant: &str,
    input: Value,
) -> AppResult<Value> {
    let input = serde_json::from_value(input).map_err(|_| AppError::Forbidden)?;
    authorize_request(&state.pool, &state.authz, tenant, input).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; uses an isolated PostgreSQL schema"]
    async fn postgres_authority_binds_names_and_observes_revocation() -> anyhow::Result<()> {
        let scratch = studio_db::test_util::TestSchema::create("sandbox_access", 5).await?;
        let pool = scratch.pool();
        let result = exercise(pool.clone()).await;
        scratch.drop().await?;
        result
    }
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; uses an isolated PostgreSQL schema"]
    async fn postgres_standard_placement_preserves_thread_project_authority() -> anyhow::Result<()>
    {
        let scratch = studio_db::test_util::TestSchema::create("sandbox_template", 5).await?;
        let result = template_placement(scratch.pool()).await;
        scratch.drop().await?;
        result
    }

    /// One thread of `project`, plus `other` with a team workspace.
    async fn template_placement(pool: sqlx::PgPool) -> anyhow::Result<()> {
        let actor = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Template owner')")
            .bind(actor)
            .execute(&pool)
            .await?;
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let org = authz.bootstrap_org(actor).await?;
        let (project, other) = (Uuid::new_v4(), Uuid::new_v4());
        for (id, slug) in [(project, "template-a"), (other, "template-b")] {
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$3)")
                .bind(id)
                .bind(org)
                .bind(slug)
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
                .bind(id).bind(org).bind(actor).execute(&pool).await?;
        }
        sqlx::query("INSERT INTO team_workspaces(project_id,org_id) VALUES($1,$2)")
            .bind(other)
            .bind(org)
            .execute(&pool)
            .await?;
        let (thread, conversation, grant) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4)")
            .bind(thread).bind(org).bind(project).bind(actor).bind(conversation).execute(&pool).await?;
        sqlx::query("INSERT INTO workspace_threads(id,thread_kind,title,brief) VALUES($1,'work','Template','Contract')")
            .bind(thread).execute(&pool).await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation,application_id) VALUES($1,$2,$3,$4,$5,$6,'system-agent')")
            .bind(conversation).bind(org).bind(thread).bind(project).bind(actor).bind(thread.to_string()).execute(&pool).await?;
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Template',$5,now()+interval '1 hour')")
            .bind(grant).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&pool).await?;
        sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256) VALUES($1,$2,$3,$4,$5,$6,'start','fixture')")
            .bind(thread).bind(org).bind(project).bind(conversation).bind(actor).bind(grant).execute(&pool).await?;

        let request = |actor: Uuid, conversation: Uuid, sandbox_ref: String| {
            serde_json::from_value::<AuthorizationRequest>(json!({
                "tenant_id":"tenant-a","actor_id":actor,"organization_id":org,
                "conversation_id":conversation,"operation_id":Uuid::new_v4(),
                "action":"create","sandbox_ref":sandbox_ref}))
            .expect("placement request fixture")
        };
        let thread_ref = format!("tm-{}", compact(thread));
        let input = request(actor, conversation, thread_ref.clone());
        assert_eq!(
            authorize_placement(&pool, "tenant-a", input).await?["thread_id"],
            json!(thread)
        );
        let workspace = || {
            let input = request(
                SYSTEM_PLACEMENT_ACTOR,
                other,
                format!("tw-{}", compact(other)),
            );
            let pool = pool.clone();
            async move { authorize_placement(&pool, "tenant-a", input).await }
        };
        sqlx::query("UPDATE projects SET backend_tenant_id='tenant-a',backend_project_id='route' WHERE id=$1").bind(project).execute(&pool).await?;
        sqlx::query("UPDATE agent_conversations SET execution_tenant='tenant-a',execution_project='route' WHERE id=$1").bind(conversation).execute(&pool).await?;
        let binding = Uuid::new_v4();
        let sandbox = Uuid::new_v4();
        sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name) VALUES($1,'openshell','active',1,$2,$3)")
            .bind(thread).bind(sandbox.to_string()).bind(&thread_ref).execute(&pool).await?;
        sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,$3,$4,'http://owner/thread/')")
            .bind(binding).bind(thread).bind(sandbox.to_string()).bind(&thread_ref).execute(&pool).await?;
        let mut read = request(actor, conversation, thread_ref.clone());
        read.action = "read".into();
        let admitted = authorize_request(&pool, &authz, "tenant-a", read).await?;
        assert_eq!(
            admitted["owner_binding"],
            json!({
                "binding_id":binding, "generation":1, "sandbox_id":sandbox,
                "workload_template":"thread-minion", "project_id":project
            }),
            "a thread binding names the thread's project"
        );
        sqlx::query(
            "UPDATE team_delivery_bindings SET state='revoked',revoked_at=now() WHERE id=$1",
        )
        .bind(binding)
        .execute(&pool)
        .await?;
        let mut read = request(actor, conversation, thread_ref.clone());
        read.action = "execute".into();
        assert!(
            matches!(
                authorize_request(&pool, &authz, "tenant-a", read).await,
                Err(AppError::Forbidden)
            ),
            "revoked thread binding cannot authorize preview execution"
        );
        assert_eq!(workspace().await?["project_id"], json!(other));
        Ok(())
    }

    async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
        let identity = crate::identity_fixture::Fixture::start().await?;
        studio_db::migrate(&pool).await?;
        let actor = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Sandbox owner')")
            .bind(actor)
            .execute(&pool)
            .await?;
        let authz = std::sync::Arc::new(crate::authz::Authorization::new(pool.clone()).await?);
        let org = authz.bootstrap_org(actor).await?;
        let project = Uuid::new_v4();
        let conversation = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug,backend_tenant_id,backend_project_id) VALUES($1,$2,'Sandbox project','sandbox','tenant-a','backend-route')").bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3),($4,$2,$1,$1,'conversation',$3)").bind(project).bind(org).bind(actor).bind(conversation).execute(&pool).await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,execution_tenant,execution_project) VALUES($1,$2,$3,$4,'test-create','tenant-a','backend-route')").bind(conversation).bind(org).bind(project).bind(actor).execute(&pool).await?;
        let secret = identity.token("runtime");
        // SAFETY: this isolated database probe runs alone and owns the test environment.
        #[allow(unsafe_code)]
        unsafe {
            std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "tenant-a");
        }
        let state = AppState {
            pool: pool.clone(),
            authz: authz.clone(),
            config: std::sync::Arc::new(crate::config::Config {
                local_auth: Default::default(),
                federation: Default::default(),
                bind: "127.0.0.1:0".parse()?,
                database_url: String::new(),
                public_origin: "http://localhost".into(),
                web_dir: "web/dist".into(),
                google_client_id: None,
                google_client_secret: None,
                bootstrap_subject: None,
                installation: "sandbox-auth-test".into(),
                smoke_token: None,
                local_container: false,
                agent_oauth_clients: vec![],
                harness_service_secret: None,
            }),
        };
        let app = router().with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let url = format!("http://{address}/internal/sandbox/authorize");
        let http = reqwest::Client::new();
        let mut request = json!({"tenant_id":"tenant-a","actor_id":actor,"organization_id":org,"conversation_id":conversation,"operation_id":Uuid::new_v4(),"backend_project":"backend-route","action":"create","sandbox_ref":"job"});
        assert_eq!(
            http.post(&url).json(&request).send().await?.status(),
            reqwest::StatusCode::UNAUTHORIZED
        );
        let response = http
            .post(&url)
            .bearer_auth(&secret)
            .json(&request)
            .send()
            .await?;
        assert_eq!(
            response.status(),
            reqwest::StatusCode::OK,
            "{}",
            response.text().await?
        );
        request["action"] = json!("execute");
        assert_eq!(
            http.post(&url)
                .bearer_auth(&secret)
                .json(&request)
                .send()
                .await?
                .status(),
            reqwest::StatusCode::OK
        );
        request["sandbox_ref"] = json!("unbound");
        assert_eq!(
            http.post(&url)
                .bearer_auth(&secret)
                .json(&request)
                .send()
                .await?
                .status(),
            reqwest::StatusCode::FORBIDDEN
        );
        request["sandbox_ref"] = json!("job");
        request["actor_id"] = json!(Uuid::new_v4());
        assert_eq!(
            http.post(&url)
                .bearer_auth(&secret)
                .json(&request)
                .send()
                .await?
                .status(),
            reqwest::StatusCode::FORBIDDEN,
            "a valid workload credential must not authorize another actor"
        );
        request["actor_id"] = json!(actor);
        request["tenant_id"] = json!("tenant-b");
        assert_eq!(
            http.post(&url)
                .bearer_auth(&secret)
                .json(&request)
                .send()
                .await?
                .status(),
            reqwest::StatusCode::FORBIDDEN
        );
        request["tenant_id"] = json!("tenant-a");
        request["backend_project"] = json!("forged");
        assert_eq!(
            http.post(&url)
                .bearer_auth(&secret)
                .json(&request)
                .send()
                .await?
                .status(),
            reqwest::StatusCode::FORBIDDEN
        );
        request["backend_project"] = json!("backend-route");
        // Owner placements have their own immutable generation records, not generic bindings.
        sqlx::query("UPDATE agent_conversations SET application_id='system-agent' WHERE id=$1")
            .bind(conversation)
            .execute(&pool)
            .await?;
        let owner_id = Uuid::new_v4();
        let sandbox_id = Uuid::new_v4();
        let name = format!("tw-{}", compact(project));
        sqlx::query("INSERT INTO team_workspaces(project_id,org_id,phase,generation,sandbox_id,sandbox_name) VALUES($1,$2,'active',1,$3,$4)")
            .bind(project).bind(org).bind(sandbox_id.to_string()).bind(&name).execute(&pool).await?;
        sqlx::query("INSERT INTO team_workspace_bindings(id,project_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,$3,$4,'http://owner/sandboxes/test/')")
            .bind(owner_id).bind(project).bind(sandbox_id.to_string()).bind(&name).execute(&pool).await?;
        request["sandbox_ref"] = json!(name);
        let owned: Value = http
            .post(&url)
            .bearer_auth(&secret)
            .json(&request)
            .send()
            .await?
            .json()
            .await?;
        assert_eq!(
            owned["owner_binding"],
            json!({
                "binding_id":owner_id, "generation":1, "sandbox_id":sandbox_id,
                "workload_template":"team-workspace", "project_id":project
            })
        );
        request["actor_id"] = json!(Uuid::new_v4());
        assert_eq!(
            http.post(&url)
                .bearer_auth(&secret)
                .json(&request)
                .send()
                .await?
                .status(),
            reqwest::StatusCode::FORBIDDEN
        );
        request["actor_id"] = json!(actor);
        request["sandbox_ref"] = json!(format!("tw-{}-2", compact(project)));
        assert_eq!(
            http.post(&url)
                .bearer_auth(&secret)
                .json(&request)
                .send()
                .await?
                .status(),
            reqwest::StatusCode::FORBIDDEN,
            "a plausible prefix is not a persisted placement"
        );
        request["sandbox_ref"] = json!(name);
        sqlx::query("UPDATE team_workspaces SET phase='lost' WHERE project_id=$1")
            .bind(project)
            .execute(&pool)
            .await?;
        assert_eq!(
            http.post(&url)
                .bearer_auth(&secret)
                .json(&request)
                .send()
                .await?
                .status(),
            reqwest::StatusCode::FORBIDDEN,
            "lost generations cannot authorize previews"
        );
        sqlx::query("UPDATE team_workspaces SET phase='active',generation=2 WHERE project_id=$1")
            .bind(project)
            .execute(&pool)
            .await?;
        assert_eq!(
            http.post(&url)
                .bearer_auth(&secret)
                .json(&request)
                .send()
                .await?
                .status(),
            reqwest::StatusCode::FORBIDDEN,
            "stale binding generation cannot authorize previews"
        );
        request["sandbox_ref"] = json!("job");
        sqlx::query("UPDATE memberships SET active=false WHERE org_id=$1 AND user_id=$2")
            .bind(org)
            .bind(actor)
            .execute(&pool)
            .await?;
        assert_eq!(
            http.post(&url)
                .bearer_auth(&secret)
                .json(&request)
                .send()
                .await?
                .status(),
            reqwest::StatusCode::FORBIDDEN,
            "membership revocation must affect next operation"
        );
        server.abort();
        Ok(())
    }
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; uses an isolated PostgreSQL schema"]
    async fn postgres_github_credentials_bind_member_and_project() -> anyhow::Result<()> {
        let scratch = studio_db::test_util::TestSchema::create("sandbox_github", 5).await?;
        let pool = scratch.pool();
        let result = github_credentials(pool.clone()).await;
        scratch.drop().await?;
        result
    }
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; uses an isolated PostgreSQL schema"]
    async fn postgres_sign_in_sandboxes_serve_only_their_live_member() -> anyhow::Result<()> {
        let scratch = studio_db::test_util::TestSchema::create("sandbox_sign_in", 5).await?;
        let result = sign_in_sandboxes(scratch.pool()).await;
        scratch.drop().await?;
        result
    }
    async fn sign_in_sandboxes(pool: sqlx::PgPool) -> anyhow::Result<()> {
        studio_db::migrate(&pool).await?;
        let (member, other) = (Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Member'),($2,'Other')")
            .bind(member)
            .bind(other)
            .execute(&pool)
            .await?;
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let org = authz.bootstrap_org(member).await?;
        let attempt = Uuid::new_v4();
        let name = format!("ps-{}", compact(attempt));
        sqlx::query("INSERT INTO oauth_signin_sandboxes(attempt_id,name,org_id,actor_id) VALUES($1,$2,$3,$4)")
            .bind(attempt).bind(&name).bind(org).bind(member).execute(&pool).await?;
        let request =
            |actor: Uuid, sandbox: &str, action: &str| -> anyhow::Result<AuthorizationRequest> {
                Ok(serde_json::from_value(
                    json!({"tenant_id":"tenant-a","actor_id":actor,
                "organization_id":org,"conversation_id":org,"operation_id":Uuid::new_v4(),
                "action":action,"sandbox_ref":sandbox}),
                )?)
            };
        let allowed = |input| {
            let pool = pool.clone();
            async move { authorize_sign_in(&pool, "tenant-a", input).await.is_ok() }
        };
        for action in ["create", "read", "execute", "delete"] {
            assert!(allowed(request(member, &name, action)?).await, "{action}");
            assert!(
                !allowed(request(other, &name, action)?).await,
                "another member: {action}"
            );
        }
        for action in ["credential", "attach_provider", ""] {
            assert!(!allowed(request(member, &name, action)?).await, "{action}");
        }
        assert!(
            !allowed(request(member, "ps-0123456789ab", "execute")?).await,
            "unrecorded"
        );
        assert!(
            authorize_sign_in(&pool, "tenant-b", request(member, &name, "execute")?)
                .await
                .is_err()
        );
        let mut grant = request(member, &name, "execute")?;
        grant.external_grant_id = Some(Uuid::new_v4());
        assert!(!allowed(grant).await);
        let mut providers = request(member, &name, "create")?;
        providers.providers = vec!["claude-sub-0123456789ab".into()];
        assert!(!allowed(providers).await);
        // An ended attempt's sandbox is only read and deleted.
        sqlx::query("UPDATE oauth_signin_sandboxes SET created_at=now()-interval '10 minutes' WHERE attempt_id=$1")
            .bind(attempt).execute(&pool).await?;
        assert!(!allowed(request(member, &name, "execute")?).await);
        assert!(!allowed(request(member, &name, "create")?).await);
        assert!(allowed(request(member, &name, "delete")?).await);
        // So is a removed member's.
        sqlx::query("UPDATE oauth_signin_sandboxes SET created_at=now() WHERE attempt_id=$1")
            .bind(attempt)
            .execute(&pool)
            .await?;
        sqlx::query("UPDATE memberships SET active=false WHERE org_id=$1 AND user_id=$2")
            .bind(org)
            .bind(member)
            .execute(&pool)
            .await?;
        assert!(!allowed(request(member, &name, "execute")?).await);
        assert!(allowed(request(member, &name, "read")?).await);
        assert!(allowed(request(member, &name, "delete")?).await);
        Ok(())
    }
    async fn github_credentials(pool: sqlx::PgPool) -> anyhow::Result<()> {
        studio_db::migrate(&pool).await?;
        let (member, other) = (Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Member'),($2,'Other')")
            .bind(member)
            .bind(other)
            .execute(&pool)
            .await?;
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let org = authz.bootstrap_org(member).await?;
        let project = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Repo project','repo-project')",
        )
        .bind(project)
        .bind(org)
        .execute(&pool)
        .await?;
        let request = |actor: Uuid, provider: String| -> anyhow::Result<AuthorizationRequest> {
            Ok(serde_json::from_value(
                json!({"tenant_id":"tenant-a","actor_id":actor,"organization_id":org,"conversation_id":org,"operation_id":Uuid::new_v4(),"action":"credential","sandbox_ref":provider}),
            )?)
        };
        let user = system_github_authority::user_provider;
        let repo = system_github_authority::repo_provider;
        // A member writes only their own GitHub user provider.
        assert!(
            authorize_credential(&pool, "tenant-a", request(member, user(member))?)
                .await
                .is_ok()
        );
        assert!(
            authorize_credential(&pool, "tenant-a", request(member, user(other))?)
                .await
                .is_err()
        );
        assert!(
            authorize_credential(&pool, "tenant-a", request(other, user(other))?)
                .await
                .is_err(),
            "non-members write nothing"
        );
        // Only System's rotation writes a project's installation token, and only in its organization.
        assert!(
            authorize_credential(
                &pool,
                "tenant-a",
                request(SYSTEM_PLACEMENT_ACTOR, repo(project))?
            )
            .await
            .is_ok()
        );
        assert!(
            authorize_credential(&pool, "tenant-a", request(member, repo(project))?)
                .await
                .is_err()
        );
        assert!(
            authorize_credential(
                &pool,
                "tenant-a",
                request(SYSTEM_PLACEMENT_ACTOR, repo(Uuid::new_v4()))?
            )
            .await
            .is_err()
        );
        assert!(
            authorize_credential(
                &pool,
                "tenant-b",
                request(SYSTEM_PLACEMENT_ACTOR, repo(project))?
            )
            .await
            .is_err()
        );
        Ok(())
    }
}
