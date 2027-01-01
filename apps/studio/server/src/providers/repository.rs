use super::*;

pub(super) fn projection(row: &PgRow, can_manage: bool) -> Value {
    json!({"capability":match row.get::<String,_>("library_id").as_str(){"tailcat"=>"network","dagger"=>"build","our-git"=>"source",_=>"inference"},"id":row.get::<Uuid,_>("id"),"libraryId":row.get::<String,_>("library_id"),"method":row.get::<String,_>("method"),"name":row.get::<String,_>("label"),"scope":row.get::<String,_>("scope"),"configuration":row.get::<Value,_>("public_config"),"state":row.get::<String,_>("state"),"selected":row.get::<bool,_>("selected"),"revision":row.get::<i64,_>("revision"),"canManage":can_manage,"reconnect":row.get::<Option<String>,_>("legacy_kind").is_some(),"unused":(!super::used_for_coding(&row.get::<String,_>("library_id"))).then_some(super::CURSOR_UNUSED)})
}
pub(super) async fn can_manage(
    state: &AppState,
    user: &CurrentUser,
    row: &PgRow,
) -> AppResult<bool> {
    Ok(match row.get::<String, _>("scope").as_str() {
        "personal" => row.get::<Option<Uuid>, _>("owner_user_id") == Some(user.user_id),
        "instance" => instance_admin(state, user).await?,
        "organization" => state
            .authz
            .check(
                user.user_id,
                row.get("org_id"),
                row.get("org_id"),
                "manage_org",
            )
            .await
            .is_ok(),
        _ => false,
    })
}
pub(crate) async fn authorize_credential(
    pool: &sqlx::PgPool,
    actor: Uuid,
    name: &str,
) -> AppResult<()> {
    let id = system_provider_library::connection_id(name)
        .or_else(|| system_provider_library::profile_id(name))
        .ok_or(AppError::Forbidden)?;
    let id = Uuid::parse_str(id).map_err(|_| AppError::Forbidden)?;
    let row = sqlx::query("SELECT * FROM provider_connections WHERE id=$1 AND tenant_id=$2")
        .bind(id)
        .bind(tenant()?)
        .fetch_optional(pool)
        .await?
        .ok_or(AppError::Forbidden)?;
    let active: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users WHERE id=$1 AND active)")
            .bind(actor)
            .fetch_one(pool)
            .await?;
    if !active {
        return Err(AppError::Forbidden);
    }
    match row.get::<String, _>("scope").as_str() {
        "personal" if row.get::<Option<Uuid>, _>("owner_user_id") == Some(actor) => Ok(()),
        "instance" if crate::auth::identity::installation_administrator(pool, actor).await? => {
            Ok(())
        }
        "organization" => {
            let org: Uuid = row.get("org_id");
            // An Our Git repository's credential belongs to its project: a member who can
            // merge Git there creates it (source::our_git). Other organization credentials
            // stay with the organization administrator.
            let project: Option<Uuid> = if row.get::<String, _>("library_id") == "our-git" {
                sqlx::query_scalar(
                    "SELECT COALESCE(access_project_id,project_id) FROM our_git_repositories WHERE id=$1",
                )
                .bind(id)
                .fetch_optional(pool)
                .await?
            } else {
                None
            };
            let (resource, action) = match project {
                Some(project) => (project, "git_merge"),
                None => (org, "manage_org"),
            };
            let authz = crate::authz::Authorization::new(pool.clone()).await?;
            let mut tx = pool.begin().await?;
            authz
                .sharing_revision()
                .check_in_tx(&mut tx, actor, org, resource, action)
                .await
        }
        _ => Err(AppError::Forbidden),
    }
}
/// Connections a thread sandbox receives, for the organization `sandbox.org` and the actor
/// `sandbox.actor` its query provides (`ONE_SANDBOX` for `$2` and `$3`).
const SANDBOX_CONNECTIONS: &str = "tenant_id=$1 AND library_id NOT IN ('our-git','tailcat','dagger') AND state='active' AND selected AND (scope='instance' OR (scope='organization' AND org_id=sandbox.org) OR (scope='personal' AND owner_user_id=sandbox.actor))";
/// The one sandbox of `$2` (organization) and `$3` (actor), for `SANDBOX_CONNECTIONS`.
const ONE_SANDBOX: &str = "(SELECT $2::uuid AS org,$3::uuid AS actor) sandbox";
/// A coding subscription a sandbox can build with: Claude or Codex signed in by subscription, and
/// Cursor while delivery uses it.
const CODING_SUBSCRIPTION: &str = if system_identity::CURSOR_CODING {
    "method='subscription' AND library_id IN ('claude-code','codex','cursor')"
} else {
    "method='subscription' AND library_id IN ('claude-code','codex')"
};

/// Which of these `(organization, actor)` thread sandboxes receive an active coding
/// subscription, in one statement. Uses the same rule as [`selected`], so attention matches
/// the sandbox.
pub(crate) async fn coding_subscriptions<'a>(
    executor: impl sqlx::Executor<'a, Database = sqlx::Postgres>,
    sandboxes: &[(Uuid, Uuid)],
) -> AppResult<std::collections::HashSet<(Uuid, Uuid)>> {
    let Ok(tenant) = tenant() else {
        return Ok(Default::default());
    };
    if sandboxes.is_empty() {
        return Ok(Default::default());
    }
    let (orgs, actors): (Vec<Uuid>, Vec<Uuid>) = sandboxes.iter().copied().unzip();
    Ok(sqlx::query_as(&format!("SELECT sandbox.org,sandbox.actor FROM unnest($2::uuid[],$3::uuid[]) sandbox(org,actor) WHERE EXISTS(SELECT 1 FROM provider_connections WHERE {SANDBOX_CONNECTIONS} AND {CODING_SUBSCRIPTION})"))
        .bind(tenant).bind(orgs).bind(actors).fetch_all(executor).await?.into_iter().collect())
}
/// The coding subscriptions the sandbox of `org` and `actor` builds with, by provider, as `update providers/subscription` names them.
pub(crate) async fn coding_subscription_providers(
    pool: &sqlx::PgPool,
    org: Uuid,
    actor: Uuid,
) -> AppResult<Vec<String>> {
    let Ok(tenant) = tenant() else {
        return Ok(Vec::new());
    };
    let libraries: Vec<String> = sqlx::query_scalar(&format!("SELECT DISTINCT library_id FROM provider_connections,{ONE_SANDBOX} WHERE {SANDBOX_CONNECTIONS} AND {CODING_SUBSCRIPTION}"))
        .bind(tenant).bind(org).bind(actor).fetch_all(pool).await?;
    Ok(libraries
        .iter()
        .filter_map(|library| super::oauth::subscription(library))
        .map(|(name, ..)| name.to_owned())
        .collect())
}
/// Personal credentials override the same slot only in that person's private thread.
pub(crate) async fn selected(
    pool: &sqlx::PgPool,
    org: Uuid,
    actor: Option<Uuid>,
) -> AppResult<std::collections::BTreeMap<String, String>> {
    if tenant().is_err() {
        return Ok(Default::default());
    }
    selected_on(&mut *pool.acquire().await?, org, actor).await
}

/// [`selected`], read through `conn` alone, for a caller that holds a transaction.
pub(crate) async fn selected_on(
    conn: &mut sqlx::PgConnection,
    org: Uuid,
    actor: Option<Uuid>,
) -> AppResult<std::collections::BTreeMap<String, String>> {
    let Ok(tenant) = tenant() else {
        return Ok(Default::default());
    };
    if let Some(actor) = actor {
        import_legacy_on(&mut *conn, actor).await?;
    }
    let rows=sqlx::query(&format!("SELECT slot,provider_name,scope,owner_user_id FROM provider_connections,{ONE_SANDBOX} WHERE {SANDBOX_CONNECTIONS} ORDER BY CASE scope WHEN 'instance' THEN 0 WHEN 'organization' THEN 1 ELSE 2 END,id"))
        .bind(tenant).bind(org).bind(actor).fetch_all(&mut *conn).await?;
    let mut by_slot = std::collections::BTreeMap::new();
    for row in rows {
        by_slot.insert(
            row.get::<String, _>("slot"),
            row.get::<String, _>("provider_name"),
        );
    }
    Ok(by_slot)
}

/// The connection whose key a sandbox holds in one slot.
pub(crate) struct HeldKey {
    /// Its name in Settings.
    pub name: String,
    /// The person it belongs to, for a personal connection.
    pub owner: Option<Uuid>,
    /// Whether it belongs to one organization and not to the instance.
    pub organization: bool,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

/// The connection that [`selected`] gives the sandbox of `org` and `actor` in `slot`.
pub(crate) async fn held_in_slot(
    conn: &mut sqlx::PgConnection,
    org: Uuid,
    actor: Option<Uuid>,
    slot: &str,
) -> AppResult<Option<HeldKey>> {
    let Ok(tenant) = tenant() else {
        return Ok(None);
    };
    let row = sqlx::query(&format!("SELECT label,scope,owner_user_id,created_at FROM provider_connections,{ONE_SANDBOX} WHERE {SANDBOX_CONNECTIONS} AND slot=$4 ORDER BY CASE scope WHEN 'instance' THEN 0 WHEN 'organization' THEN 1 ELSE 2 END DESC,id DESC LIMIT 1"))
        .bind(tenant).bind(org).bind(actor).bind(slot).fetch_optional(conn).await?;
    Ok(row.map(|row| HeldKey {
        name: row.get("label"),
        owner: row.get("owner_user_id"),
        organization: row.get::<String, _>("scope") == "organization",
        created_at: row.get("created_at"),
    }))
}

/// The personal connections a thread sandbox of `org` and `actor` selects, as
/// `(connection, library, method, public configuration)`. Uses the same rule as
/// [`selected`]. Only the owner of a personal connection may act on its profile.
pub(super) async fn selected_personal(
    pool: &sqlx::PgPool,
    org: Uuid,
    actor: Uuid,
) -> AppResult<Vec<(Uuid, String, String, system_provider_library::Configuration)>> {
    let Ok(tenant) = tenant() else {
        return Ok(Vec::new());
    };
    let rows = sqlx::query(&format!(
        "SELECT id,library_id,method,public_config FROM provider_connections,{ONE_SANDBOX} WHERE {SANDBOX_CONNECTIONS} AND scope='personal' ORDER BY id"
    ))
    .bind(tenant)
    .bind(org)
    .bind(Some(actor))
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let sqlx::types::Json(public) = row.get::<sqlx::types::Json<
                system_provider_library::Configuration,
            >, _>("public_config");
            (
                row.get("id"),
                row.get("library_id"),
                row.get("method"),
                public,
            )
        })
        .collect())
}

/// The non-secret Codex account of the connection a thread sandbox selects for
/// the `codex` slot, chosen by the same scope order as [`selected`]. OpenShell
/// does not project custom profile config into the sandbox, so System carries it.
pub(crate) async fn selected_codex_account(
    pool: &sqlx::PgPool,
    org: Uuid,
    actor: Option<Uuid>,
) -> AppResult<Option<String>> {
    let Ok(tenant) = tenant() else {
        return Ok(None);
    };
    let rows: Vec<Option<String>> = sqlx::query_scalar(&format!("SELECT public_config->>'accountId' FROM provider_connections,{ONE_SANDBOX} WHERE {SANDBOX_CONNECTIONS} AND slot='codex' ORDER BY CASE scope WHEN 'instance' THEN 0 WHEN 'organization' THEN 1 ELSE 2 END,id"))
        .bind(tenant).bind(org).bind(actor).fetch_all(pool).await?;
    Ok(rows.into_iter().last().flatten().filter(|account| {
        !account.is_empty() && account.len() <= 256 && account.bytes().all(|b| b.is_ascii_graphic())
    }))
}

pub(crate) async fn can_detach(
    pool: &sqlx::PgPool,
    org: Uuid,
    actor: Option<Uuid>,
    names: &[String],
) -> AppResult<bool> {
    for name in names {
        let row=sqlx::query("SELECT scope,owner_user_id,org_id FROM provider_connections WHERE tenant_id=$1 AND provider_name=$2")
            .bind(tenant()?).bind(name).fetch_optional(pool).await?;
        let Some(row) = row else {
            if actor
                .is_some_and(|actor| crate::coding_subscriptions::claude_provider(actor) == *name)
            {
                continue;
            }
            if crate::source::is_thread_sign_in(pool, org, name).await? {
                continue;
            }
            if let Some(id) = name
                .strip_prefix("openrouter-")
                .or_else(|| name.strip_prefix("tuara-"))
                .and_then(|value| Uuid::parse_str(value).ok())
            {
                let owned: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM model_connections WHERE id=$1 AND org_id=$2)",
                )
                .bind(id)
                .bind(org)
                .fetch_one(pool)
                .await?;
                if owned {
                    continue;
                }
            }
            return Ok(false);
        };
        let allowed = match row.get::<String, _>("scope").as_str() {
            "instance" => true,
            "personal" => actor.is_some() && row.get::<Option<Uuid>, _>("owner_user_id") == actor,
            "organization" => row.get::<Option<Uuid>, _>("org_id") == Some(org),
            _ => false,
        };
        if !allowed {
            return Ok(false);
        }
    }
    Ok(true)
}
