//! Fresh, transaction-bound policy snapshots. No long-lived authorization cache.
mod admin;
mod admin_policy;
mod identity_roles;
mod invited_access;
mod people_access;
mod request_cache;
#[cfg(any(test, feature = "test-util"))]
pub mod test_roles;
mod tier_guard;
mod tiers;
mod turn;
use crate::error::{AppError, AppResult};
pub use admin::router;
pub use admin::{
    GrantInput, ProjectInput, RenameInput, UnitInput, change_group_membership_as,
    change_membership_as, create_grant_as, create_project_in_tx, create_unit_in_tx,
    name as resource_name, remove_grant_as, rename_in_tx,
};
pub(crate) use admin::{InvitedRestore, SET_MEMBERSHIP_ACTIVE, restore_invited_in_tx};
pub use invited_access::{InvitedAccess, parse_tier, tier_name};
pub use people_access::{
    LISTING_STATEMENT_TIMEOUT, MEMBER_ACCESS, MemberListing, listing_failure, listing_snapshot,
    managed_resources, member_listing, tiers as tier_role_list,
};
pub use request_cache::{
    RequestAuthzStats, ensure_request_cache, invalidate_request_cache, request_cache_stats,
    with_request_cache, without_request_cache,
};
pub use tiers::{
    ADMIN_ONLY_ACTIONS, ADMIN_TIER, CONTRIBUTOR_TIER, READ_ONLY_TIER, TIER_SOURCE,
    converge_tier_roles, delegated_actions, tier_roles,
};
pub use turn::{ORGANIZATION_LINE, lock_organization, share_organization};
/// Project scope, resource scope, approved read sources and their revisions.
type QueryScopes = (Option<Uuid>, Option<Uuid>, Vec<Uuid>, Vec<i64>);

/// The immutable restrictions a read query must apply in addition to the resource's ACL.
pub struct ReadQueryScope {
    pub organization: Option<Uuid>,
    pub project: Option<Uuid>,
    pub resource: Option<Uuid>,
    pub source_ids: Vec<Uuid>,
    pub source_versions: Vec<i64>,
}
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool, Row};
use studio_core::project_bindings::InstanceSignals;
use uuid::Uuid;

pub const ACTIONS: &[&str] = &[
    "read",
    "create",
    "comment",
    "edit",
    "review",
    "approve",
    "execute",
    "release",
    "git_read",
    "git_write",
    "git_merge",
    "manage_access",
    "manage_org",
    "delegate",
];
pub const RESOURCE_KINDS: &[&str] = &[
    "organization",
    "business_unit",
    "project",
    "thread",
    "document",
    "conversation",
    "attachment",
    "run",
    "preview",
    "release",
    "finding",
    "knowledge",
    "goal",
    "initiative",
    "measure",
    "memory",
    "skill",
    "sandbox",
];
#[cfg(test)]
const MODEL: &str = include_str!("model.conf");

/// Evaluates `some(where (p.eft == allow)) && !some(where (p.eft == deny))` for one `action`
/// over `(action, effect)` policy rows. Equivalent to `model.conf` when `sub`, `org`, and
/// `resource` are fixed for the call.
fn action_allowed_by_effects(action: &str, effects: &[(String, String)]) -> bool {
    let mut has_allow = false;
    for (row_action, effect) in effects {
        if row_action == action {
            if effect == "deny" {
                return false;
            }
            if effect == "allow" {
                has_allow = true;
            }
        }
    }
    has_allow
}
#[derive(Clone)]
pub struct Authorization {
    pool: PgPool,
    project_scope: Option<(Uuid, Uuid)>,
    external_grant: Option<Uuid>,
    resource_scope: Option<(Uuid, Uuid)>,
    approved_read_sources: Option<(Uuid, Vec<(Uuid, i64)>)>,
    shares_revision: bool,
}
/// Decisions on the actions asked of one resource. Serializes as a map of action to whether
/// it is allowed, the shape API projections expose.
pub struct Permissions<'a>(Vec<(&'a str, bool)>);
impl Permissions<'_> {
    /// Whether `action` was asked and is allowed.
    pub fn allows(&self, action: &str) -> bool {
        self.0
            .iter()
            .any(|(asked, allowed)| *asked == action && *allowed)
    }
}
impl serde::Serialize for Permissions<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.0.iter().copied())
    }
}
/// Ordinary and delegable actions at one access-management scope.
struct AccessActions {
    effective: Vec<bool>,
    delegable: Vec<bool>,
}
impl AccessActions {
    fn allows(&self, action: &str) -> bool {
        ACTIONS
            .iter()
            .zip(&self.effective)
            .any(|(asked, allowed)| *asked == action && *allowed)
    }

    fn can_delegate<'a>(&self, actions: impl Iterator<Item = &'a str>) -> bool {
        delegation_allowed(actions, |action| {
            ACTIONS
                .iter()
                .zip(&self.delegable)
                .any(|(asked, allowed)| *asked == action && *allowed)
        })
    }
}

fn delegation_allowed<'a>(
    mut actions: impl Iterator<Item = &'a str>,
    mut allows: impl FnMut(&str) -> bool,
) -> bool {
    allows("delegate") && actions.all(allows)
}

impl Authorization {
    pub async fn new(pool: PgPool) -> AppResult<Self> {
        Ok(Self {
            pool,
            project_scope: None,
            external_grant: None,
            resource_scope: None,
            approved_read_sources: None,
            shares_revision: false,
        })
    }
    /// An external grant narrows every owning API's policy checks, including
    /// projections and checks performed again under mutation locks.
    pub fn within_project(&self, org: Uuid, project: Uuid, grant: Uuid) -> Self {
        Self {
            pool: self.pool.clone(),
            project_scope: Some((org, project)),
            external_grant: Some(grant),
            resource_scope: self.resource_scope,
            approved_read_sources: self.approved_read_sources.clone(),
            shares_revision: self.shares_revision,
        }
    }
    /// The same policy and scopes, read over `pool`: a path with a pool of its own checks its
    /// authorization there too, so a full shared pool cannot stall it.
    pub fn on_pool(&self, pool: PgPool) -> Self {
        Self {
            pool,
            ..self.clone()
        }
    }
    /// The same policy without a project scope, for a connection that covers several
    /// projects: the caller then names each project and checks it on its own.
    pub fn across_projects(&self) -> Self {
        Self {
            project_scope: None,
            external_grant: None,
            ..self.clone()
        }
    }
    /// The same policy, whose [`check_in_tx`](Self::check_in_tx) shares the organization's
    /// revision row with other checks. A change of access still waits for the transaction's
    /// commit, and a check still waits for a change of access, so a withdrawal is seen as early
    /// as with the exclusive lock.
    ///
    /// For a transaction that only reads, or whose writes are guarded by a row of their own. Not
    /// for one that changes access later (`bump_in_tx`): two of those would wait for each other.
    /// Nor for one that relies on being the organization's only guarded change, such as a count
    /// followed by an insert.
    pub fn sharing_revision(&self) -> Self {
        Self {
            shares_revision: true,
            ..self.clone()
        }
    }
    pub fn shares_revision(&self) -> bool {
        self.shares_revision
    }
    /// A durable automation grant cannot escape its named resource subtree.
    pub fn within_resource(&self, org: Uuid, resource: Uuid) -> Self {
        Self {
            resource_scope: Some((org, resource)),
            approved_read_sources: None,
            ..self.clone()
        }
    }
    /// Owning APIs must prove this immutable evidence list before mounting it.
    /// Exact current-version reads only; project scopes and ordinary ACLs still apply.
    pub fn within_approved_read_sources(
        &self,
        org: Uuid,
        mut sources: Vec<(Uuid, i64)>,
    ) -> AppResult<Self> {
        if sources.len() > 500 || sources.iter().any(|(_, version)| *version < 1) {
            return Err(AppError::Invalid(
                "Approved source scope exceeds its bounds.".into(),
            ));
        }
        sources.sort_unstable();
        sources.dedup();
        Ok(Self {
            approved_read_sources: Some((org, sources)),
            ..self.clone()
        })
    }
    fn query_scopes(&self, org: Uuid, action: &str) -> AppResult<QueryScopes> {
        if self.project_scope.is_some_and(|(scope, _)| scope != org)
            || self.resource_scope.is_some_and(|(scope, _)| scope != org)
            || self
                .approved_read_sources
                .as_ref()
                .is_some_and(|(scope, _)| *scope != org)
        {
            return Err(AppError::Forbidden);
        }
        let sources = if action == "read" {
            self.approved_read_sources
                .as_ref()
                .map(|(_, sources)| sources.as_slice())
                .unwrap_or_default()
        } else {
            &[]
        };
        Ok((
            self.project_scope.map(|(_, id)| id),
            self.resource_scope.map(|(_, id)| id),
            sources.iter().map(|(id, _)| *id).collect(),
            sources.iter().map(|(_, version)| *version).collect(),
        ))
    }
    /// Query restrictions for a list that may span organizations. Conflicting scopes admit
    /// no organization, just as each organization's `filter_visible` check would deny it.
    pub fn read_query_scope(&self) -> AppResult<ReadQueryScope> {
        let organization = self
            .project_scope
            .map(|(org, _)| org)
            .or(self.resource_scope.map(|(org, _)| org))
            .or(self.approved_read_sources.as_ref().map(|(org, _)| *org));
        let (project, resource, source_ids, source_versions) =
            self.query_scopes(organization.unwrap_or_default(), "read")?;
        Ok(ReadQueryScope {
            organization,
            project,
            resource,
            source_ids,
            source_versions,
        })
    }
    pub fn external_grant_id(&self) -> Option<Uuid> {
        self.external_grant
    }
    pub async fn check(
        &self,
        actor: Uuid,
        org: Uuid,
        resource: Uuid,
        action: &str,
    ) -> AppResult<()> {
        if self.allowed(actor, org, resource, &[action]).await?[0] {
            Ok(())
        } else {
            Err(AppError::Forbidden)
        }
    }
    /// [`check`](Self::check) read over `conn`, for a caller that already holds a connection of
    /// this policy's pool: taking a second one while it holds the first can wait for itself.
    /// It takes no lock and answers as `check` does.
    pub async fn check_on(
        &self,
        conn: &mut PgConnection,
        actor: Uuid,
        org: Uuid,
        resource: Uuid,
        action: &str,
    ) -> AppResult<()> {
        if self
            .allowed_on(Some(conn), actor, org, resource, &[action])
            .await?[0]
        {
            Ok(())
        } else {
            Err(AppError::Forbidden)
        }
    }
    /// Each of `actions` on one resource, allowed or not, read from one policy snapshot. A
    /// permission set costs one evaluation of the actor's grants, not one per action.
    pub async fn permissions<'a>(
        &self,
        actor: Uuid,
        org: Uuid,
        resource: Uuid,
        actions: &[&'a str],
    ) -> AppResult<Permissions<'a>> {
        let allowed = self.allowed(actor, org, resource, actions).await?;
        Ok(Permissions(actions.iter().copied().zip(allowed).collect()))
    }
    async fn allowed(
        &self,
        actor: Uuid,
        org: Uuid,
        resource: Uuid,
        actions: &[&str],
    ) -> AppResult<Vec<bool>> {
        self.allowed_on(None, actor, org, resource, actions).await
    }
    /// `allowed` over `held`, or over a connection of the pool.
    async fn allowed_on(
        &self,
        held: Option<&mut PgConnection>,
        actor: Uuid,
        org: Uuid,
        resource: Uuid,
        actions: &[&str],
    ) -> AppResult<Vec<bool>> {
        if let Some(cache) = request_cache::current_cache() {
            let denied = vec![false; actions.len()];
            let resource_scope = match self.resource_scope {
                Some((scope_org, _)) if scope_org != org => return Ok(denied),
                Some((_, scope)) => Some(scope),
                None => None,
            };
            let project_scope = match self.project_scope {
                Some((scope_org, _)) if scope_org != org => return Ok(denied),
                Some((_, project)) => Some(project),
                None => None,
            };
            let approved_version = if resource_scope.is_some() {
                self.approved_read_sources
                    .as_ref()
                    .filter(|(scope_org, _)| *scope_org == org)
                    .and_then(|(_, sources)| sources.iter().find(|(id, _)| *id == resource))
                    .map(|(_, version)| *version)
            } else {
                None
            };
            let key = request_cache::RequestAuthzKey {
                actor,
                org,
                resource,
                project_scope,
                resource_scope,
                approved_version,
            };
            let (generation, mask) = cache.lookup(&key);
            let cached: Option<Vec<bool>> = actions
                .iter()
                .map(|&action| match request_cache::action_bit(action) {
                    Some(bit) => mask.get(bit),
                    None => Some(false),
                })
                .collect();
            if let Some(results) = cached {
                cache.record_hit();
                return Ok(results);
            }
            // Any miss evaluates the whole requested set, so one call still reads one snapshot.
            let mut pooled;
            let conn = match held {
                Some(conn) => conn,
                None => {
                    pooled = self.pool.acquire().await?;
                    &mut *pooled
                }
            };
            let evaluated = self
                .evaluate_all(conn, actor, org, resource, actions, false)
                .await?;
            cache.record_sql_and_insert(generation, key, actions, &evaluated);
            return Ok(evaluated);
        }
        // `evaluate_all` runs one read-only SQL statement over STABLE/IMMUTABLE functions,
        // which executes on a single PostgreSQL MVCC snapshot without BEGIN/REPEATABLE READ/COMMIT.
        let mut pooled;
        let conn = match held {
            Some(conn) => conn,
            None => {
                pooled = self.pool.acquire().await?;
                &mut *pooled
            }
        };
        self.evaluate_all(conn, actor, org, resource, actions, false)
            .await
    }
    /// `check` inside a listing's snapshot (`listing_snapshot`): the check and the rows read
    /// after it see one policy state, and no lock is taken. A read-only listing must use this,
    /// not `check_in_tx`, whose lock on the organization row holds every guarded change and
    /// model admission back until the listing commits.
    pub async fn check_read_in_tx(
        &self,
        conn: &mut PgConnection,
        actor: Uuid,
        org: Uuid,
        resource: Uuid,
        action: &str,
    ) -> AppResult<()> {
        self.evaluate(conn, actor, org, resource, action, false)
            .await
    }
    /// `check` in a transaction whose changes depend on it: access cannot change until the
    /// commit. It locks the organization's revision row, exclusively unless this policy
    /// [shares it](Self::sharing_revision), and every other exclusive check in the organization
    /// waits meanwhile, each on a connection of its own. Keep the transaction short: load from
    /// storage, Git or the network before it.
    pub async fn check_in_tx(
        &self,
        conn: &mut PgConnection,
        actor: Uuid,
        org: Uuid,
        resource: Uuid,
        action: &str,
    ) -> AppResult<()> {
        invalidate_request_cache();
        // Hold the revision row until commit, making revocation and guarded mutations linearizable.
        let revision = if self.shares_revision {
            share_organization(conn, org).await?
        } else {
            lock_organization(conn, org).await?
        };
        revision.ok_or(AppError::Forbidden)?;
        self.evaluate(conn, actor, org, resource, action, false)
            .await
    }
    async fn evaluate(
        &self,
        conn: &mut PgConnection,
        actor: Uuid,
        org: Uuid,
        resource: Uuid,
        action: &str,
        delegation: bool,
    ) -> AppResult<()> {
        if self
            .evaluate_all(conn, actor, org, resource, &[action], delegation)
            .await?[0]
        {
            Ok(())
        } else {
            Err(AppError::Forbidden)
        }
    }
    /// Whether the actor may take each of `actions` on the resource, in order. The scopes,
    /// membership, resource and grants are evaluated in a single read-only SQL statement.
    async fn evaluate_all(
        &self,
        conn: &mut PgConnection,
        actor: Uuid,
        org: Uuid,
        resource: Uuid,
        actions: &[&str],
        delegation: bool,
    ) -> AppResult<Vec<bool>> {
        let denied = vec![false; actions.len()];
        let resource_scope = match self.resource_scope {
            Some((scope_org, _)) if scope_org != org => return Ok(denied),
            Some((_, scope)) => Some(scope),
            None => None,
        };
        let project_scope = match self.project_scope {
            Some((scope_org, _)) if scope_org != org => return Ok(denied),
            Some((_, project)) => Some(project),
            None => None,
        };
        let mut allowed: Vec<bool> = Vec::with_capacity(actions.len());
        let mut requested: Vec<&str> = Vec::with_capacity(actions.len());
        for &action in actions {
            let valid = ACTIONS.contains(&action);
            allowed.push(valid);
            if valid && !requested.contains(&action) {
                requested.push(action);
            }
        }
        if requested.is_empty() {
            return Ok(denied);
        }
        // Outside `resource_scope`, only an approved read source's exact current version is readable.
        let approved_version: Option<i64> = if resource_scope.is_some() && !delegation {
            self.approved_read_sources
                .as_ref()
                .filter(|(scope_org, _)| *scope_org == org)
                .and_then(|(_, sources)| sources.iter().find(|(id, _)| *id == resource))
                .map(|(_, version)| *version)
        } else {
            None
        };
        // Combine membership validity + guest check, resource kind + archive + project scope,
        // optional resource-subtree walk, and `authz_scope_grants` + `authz_grant_valid` into one
        // snapshot-consistent query. Short-circuit gates ensure the ancestor walk and
        // `authz_scope_grants` never run when membership, resource, or action filters reject early.
        //
        // The ancestor walk here (like `filter_visible_in_tx`, `accessible_resource_ids_filtered`,
        // and admin explanation) needs no OFFSET 0 fence: each step is a primary-key lookup per
        // ancestor. `authz_scope_grants` (migration 0118) is the one definition of weighed grants.
        let effects: Vec<(String, String)> = sqlx::query_as(
            r#"WITH member AS MATERIALIZED (
                SELECT (m.kind = 'guest') AS is_guest
                FROM organizations o
                JOIN memberships m ON m.org_id = o.id
                JOIN users u ON u.id = m.user_id
                WHERE o.id = $1 AND m.user_id = $3 AND m.active AND u.active AND authz_member_valid(o.id, u.id)
            ), res AS MATERIALIZED (
                SELECT r.kind, (p.archived_at IS NOT NULL) AS archived, r.version
                FROM resources r
                LEFT JOIN projects p ON p.id = COALESCE(r.project_id, r.id) AND p.org_id = r.org_id
                WHERE r.org_id = $1 AND r.id = $2
                  AND r.kind = ANY($6::text[])
                  AND ($8::uuid IS NULL OR r.project_id = $8 OR (r.id = $8 AND r.kind = 'project'))
            ), scope_check AS MATERIALIZED (
                SELECT m.is_guest, r.kind, r.archived, r.version,
                    ($7::uuid IS NULL OR EXISTS (
                        WITH RECURSIVE ancestors AS (
                            SELECT id, parent_id, ARRAY[id] AS seen
                            FROM resources
                            WHERE id = $2 AND org_id = $1
                            UNION ALL
                            SELECT r2.id, r2.parent_id, a.seen || r2.id
                            FROM resources r2
                            JOIN ancestors a ON r2.id = a.parent_id
                            WHERE r2.org_id = $1 AND NOT r2.id = ANY(a.seen) AND cardinality(a.seen) < 128
                        )
                        SELECT 1 FROM ancestors WHERE id = $7
                    )) AS within
                FROM member m
                CROSS JOIN res r
            ), eligible_actions AS MATERIALIZED (
                SELECT q.action
                FROM scope_check s
                CROSS JOIN unnest($4::text[]) q(action)
                WHERE (s.within OR (q.action = 'read' AND $9::bigint IS NOT NULL AND s.version = $9::bigint))
                  AND (NOT s.archived OR q.action IN ('read', 'git_read'))
                  AND NOT (q.action = 'manage_org' AND s.kind <> 'organization')
                  AND NOT (s.is_guest AND (
                      s.kind IN ('organization', 'business_unit', 'project')
                      OR q.action NOT IN ('read', 'comment', 'edit', 'create', 'review', 'approve')
                  ))
            ), scope_grants AS MATERIALIZED (
                SELECT g.*
                FROM (SELECT 1 WHERE EXISTS (SELECT 1 FROM eligible_actions)) _gate
                CROSS JOIN LATERAL authz_scope_grants($1, $3, $2) g
            ), candidates AS MATERIALIZED (
                SELECT q.action, g.id, g.effect,
                    CASE WHEN q.action = ANY(g.actions) THEN q.action ELSE 'manage_org' END AS checked
                FROM eligible_actions q
                CROSS JOIN scope_grants g
                WHERE NOT g.overflow
                  AND (q.action = ANY(g.actions)
                    OR (authz_org_admin_implies(q.action, $5)
                        AND g.resource_id = $1
                        AND g.effect = 'allow'
                        AND 'manage_org' = ANY(g.actions)))
                  AND (g.expires_at IS NULL OR g.expires_at > now())
                  AND (g.effect = 'deny'
                    OR (NOT g.blocked AND (NOT $5 OR g.delegable OR NOT q.action = ANY(g.actions))))
            ), valid AS MATERIALIZED (
                SELECT id
                FROM (SELECT DISTINCT ON (id) id, checked FROM candidates ORDER BY id) c
                WHERE authz_grant_valid(id, checked, ARRAY[]::uuid[])
            )
            SELECT DISTINCT c.action, c.effect FROM candidates c JOIN valid v ON v.id = c.id
            UNION
            SELECT q.action, 'deny' FROM eligible_actions q WHERE EXISTS (SELECT 1 FROM scope_grants WHERE overflow)"#,
        )
        .bind(org)
        .bind(resource)
        .bind(actor)
        .bind(&requested)
        .bind(delegation)
        .bind(RESOURCE_KINDS)
        .bind(resource_scope)
        .bind(project_scope)
        .bind(approved_version)
        .fetch_all(&mut *conn)
        .await?;
        for (slot, action) in allowed.iter_mut().zip(actions) {
            if *slot {
                *slot = action_allowed_by_effects(action, &effects);
            }
        }
        Ok(allowed)
    }
    /// Parity-verification entrypoint exposing [`Self::evaluate_all`] to tests and the
    /// read-only database parity runner (`examples/authz_parity.rs`).
    #[cfg(any(test, feature = "test-util"))]
    pub async fn evaluate_all_in_tx(
        &self,
        conn: &mut PgConnection,
        actor: Uuid,
        org: Uuid,
        resource: Uuid,
        actions: &[&str],
        delegation: bool,
    ) -> AppResult<Vec<bool>> {
        self.evaluate_all(conn, actor, org, resource, actions, delegation)
            .await
    }
    pub async fn require_delegation_in_tx(
        &self,
        conn: &mut PgConnection,
        actor: Uuid,
        org: Uuid,
        resource: Uuid,
        actions: &[String],
    ) -> AppResult<()> {
        self.check_in_tx(conn, actor, org, resource, "manage_access")
            .await?;
        let delegated: Vec<&str> = std::iter::once("delegate")
            .chain(actions.iter().map(String::as_str))
            .collect();
        let allowed = self
            .evaluate_all(conn, actor, org, resource, &delegated, true)
            .await?;
        if !delegation_allowed(actions.iter().map(String::as_str), |action| {
            delegated
                .iter()
                .zip(&allowed)
                .any(|(asked, allowed)| *asked == action && *allowed)
        }) {
            return Err(AppError::Forbidden);
        }
        Ok(())
    }
    /// Nonlocking decisions for an access projection's existing read-only snapshot.
    async fn access_actions_in_tx(
        &self,
        conn: &mut PgConnection,
        actor: Uuid,
        org: Uuid,
        resource: Uuid,
    ) -> AppResult<AccessActions> {
        let effective = self
            .evaluate_all(conn, actor, org, resource, ACTIONS, false)
            .await?;
        let mut actions = AccessActions {
            effective,
            delegable: Vec::new(),
        };
        if !actions.allows("manage_access") {
            return Err(AppError::Forbidden);
        }
        actions.delegable = self
            .evaluate_all(conn, actor, org, resource, ACTIONS, true)
            .await?;
        Ok(actions)
    }
    /// Delegable (actor, role) pairs in the caller's read-only policy snapshot. Like audience
    /// filtering, this batches the SQL policy predicate without enforcers or revision locks.
    /// Saving a grant must still use `require_delegation_in_tx` under the mutation guard. A
    /// tier role below the organization does not ask for `manage_org`, as when it is granted.
    pub async fn delegable_roles_in_tx(
        &self,
        conn: &mut PgConnection,
        org: Uuid,
        resource: Uuid,
        actors: &[Uuid],
        roles: &[Uuid],
    ) -> AppResult<Vec<(Uuid, Uuid)>> {
        if actors.len() > 500 || roles.len() > 500 {
            return Err(AppError::Invalid(
                "Authorization batches are limited to 500 actors and roles.".into(),
            ));
        }
        let (project, scope, _, _) = self.query_scopes(org, "manage_access")?;
        Ok(sqlx::query_as(
            "WITH requested AS MATERIALIZED (
                SELECT r.id FROM resources r
                LEFT JOIN projects p ON p.id=COALESCE(r.project_id,r.id) AND p.org_id=r.org_id
                WHERE r.org_id=$1 AND r.id=$2 AND r.kind=ANY($5) AND p.archived_at IS NULL
                  AND ($6::uuid IS NULL OR r.project_id=$6 OR (r.id=$6 AND r.kind='project'))
                  AND ($7::uuid IS NULL OR EXISTS(WITH RECURSIVE a AS (
                    SELECT r.id,r.parent_id,ARRAY[r.id] seen
                    UNION ALL SELECT p.id,p.parent_id,a.seen||p.id FROM resources p JOIN a ON p.id=a.parent_id
                    WHERE p.org_id=$1 AND NOT p.id=ANY(a.seen) AND cardinality(a.seen)<128
                  ) SELECT 1 FROM a WHERE a.id=$7))
            ), managers AS MATERIALIZED (
                SELECT actor,r.id AS resource FROM requested r CROSS JOIN unnest($3::uuid[]) actor
                WHERE authz_permission_valid($1,actor,r.id,'manage_access',false,ARRAY[]::uuid[])
                  AND authz_permission_valid($1,actor,r.id,'delegate',true,ARRAY[]::uuid[])
            )
            SELECT m.actor,role.id FROM managers m
            JOIN authz_roles role ON role.org_id=$1 AND role.id=ANY($4)
            WHERE role.actions <@ $8::text[] AND NOT EXISTS (
                SELECT 1 FROM unnest(role.actions) action
                WHERE NOT (action='manage_org' AND role.tier IS NOT NULL AND m.resource<>$1)
                  AND NOT authz_permission_valid($1,m.actor,m.resource,action,true,ARRAY[]::uuid[])
            )",
        )
        .bind(org)
        .bind(resource)
        .bind(actors)
        .bind(roles)
        .bind(RESOURCE_KINDS)
        .bind(project)
        .bind(scope)
        .bind(ACTIONS)
        .fetch_all(&mut *conn)
        .await?)
    }

    pub async fn filter_visible(
        &self,
        actor: Uuid,
        org: Uuid,
        ids: Vec<Uuid>,
        action: &str,
    ) -> AppResult<Vec<Uuid>> {
        let mut conn = self.pool.acquire().await?;
        self.filter_visible_in_tx(&mut conn, actor, org, ids, action)
            .await
    }
    pub async fn filter_visible_in_tx(
        &self,
        conn: &mut PgConnection,
        actor: Uuid,
        org: Uuid,
        ids: Vec<Uuid>,
        action: &str,
    ) -> AppResult<Vec<Uuid>> {
        if ids.len() > 500 {
            return Err(AppError::Invalid(
                "Authorization batches are limited to 500 resources.".into(),
            ));
        }
        if !ACTIONS.contains(&action) {
            return Err(AppError::Forbidden);
        }
        let (project, scope, sources, versions) = self.query_scopes(org, action)?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let visible:Vec<Uuid>=sqlx::query_scalar("WITH requested AS MATERIALIZED (SELECT r.id FROM resources r WHERE r.org_id=$1 AND r.id=ANY($2) AND r.kind=ANY($5) AND ($6::uuid IS NULL OR r.project_id=$6 OR (r.id=$6 AND r.kind='project')) AND ($7::uuid IS NULL OR EXISTS(SELECT 1 FROM unnest($8::uuid[],$9::bigint[]) s(id,version) WHERE s.id=r.id AND s.version=r.version) OR EXISTS(WITH RECURSIVE a AS (SELECT r.id,r.parent_id,ARRAY[r.id] seen UNION ALL SELECT p.id,p.parent_id,a.seen||p.id FROM resources p JOIN a ON p.id=a.parent_id WHERE p.org_id=$1 AND NOT p.id=ANY(a.seen) AND cardinality(a.seen)<128) SELECT 1 FROM a WHERE a.id=$7))) SELECT p.id FROM authz_permitted_resources($1,$3,ARRAY(SELECT id FROM requested),$4) p(id)").bind(org).bind(&ids).bind(actor).bind(action).bind(RESOURCE_KINDS).bind(project).bind(scope).bind(sources).bind(versions).fetch_all(&mut *conn).await?;
        let visible: std::collections::HashSet<Uuid> = visible.into_iter().collect();
        Ok(ids.into_iter().filter(|id| visible.contains(id)).collect())
    }
    /// Filters an audience using the same policy and request scopes as individual checks.
    pub async fn filter_actors(
        &self,
        org: Uuid,
        resource: Uuid,
        actors: Vec<Uuid>,
        action: &str,
    ) -> AppResult<Vec<Uuid>> {
        let mut conn = self.pool.acquire().await?;
        self.filter_actors_in_tx(&mut conn, org, resource, actors, action)
            .await
    }

    pub async fn filter_actors_in_tx(
        &self,
        conn: &mut PgConnection,
        org: Uuid,
        resource: Uuid,
        actors: Vec<Uuid>,
        action: &str,
    ) -> AppResult<Vec<Uuid>> {
        if actors.len() > 500 {
            return Err(AppError::Invalid(
                "Authorization batches are limited to 500 actors.".into(),
            ));
        }
        if !ACTIONS.contains(&action) {
            return Err(AppError::Forbidden);
        }
        let (project, scope, sources, versions) = self.query_scopes(org, action)?;
        if actors.is_empty() {
            return Ok(Vec::new());
        }
        let allowed: Vec<Uuid> = sqlx::query_scalar(
            "WITH requested AS MATERIALIZED (
                SELECT r.id FROM resources r
                WHERE r.org_id=$1 AND r.id=$2 AND r.kind=ANY($5)
                  AND ($6::uuid IS NULL OR r.project_id=$6 OR (r.id=$6 AND r.kind='project'))
                  AND ($7::uuid IS NULL
                    OR EXISTS(SELECT 1 FROM unnest($8::uuid[],$9::bigint[]) s(id,version) WHERE s.id=r.id AND s.version=r.version)
                    OR EXISTS(WITH RECURSIVE a AS (
                        SELECT r.id,r.parent_id,ARRAY[r.id] seen
                        UNION ALL SELECT p.id,p.parent_id,a.seen||p.id FROM resources p JOIN a ON p.id=a.parent_id
                        WHERE p.org_id=$1 AND NOT p.id=ANY(a.seen) AND cardinality(a.seen)<128
                    ) SELECT 1 FROM a WHERE a.id=$7))
            )
            SELECT actor FROM requested r CROSS JOIN unnest($3::uuid[]) actor
            WHERE authz_permission_valid($1,actor,r.id,$4,false,ARRAY[]::uuid[])",
        )
        .bind(org)
        .bind(resource)
        .bind(&actors)
        .bind(action)
        .bind(RESOURCE_KINDS)
        .bind(project)
        .bind(scope)
        .bind(sources)
        .bind(versions)
        .fetch_all(&mut *conn)
        .await?;
        let allowed: std::collections::HashSet<Uuid> = allowed.into_iter().collect();
        Ok(actors
            .into_iter()
            .filter(|actor| allowed.contains(actor))
            .collect())
    }

    pub async fn ensure_audience_subset_in_tx(
        &self,
        conn: &mut PgConnection,
        org: Uuid,
        source: Uuid,
        destination: Uuid,
    ) -> AppResult<()> {
        if self
            .audience_is_subset_in_tx(conn, org, source, destination)
            .await?
        {
            Ok(())
        } else {
            Err(AppError::Conflict(
                "The destination includes people without access to this source.".into(),
            ))
        }
    }
    /// Whether every member who may read `destination` may also read `source`.
    pub async fn audience_is_subset_in_tx(
        &self,
        conn: &mut PgConnection,
        org: Uuid,
        source: Uuid,
        destination: Uuid,
    ) -> AppResult<bool> {
        let unsafe_audience:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memberships m WHERE m.org_id=$1 AND m.active AND authz_permission_valid($1,m.user_id,$3,'read',false,ARRAY[]::uuid[]) AND NOT authz_permission_valid($1,m.user_id,$2,'read',false,ARRAY[]::uuid[]))").bind(org).bind(source).bind(destination).fetch_one(&mut *conn).await?;
        Ok(!unsafe_audience)
    }
    pub async fn accessible_resource_ids(
        &self,
        actor: Uuid,
        org: Uuid,
        kind: &str,
        limit: i64,
    ) -> AppResult<Vec<Uuid>> {
        self.accessible_resource_ids_filtered(actor, org, kind, None, limit)
            .await
    }
    pub async fn accessible_resource_ids_filtered(
        &self,
        actor: Uuid,
        org: Uuid,
        kind: &str,
        project: Option<Uuid>,
        limit: i64,
    ) -> AppResult<Vec<Uuid>> {
        if !RESOURCE_KINDS.contains(&kind) || !(1..=500).contains(&limit) {
            return Err(AppError::Invalid("Invalid resource query.".into()));
        }
        let (project_scope, scope, sources, versions) = self.query_scopes(org, "read")?;
        let ids=sqlx::query_scalar("SELECT r.id FROM resources r WHERE r.org_id=$1 AND r.kind=$3 AND ($5::uuid IS NULL OR r.project_id=$5) AND ($6::uuid IS NULL OR r.project_id=$6 OR (r.id=$6 AND r.kind='project')) AND ($7::uuid IS NULL OR EXISTS(SELECT 1 FROM unnest($8::uuid[],$9::bigint[]) s(id,version) WHERE s.id=r.id AND s.version=r.version) OR EXISTS(WITH RECURSIVE a AS (SELECT r.id,r.parent_id,ARRAY[r.id] seen UNION ALL SELECT p.id,p.parent_id,a.seen||p.id FROM resources p JOIN a ON p.id=a.parent_id WHERE p.org_id=$1 AND NOT p.id=ANY(a.seen) AND cardinality(a.seen)<128) SELECT 1 FROM a WHERE a.id=$7)) AND authz_permission_valid($1,$2,r.id,'read',false,ARRAY[]::uuid[]) ORDER BY r.updated_at DESC,r.id LIMIT $4").bind(org).bind(actor).bind(kind).bind(limit).bind(project).bind(project_scope).bind(scope).bind(sources).bind(versions).fetch_all(&self.pool).await?;
        Ok(ids)
    }
    /// Records an access change: moves the organization's access-rule revision, which every
    /// agent read, stored approval and Chief file index compares, and audits the action. Only
    /// for an action that changes who may do what; anything else is [`Self::audit_in_tx`].
    pub async fn bump_in_tx(
        conn: &mut PgConnection,
        org: Uuid,
        actor: Uuid,
        resource: Uuid,
        action: &str,
        data: Value,
    ) -> AppResult<()> {
        invalidate_request_cache();
        let revision:i64=sqlx::query_scalar("UPDATE organizations SET auth_revision=auth_revision+1 WHERE id=$1 RETURNING auth_revision").bind(org).fetch_one(&mut *conn).await?;
        sqlx::query("INSERT INTO authz_invalidation_outbox(org_id,revision) VALUES($1,$2)")
            .bind(org)
            .bind(revision)
            .execute(&mut *conn)
            .await?;
        Self::audit_in_tx(conn, org, actor, resource, action, data).await
    }
    /// Audits an action that changes nobody's access, such as raising or deciding a source
    /// change, and leaves the access-rule revision where it is. Moving it would refuse agent
    /// reads in flight and make Chief load every document of the project again.
    pub async fn audit_in_tx(
        conn: &mut PgConnection,
        org: Uuid,
        actor: Uuid,
        resource: Uuid,
        action: &str,
        data: Value,
    ) -> AppResult<()> {
        sqlx::query("INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) VALUES($1,$2,$3,$4,$5)").bind(org).bind(actor).bind(resource).bind(action).bind(data).execute(&mut *conn).await?;
        Ok(())
    }
    /// Whether this transaction inserted the resource: its row is this transaction's own and was
    /// created at this transaction's start. A row the transaction only updated keeps its older
    /// creation time.
    async fn created_in_tx(conn: &mut PgConnection, org: Uuid, resource: Uuid) -> AppResult<bool> {
        Ok(sqlx::query_scalar(
            "SELECT xmin::text=(pg_current_xact_id()::xid)::text AND created_at=now() FROM resources WHERE org_id=$1 AND id=$2",
        )
        .bind(org)
        .bind(resource)
        .fetch_optional(&mut *conn)
        .await?
        .unwrap_or(false))
    }
    /// [`Self::bump_in_tx`] when `bump`; otherwise [`Self::audit_in_tx`].
    async fn record_in_tx(
        conn: &mut PgConnection,
        bump: bool,
        org: Uuid,
        actor: Uuid,
        resource: Uuid,
        action: &str,
        data: Value,
    ) -> AppResult<()> {
        invalidate_request_cache();
        if bump {
            return Self::bump_in_tx(conn, org, actor, resource, action, data).await;
        }
        Self::audit_in_tx(conn, org, actor, resource, action, data).await
    }
    /// Working access for a member who accepted an invitation: without it an invited
    /// person signs in to an organization in which they can do nothing until an
    /// administrator grants a role by hand. A suspended membership gains nothing.
    pub async fn grant_invited_member_in_tx(
        &self,
        conn: &mut PgConnection,
        org: Uuid,
        user: Uuid,
    ) -> AppResult<()> {
        self.grant_invited_access_in_tx(conn, org, user, &InvitedAccess::default())
            .await
    }
    /// The access an accepted invitation names, in the transaction that admits the person, so
    /// they never hold more, even briefly. A workspace invitation gives its role on the
    /// organization, Contributor by default, as before. A project invitation gives its role on
    /// each named project and nothing on the organization: the person sees no other project.
    /// A project where the person already holds every action of the invited role keeps the
    /// access they have; a lower role there is raised to the invited one. Accepting never
    /// lowers anyone. A suspended membership gains nothing.
    pub async fn grant_invited_access_in_tx(
        &self,
        conn: &mut PgConnection,
        org: Uuid,
        user: Uuid,
        access: &InvitedAccess,
    ) -> AppResult<()> {
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM memberships WHERE org_id=$1 AND user_id=$2 AND active)",
        )
        .bind(org)
        .bind(user)
        .fetch_one(&mut *conn)
        .await?;
        if !active {
            return Ok(());
        }
        let tier = access.tier.unwrap_or(INVITED_MEMBER_TIER);
        if access.projects.is_empty() {
            return self
                .internal_tier_grant(conn, org, org, user, tier, "invitation", false)
                .await;
        }
        for &project in &access.projects {
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM resources WHERE org_id=$1 AND id=$2 AND kind='project')",
            )
            .bind(org)
            .bind(project)
            .fetch_one(&mut *conn)
            .await?;
            if !exists {
                tracing::warn!(organization = %org, %project, "An invitation named a project that no longer exists");
                continue;
            }
            // Tiers nest, so access that already holds every action of the invited tier keeps
            // what it has; anything less is raised to the invited tier, never lowered.
            let invited = tier_actions(tier);
            let held = self
                .evaluate_all(conn, user, org, project, &invited, false)
                .await?;
            if held.iter().all(|held| *held) {
                continue;
            }
            // A lower project role the person holds there gives way to the invited one.
            sqlx::query(
                "DELETE FROM authz_grants g USING authz_roles r WHERE r.org_id=g.org_id AND r.id=g.role_id \
                 AND g.org_id=$1 AND g.resource_id=$2 AND g.subject_type='user' AND g.subject_id=$3 \
                 AND g.source=$4 AND r.tier IS NOT NULL AND r.tier<$5",
            )
            .bind(org)
            .bind(project)
            .bind(user)
            .bind(TIER_SOURCE)
            .bind(tier)
            .execute(&mut *conn)
            .await?;
            self.internal_tier_grant(conn, org, project, user, tier, TIER_SOURCE, false)
                .await?;
        }
        Ok(())
    }
    pub async fn grant_owner_in_tx(
        &self,
        conn: &mut PgConnection,
        org: Uuid,
        resource: Uuid,
        creator: Uuid,
    ) -> AppResult<()> {
        if resource == org {
            return self
                .internal_tier_grant(conn, org, resource, creator, ADMIN_TIER, "owner", true)
                .await;
        }
        let parent: Option<Uuid> =
            sqlx::query_scalar("SELECT parent_id FROM resources WHERE org_id=$1 AND id=$2")
                .bind(org)
                .bind(resource)
                .fetch_one(&mut *conn)
                .await?;
        let parent = parent.unwrap_or(org);
        lock_organization(conn, org)
            .await?
            .ok_or(sqlx::Error::RowNotFound)?;
        let valid: bool = sqlx::query_scalar("SELECT authz_member_valid($1,$2)")
            .bind(org)
            .bind(creator)
            .fetch_one(&mut *conn)
            .await?;
        if !valid {
            return Err(AppError::Forbidden);
        }
        // Owner grants on a record this transaction created give access to that record alone,
        // and grants pass down, never up, so they change no access to anything that existed
        // before: they are audited but do not move the access-rule revision (decision
        // 5915c1e7). Every agent read in flight would otherwise refuse with "Access rules
        // changed" each time a teammate's agent starts a conversation.
        let bump = !Self::created_in_tx(conn, org, resource).await?;
        let owned: Vec<&str> = ACTIONS
            .iter()
            .copied()
            .filter(|a| *a != "manage_org")
            .collect();
        sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions,builtin) SELECT md5($1::text||':owner-role:'||a)::uuid,$1,'Owner: '||a,ARRAY[a],true FROM unnest($2::text[]) a ON CONFLICT(org_id,name) DO NOTHING").bind(org).bind(&owned).execute(&mut *conn).await?;
        // Each decision is about the parent, and the grants added below are all on `resource`,
        // so the parent is evaluated once for every action rather than once per grant.
        let held = self
            .evaluate_all(conn, creator, org, parent, &owned, false)
            .await?;
        let delegated: Vec<&str> = std::iter::once("delegate")
            .chain(owned.iter().copied())
            .collect();
        let delegable = self
            .evaluate_all(conn, creator, org, parent, &delegated, true)
            .await?;
        for (index, action) in owned.iter().enumerate() {
            let role = format!("Owner: {action}");
            if ["read", "comment", "edit", "create"].contains(action) {
                self.internal_grant_recorded(
                    conn,
                    org,
                    resource,
                    creator,
                    &role,
                    "owner_authored",
                    false,
                    bump,
                )
                .await?;
            } else if held[index] {
                self.linked_owner_grant(
                    conn, org, resource, creator, parent, &role, action, false, bump,
                )
                .await?;
            }
            if delegable[0] && delegable[index + 1] {
                self.linked_owner_grant(
                    conn, org, resource, creator, parent, &role, action, true, bump,
                )
                .await?;
            }
        }
        Ok(())
    }
    #[allow(clippy::too_many_arguments)]
    async fn linked_owner_grant(
        &self,
        conn: &mut PgConnection,
        org: Uuid,
        resource: Uuid,
        creator: Uuid,
        parent: Uuid,
        role: &str,
        action: &str,
        delegable: bool,
        bump: bool,
    ) -> AppResult<()> {
        let source = if delegable {
            "owner_delegate"
        } else {
            "owner_cap"
        };
        let id:Uuid=sqlx::query_scalar("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,delegable,source) SELECT $1,$2,$3,'user',$4,id,'allow',$6,$7 FROM authz_roles WHERE org_id=$2 AND name=$5 ON CONFLICT(org_id,resource_id,subject_type,subject_id,role_id,effect,source) DO UPDATE SET delegable=excluded.delegable RETURNING id").bind(Uuid::new_v4()).bind(org).bind(resource).bind(creator).bind(role).bind(delegable).bind(source).fetch_one(&mut *conn).await?;
        let actions = if delegable {
            vec![action.to_string(), "delegate".into()]
        } else {
            vec![action.to_string()]
        };
        sqlx::query("INSERT INTO authz_grant_lineage(grant_id,org_id,issuer_id,authority_resource_id,required_actions,require_delegable,require_manage_access) VALUES($1,$2,$3,$4,$5,$6,false) ON CONFLICT(grant_id) DO NOTHING").bind(id).bind(org).bind(creator).bind(parent).bind(actions).bind(delegable).execute(&mut *conn).await?;
        Self::record_in_tx(
            conn,
            bump,
            org,
            creator,
            resource,
            "access.owner_cap",
            json!({"action":action,"parentId":parent}),
        )
        .await
    }
    /// Give a thread participant the Contributor tier on `resource`. The actor must be able
    /// to delegate each of its actions there.
    pub async fn grant_participant_role_in_tx(
        &self,
        conn: &mut PgConnection,
        org: Uuid,
        resource: Uuid,
        actor: Uuid,
        target: Uuid,
    ) -> AppResult<()> {
        let (role_id, actions) = tier_role(conn, org, PARTICIPANT_TIER).await?;
        // manage_org exists only at the organization; a participant tier is below it.
        let actions = delegated_actions(actions, Some(PARTICIPANT_TIER), resource == org);
        self.require_delegation_in_tx(conn, actor, org, resource, &actions)
            .await?;
        let valid: bool = sqlx::query_scalar("SELECT authz_member_valid($1,$2)")
            .bind(org)
            .bind(target)
            .fetch_one(&mut *conn)
            .await?;
        if !valid {
            return Err(AppError::Forbidden);
        }
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) VALUES($1,$2,$3,'user',$4,$5,'allow','participant') ON CONFLICT DO NOTHING").bind(Uuid::new_v4()).bind(org).bind(resource).bind(target).bind(role_id).execute(&mut *conn).await?;
        let id:Uuid=sqlx::query_scalar("SELECT id FROM authz_grants WHERE org_id=$1 AND resource_id=$2 AND subject_type='user' AND subject_id=$3 AND role_id=$4 AND effect='allow' AND source='participant'").bind(org).bind(resource).bind(target).bind(role_id).fetch_one(&mut *conn).await?;
        let mut requirements = actions;
        requirements.push("delegate".into());
        sqlx::query("INSERT INTO authz_grant_lineage(grant_id,org_id,issuer_id,authority_resource_id,required_actions) VALUES($1,$2,$3,$4,$5) ON CONFLICT(grant_id) DO UPDATE SET issuer_id=excluded.issuer_id,authority_resource_id=excluded.authority_resource_id,required_actions=excluded.required_actions").bind(id).bind(org).bind(actor).bind(resource).bind(requirements).execute(&mut *conn).await?;
        Self::bump_in_tx(
            conn,
            org,
            actor,
            resource,
            "access.participant",
            json!({"subjectId":target,"tier":PARTICIPANT_TIER}),
        )
        .await?;
        Ok(())
    }
    /// Grant the organization's tier role `tier`, as `internal_grant` does.
    #[allow(clippy::too_many_arguments)]
    async fn internal_tier_grant(
        &self,
        conn: &mut PgConnection,
        org: Uuid,
        resource: Uuid,
        user: Uuid,
        tier: i16,
        source: &str,
        delegable: bool,
    ) -> AppResult<()> {
        let (role_id, _) = tier_role(conn, org, tier).await?;
        self.grant_role_id(conn, org, resource, user, role_id, source, delegable)
            .await
    }
    /// Grant the role named `role`; a missing role is refused, never skipped.
    #[allow(clippy::too_many_arguments)]
    #[cfg(test)]
    async fn internal_grant(
        &self,
        conn: &mut PgConnection,
        org: Uuid,
        resource: Uuid,
        user: Uuid,
        role: &str,
        source: &str,
        delegable: bool,
    ) -> AppResult<()> {
        self.internal_grant_recorded(conn, org, resource, user, role, source, delegable, true)
            .await
    }
    /// [`Self::internal_grant`], moving the access-rule revision only when `bump`.
    #[allow(clippy::too_many_arguments)]
    async fn internal_grant_recorded(
        &self,
        conn: &mut PgConnection,
        org: Uuid,
        resource: Uuid,
        user: Uuid,
        role: &str,
        source: &str,
        delegable: bool,
        bump: bool,
    ) -> AppResult<()> {
        let role_id: Uuid =
            sqlx::query_scalar("SELECT id FROM authz_roles WHERE org_id=$1 AND name=$2")
                .bind(org)
                .bind(role)
                .fetch_optional(&mut *conn)
                .await?
                .ok_or(AppError::NotFound)?;
        self.grant_role_id_recorded(conn, org, resource, user, role_id, source, delegable, bump)
            .await
    }
    #[allow(clippy::too_many_arguments)]
    async fn grant_role_id(
        &self,
        conn: &mut PgConnection,
        org: Uuid,
        resource: Uuid,
        user: Uuid,
        role_id: Uuid,
        source: &str,
        delegable: bool,
    ) -> AppResult<()> {
        self.grant_role_id_recorded(conn, org, resource, user, role_id, source, delegable, true)
            .await
    }
    /// [`Self::grant_role_id`], moving the access-rule revision only when `bump`.
    #[allow(clippy::too_many_arguments)]
    async fn grant_role_id_recorded(
        &self,
        conn: &mut PgConnection,
        org: Uuid,
        resource: Uuid,
        user: Uuid,
        role_id: Uuid,
        source: &str,
        delegable: bool,
        bump: bool,
    ) -> AppResult<()> {
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM memberships WHERE org_id=$1 AND user_id=$2 AND active)",
        )
        .bind(org)
        .bind(user)
        .fetch_one(&mut *conn)
        .await?;
        if !active {
            return Err(AppError::Forbidden);
        }
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,delegable,source) VALUES($1,$2,$3,'user',$4,$5,'allow',$6,$7) ON CONFLICT DO NOTHING").bind(Uuid::new_v4()).bind(org).bind(resource).bind(user).bind(role_id).bind(delegable).bind(source).execute(&mut *conn).await?;
        Self::record_in_tx(
            conn,
            bump,
            org,
            user,
            resource,
            "access.grant",
            json!({"source":source}),
        )
        .await
    }
    async fn remove_participant_in_tx(
        &self,
        conn: &mut PgConnection,
        org: Uuid,
        resource: Uuid,
        user: Uuid,
        actor: Uuid,
    ) -> AppResult<()> {
        sqlx::query("DELETE FROM authz_grants WHERE org_id=$1 AND resource_id=$2 AND subject_type='user' AND subject_id=$3 AND source='participant'").bind(org).bind(resource).bind(user).execute(&mut *conn).await?;
        Self::bump_in_tx(
            conn,
            org,
            actor,
            resource,
            "access.remove_participant",
            json!({}),
        )
        .await
    }
    pub async fn grant_participant(
        &self,
        tx: &mut PgConnection,
        org: Uuid,
        resource: Uuid,
        actor: Uuid,
        target: Uuid,
        remove: bool,
    ) -> AppResult<()> {
        self.require_delegation_in_tx(
            tx,
            actor,
            org,
            resource,
            &[
                "read".into(),
                "comment".into(),
                "edit".into(),
                "create".into(),
            ],
        )
        .await?;
        if remove {
            let roles=sqlx::query_scalar::<_,Vec<String>>("SELECT r.actions FROM authz_grants g JOIN authz_roles r ON r.org_id=g.org_id AND r.id=g.role_id WHERE g.org_id=$1 AND g.resource_id=$2 AND g.subject_type='user' AND g.subject_id=$3 AND g.source='participant'").bind(org).bind(resource).bind(target).fetch_all(&mut *tx).await?;
            for actions in roles {
                self.require_delegation_in_tx(tx, actor, org, resource, &actions)
                    .await?;
            }
            self.remove_participant_in_tx(tx, org, resource, target, actor)
                .await
        } else {
            self.grant_participant_role_in_tx(tx, org, resource, actor, target)
                .await
        }
    }
    pub async fn bootstrap(&self, user: Uuid) -> AppResult<Uuid> {
        self.bootstrap_org(user).await
    }
    pub async fn bootstrap_org(&self, user: Uuid) -> AppResult<Uuid> {
        let mut tx = self.pool.begin().await?;
        let org = self.bootstrap_org_in_tx(&mut tx, user).await?;
        tx.commit().await?;
        Ok(org)
    }
    pub async fn bootstrap_org_in_tx(
        &self,
        conn: &mut PgConnection,
        user: Uuid,
    ) -> AppResult<Uuid> {
        sqlx::query("SELECT pg_advisory_xact_lock(731001)")
            .execute(&mut *conn)
            .await?;
        let org = if let Some(id) =
            sqlx::query_scalar::<_, Uuid>("SELECT id FROM organizations WHERE slug='workspace'")
                .fetch_optional(&mut *conn)
                .await?
        {
            id
        } else {
            let configured = studio_core::env::var("STUDIO_BOOTSTRAP_ORGANIZATION_ID").ok();
            let id = bootstrap_organization_id(None, configured.as_deref())?;
            sqlx::query(
                "INSERT INTO organizations(id,name,slug) VALUES($1,'Workspace','workspace')",
            )
            .bind(id)
            .execute(&mut *conn)
            .await?;
            id
        };
        self.initialize_owned_org(conn, user, org).await?;
        Ok(org)
    }
    pub async fn personal_org_in_tx(&self, conn: &mut PgConnection, user: Uuid) -> AppResult<Uuid> {
        let org = Uuid::new_v4();
        sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Workspace',$2)")
            .bind(org)
            .bind(format!("workspace-{}", org.simple()))
            .execute(&mut *conn)
            .await?;
        self.initialize_owned_org(conn, user, org).await?;
        Ok(org)
    }
    async fn initialize_owned_org(
        &self,
        conn: &mut PgConnection,
        user: Uuid,
        org: Uuid,
    ) -> AppResult<()> {
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2) ON CONFLICT(org_id,user_id) DO NOTHING").bind(org).bind(user).execute(&mut *conn).await?;
        sqlx::query("INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$1,'organization',$2) ON CONFLICT DO NOTHING").bind(org).bind(user).execute(&mut *conn).await?;
        tiers::seed_tier_roles_in_tx(conn, org).await?;
        // The founder is the organization's first Admin.
        self.internal_tier_grant(&mut *conn, org, org, user, ADMIN_TIER, "bootstrap", true)
            .await?;
        Ok(())
    }
    pub async fn accessible_organizations(&self, user: Uuid) -> AppResult<Vec<Value>> {
        let has_project_scope = self.project_scope.is_some();
        let resource_scope_org = self.resource_scope.map(|(org, _)| org);
        let resource_scope_id = self.resource_scope.map(|(_, id)| id);
        let rows = sqlx::query(
            "SELECT o.id, o.name, m.kind, \
                    CASE \
                      WHEN $2::boolean THEN false \
                      WHEN $3::uuid IS NOT NULL AND (o.id <> $3 OR o.id <> $4) THEN false \
                      ELSE authz_permission_valid(o.id, m.user_id, o.id, 'manage_org', false, ARRAY[]::uuid[]) \
                    END AS can_manage_org \
             FROM organizations o \
             JOIN memberships m ON m.org_id = o.id \
             JOIN users u ON u.id = m.user_id \
             WHERE m.user_id = $1 AND m.active AND u.active AND authz_member_valid(o.id, m.user_id) \
             ORDER BY o.name",
        )
        .bind(user)
        .bind(has_project_scope)
        .bind(resource_scope_org)
        .bind(resource_scope_id)
        .fetch_all(&self.pool)
        .await?;
        let mut values = Vec::with_capacity(rows.len());
        for r in rows {
            values.push(json!({
                "id": r.get::<Uuid, _>("id"),
                "name": r.get::<String, _>("name"),
                "membershipKind": r.get::<String, _>("kind"),
                "canManageOrganization": r.get::<bool, _>("can_manage_org"),
            }));
        }
        Ok(values)
    }
    pub async fn accessible_projects(&self, user: Uuid) -> AppResult<Vec<Value>> {
        let project_scope_org = self.project_scope.map(|(org, _)| org);
        let project_scope_id = self.project_scope.map(|(_, id)| id);
        let resource_scope_org = self.resource_scope.map(|(org, _)| org);
        let resource_scope_id = self.resource_scope.map(|(_, id)| id);
        let (approved_org, approved_ids, approved_versions) =
            match self.approved_read_sources.as_ref() {
                Some((org, sources)) => (
                    Some(*org),
                    sources.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
                    sources.iter().map(|(_, v)| *v).collect::<Vec<_>>(),
                ),
                None => (None, Vec::new(), Vec::new()),
            };
        // Batch all project permission checks (`read`, `git_read`, `manage_access`, `git_merge`)
        // in one read-only SQL query using the exact same grant/lineage/archive/guest/scope rules
        // as `evaluate_all`, eliminating the N+1 sequential `self.permissions()` loop.
        // Note: `can_read_git` preserves the pre-existing `authz_permission_valid(..., 'git_read')`
        // semantics; `can_manage_access` and `can_manage_source` enforce `NOT archived` and
        // `within_resource_scope` exactly as `evaluate_all` does.
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET TRANSACTION READ ONLY")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SET LOCAL jit = off").execute(&mut *tx).await?;
        let rows = sqlx::query(&format!(
            "WITH base AS MATERIALIZED ( \
                SELECT p.id, p.org_id, p.name, p.archived_at IS NOT NULL AS archived, \
                       r.version AS resource_version, m.user_id, \
                       ($4::uuid IS NULL OR ( \
                           p.org_id = $4 AND EXISTS ( \
                               WITH RECURSIVE ancestors AS ( \
                                   SELECT r2.id, r2.parent_id, ARRAY[r2.id] AS seen \
                                   FROM resources r2 \
                                   WHERE r2.id = p.id AND r2.org_id = p.org_id \
                                   UNION ALL \
                                   SELECT r3.id, r3.parent_id, a.seen || r3.id \
                                   FROM resources r3 \
                                   JOIN ancestors a ON r3.id = a.parent_id \
                                   WHERE r3.org_id = p.org_id AND NOT r3.id = ANY(a.seen) AND cardinality(a.seen) < 128 \
                               ) \
                               SELECT 1 FROM ancestors WHERE id = $5 \
                           ) \
                       )) AS within_resource_scope, \
                       ($4::uuid IS NOT NULL AND $6::uuid IS NOT NULL AND p.org_id = $6 AND EXISTS ( \
                           SELECT 1 FROM unnest($7::uuid[], $8::bigint[]) s(id, version) \
                           WHERE s.id = p.id AND s.version = r.version \
                       )) AS approved_read, \
                       {} \
                JOIN resources r ON r.id = p.id AND r.org_id = p.org_id AND r.kind = 'project' \
                JOIN memberships m ON m.org_id = p.org_id \
                JOIN users u ON u.id = m.user_id \
                WHERE m.user_id = $1 AND m.active AND u.active \
                  AND m.kind <> 'guest' \
                  AND authz_member_valid(p.org_id, m.user_id) \
                  AND ($2::uuid IS NULL OR (p.org_id = $2 AND p.id = $3)) \
                  AND ($4::uuid IS NULL OR p.org_id = $4) \
            ), scoped AS MATERIALIZED ( \
                SELECT * FROM base WHERE within_resource_scope OR approved_read \
            ), grants AS MATERIALIZED ( \
                SELECT b.id AS project_id, b.org_id, b.archived, b.within_resource_scope, \
                       g.id AS grant_id, g.resource_id, g.effect, g.actions, g.blocked, g.overflow \
                FROM scoped b \
                CROSS JOIN LATERAL authz_scope_grants(b.org_id, b.user_id, b.id) g \
                WHERE g.overflow OR (g.expires_at IS NULL OR g.expires_at > now()) \
            ), candidates AS MATERIALIZED ( \
                SELECT g.project_id, q.action, g.grant_id, g.effect, \
                       CASE WHEN q.action = ANY(g.actions) THEN q.action ELSE 'manage_org' END AS checked \
                FROM grants g \
                CROSS JOIN unnest(ARRAY['read', 'git_read', 'manage_access', 'git_merge']) q(action) \
                WHERE NOT g.overflow \
                  AND (q.action IN ('read', 'git_read') OR (NOT g.archived AND g.within_resource_scope)) \
                  AND (q.action = ANY(g.actions) \
                       OR (authz_org_admin_implies(q.action, false) \
                           AND g.resource_id = g.org_id \
                           AND g.effect = 'allow' \
                           AND 'manage_org' = ANY(g.actions))) \
                  AND (g.effect = 'deny' OR NOT g.blocked) \
            ), valid_grants AS MATERIALIZED ( \
                SELECT grant_id \
                FROM (SELECT DISTINCT ON (grant_id) grant_id, checked FROM candidates ORDER BY grant_id) c \
                WHERE authz_grant_valid(grant_id, checked, ARRAY[]::uuid[]) \
            ), effects AS MATERIALIZED ( \
                SELECT c.project_id, c.action, \
                       bool_or(c.effect = 'allow') AS has_allow, \
                       bool_or(c.effect = 'deny') AS has_deny \
                FROM candidates c \
                JOIN valid_grants v ON v.grant_id = c.grant_id \
                GROUP BY c.project_id, c.action \
            ), overflowed AS MATERIALIZED ( \
                SELECT DISTINCT project_id FROM grants WHERE overflow \
            ) \
            SELECT b.id, b.org_id, b.name, b.archived, \
                   b.backend_tenant_id, b.backend_project_id, \
                   b.stored_tenant_id, b.stored_project_id, \
                   COALESCE(e_git_read.has_allow AND NOT e_git_read.has_deny, false) AS can_read_git, \
                   COALESCE(e_manage_access.has_allow AND NOT e_manage_access.has_deny, false) AS can_manage_access, \
                   COALESCE(e_git_merge.has_allow AND NOT e_git_merge.has_deny, false) AS can_manage_source \
            FROM scoped b \
            JOIN effects e_read ON e_read.project_id = b.id AND e_read.action = 'read' \
                 AND e_read.has_allow AND NOT e_read.has_deny \
            LEFT JOIN effects e_git_read ON e_git_read.project_id = b.id AND e_git_read.action = 'git_read' \
            LEFT JOIN effects e_manage_access ON e_manage_access.project_id = b.id AND e_manage_access.action = 'manage_access' \
            LEFT JOIN effects e_git_merge ON e_git_merge.project_id = b.id AND e_git_merge.action = 'git_merge' \
            WHERE NOT EXISTS (SELECT 1 FROM overflowed o WHERE o.project_id = b.id) \
            ORDER BY b.name \
            LIMIT 500",
            studio_core::project_bindings::SCOPE_COLUMNS
        ))
        .bind(user)
        .bind(project_scope_org)
        .bind(project_scope_id)
        .bind(resource_scope_org)
        .bind(resource_scope_id)
        .bind(approved_org)
        .bind(&approved_ids)
        .bind(&approved_versions)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        // Sign-in never depends on telemetry configuration: an unreadable value only leaves
        // projects without a telemetry scope from the instance.
        let instance = InstanceSignals::configured().unwrap_or_else(|error| {
            tracing::warn!(%error, "Studio could not read this instance's Signals connection");
            None
        });
        let mut values = Vec::with_capacity(rows.len());
        for r in rows {
            let id = r.get::<Uuid, _>("id");
            let org = r.get::<Uuid, _>("org_id");
            let backend_project: Option<String> = r.get("backend_project_id");
            let tenant = r.get("backend_tenant_id");
            let telemetry = InstanceSignals::scope(
                instance.as_ref(),
                org,
                id,
                studio_core::project_bindings::stored(&r),
                tenant,
                backend_project.clone(),
            );
            values.push(json!({
                "id": id,
                "orgId": org,
                "name": r.get::<String, _>("name"),
                "executionConfigured": backend_project.is_some(),
                "backendProjectId": backend_project,
                "telemetryConfigured": telemetry.is_ok(),
                "canReadGit": r.get::<bool, _>("can_read_git"),
                "canManageAccess": r.get::<bool, _>("can_manage_access"),
                "canManageSource": r.get::<bool, _>("can_manage_source"),
                "archived": r.get::<bool, _>("archived"),
            }));
        }
        Ok(values)
    }
}
// The installer may bind the first real user's workspace to a configured runtime.
// An existing workspace is always authoritative and is never renamed or replaced.
fn bootstrap_organization_id(existing: Option<Uuid>, configured: Option<&str>) -> AppResult<Uuid> {
    if let Some(id) = existing {
        return Ok(id);
    }
    match configured {
        Some(value) => value
            .parse::<Uuid>()
            .ok()
            .filter(|id| !id.is_nil())
            .ok_or_else(|| {
                AppError::Unavailable("Bootstrap organization configuration is invalid.".into())
            }),
        None => Ok(Uuid::new_v4()),
    }
}

/// The actions tier `tier` holds on a project (`manage_org` stays at the organization).
fn tier_actions(tier: i16) -> Vec<&'static str> {
    tier_roles()
        .into_iter()
        .find(|(_, number, _)| *number == tier)
        .map(|(_, _, actions)| actions)
        .unwrap_or_default()
        .into_iter()
        .filter(|action| *action != "manage_org")
        .collect()
}
/// The tier an accepted invitation grants at the organization.
const INVITED_MEMBER_TIER: i16 = CONTRIBUTOR_TIER;
/// The tier a thread participant holds on the thread.
const PARTICIPANT_TIER: i16 = CONTRIBUTOR_TIER;

/// The id and actions of the organization's tier role `tier`.
pub(crate) async fn tier_role(
    conn: &mut PgConnection,
    org: Uuid,
    tier: i16,
) -> AppResult<(Uuid, Vec<String>)> {
    sqlx::query_as("SELECT id,actions FROM authz_roles WHERE org_id=$1 AND tier=$2")
        .bind(org)
        .bind(tier)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(|| {
            AppError::Unavailable(
                "This organization has no access tier roles yet. Restart Studio to add them."
                    .into(),
            )
        })
}

#[cfg(test)]
mod audience_smoke;
#[cfg(test)]
mod listing_smoke;
#[cfg(test)]
mod managed_smoke;
#[cfg(test)]
mod members_smoke;
#[cfg(test)]
mod smoke;
#[cfg(test)]
mod tier_smoke;

#[cfg(test)]
mod bootstrap_identity_tests {
    use super::*;
    #[test]
    fn installer_identity_is_only_used_for_a_new_workspace() {
        let existing = Uuid::new_v4();
        let selected = Uuid::new_v4();
        assert_eq!(
            bootstrap_organization_id(Some(existing), Some(&selected.to_string())).unwrap(),
            existing
        );
        assert_eq!(
            bootstrap_organization_id(None, Some(&selected.to_string())).unwrap(),
            selected
        );
        assert!(bootstrap_organization_id(None, Some("invalid")).is_err());
        assert!(bootstrap_organization_id(None, Some(&Uuid::nil().to_string())).is_err());
        assert!(bootstrap_organization_id(Some(existing), Some("invalid")).is_ok());
        assert!(!bootstrap_organization_id(None, None).unwrap().is_nil());
    }
}

#[cfg(test)]
mod effect_evaluator_equivalence_tests {
    //! Exhaustive equivalence oracle comparing [`action_allowed_by_effects`] against the legacy
    //! Casbin `model.conf` enforcer.
    //!
    //! **How cases are picked (exhaustive, not sampled):**
    //! 1. **Built-in roles & profiles × all actions (exhaustive):** every built-in tier role from
    //!    [`tier_roles`] (`Read only`, `Contributor`, `Admin`) plus `None` (empty policies),
    //!    `Guest` (the 6 guest-eligible actions), and `Owner authored` (the 4 owner-authored
    //!    actions), queried against all 14 [`ACTIONS`] plus 4 non-canonical/wildcard strings
    //!    (`"*"`, `"read*"`, `"unknown_action"`, `""`).
    //! 2. **Single-action deny overrides (exhaustive):** for every role/profile above (6) × every
    //!    action in [`ACTIONS`] (14) × both orderings (deny after allow, deny before allow),
    //!    queried against all 18 query actions.
    //! 3. **Role-pair allow/deny combinations (exhaustive):** all 6 × 6 = 36 `(allow_role,
    //!    deny_role)` pairs, queried against all 18 query actions.
    //! 4. **Per-action effect truth table (exhaustive):** for every action in [`ACTIONS`] (14) ×
    //!    every subset of `{"allow", "deny", "unknown", ""}` (2^4 = 16 subsets), queried against
    //!    all 18 query actions.
    //! 5. **Edge cases:** duplicate allow/deny rows, wildcard-like policy strings (`"*"`,
    //!    `"read*"`) confirming exact-string equality (no globbing), and distinct resource scopes
    //!    (organization, business_unit, project, thread, document) for fixed `(actor, org,
    //!    resource)` calls.
    //!
    //! Full end-to-end SQL + policy-engine parity on real PostgreSQL data (including membership
    //! validity, guest/archive/scope filters, `authz_scope_grants`, lineage, and delegation) is
    //! verified exhaustively over a database copy by `examples/authz_parity.rs`.
    use super::*;
    use casbin::{CoreApi, DefaultModel, Enforcer, MemoryAdapter, MgmtApi};

    async fn casbin_oracle_with_model(
        model: &DefaultModel,
        actor: Uuid,
        org: Uuid,
        resource: Uuid,
        effects: &[(String, String)],
        actions: &[&str],
    ) -> Vec<bool> {
        let mut enforcer = Enforcer::new(model.clone(), MemoryAdapter::default())
            .await
            .expect("enforcer builds");
        enforcer.enable_auto_save(false);
        let actor_s = actor.to_string();
        let org_s = org.to_string();
        let resource_s = resource.to_string();
        for (action, effect) in effects {
            enforcer
                .add_policy(vec![
                    actor_s.clone(),
                    org_s.clone(),
                    resource_s.clone(),
                    action.clone(),
                    effect.clone(),
                ])
                .await
                .expect("policy adds");
        }
        let mut results = Vec::with_capacity(actions.len());
        for &action in actions {
            results.push(
                enforcer
                    .enforce((
                        actor_s.clone(),
                        org_s.clone(),
                        resource_s.clone(),
                        action.to_owned(),
                    ))
                    .expect("enforce succeeds"),
            );
        }
        results
    }

    fn role_profiles() -> Vec<(&'static str, Vec<&'static str>)> {
        let mut profiles: Vec<(&'static str, Vec<&'static str>)> = tier_roles()
            .into_iter()
            .map(|(name, _, actions)| (name, actions))
            .collect();
        profiles.push(("None", vec![]));
        profiles.push((
            "Guest",
            vec!["read", "comment", "edit", "create", "review", "approve"],
        ));
        profiles.push(("Owner authored", vec!["read", "comment", "edit", "create"]));
        profiles
    }

    #[tokio::test]
    async fn direct_effect_evaluator_matches_casbin_oracle_exhaustively() {
        let model = DefaultModel::from_str(MODEL).await.expect("model parses");
        let actor = Uuid::new_v4();
        let org = Uuid::new_v4();
        let resource = Uuid::new_v4();

        let mut query_actions: Vec<&str> = ACTIONS.to_vec();
        query_actions.extend(["*", "read*", "unknown_action", ""]);

        let profiles = role_profiles();
        let mut total_checks: usize = 0;

        // 1. Exhaustive: every built-in tier role & profile × all query actions.
        for (role_name, role_actions) in &profiles {
            let effects: Vec<(String, String)> = role_actions
                .iter()
                .map(|&a| (a.to_owned(), "allow".to_owned()))
                .collect();
            let expected =
                casbin_oracle_with_model(&model, actor, org, resource, &effects, &query_actions)
                    .await;
            let actual: Vec<bool> = query_actions
                .iter()
                .map(|&a| action_allowed_by_effects(a, &effects))
                .collect();
            assert_eq!(
                actual, expected,
                "diverged from Casbin oracle on base role `{role_name}`"
            );
            total_checks += query_actions.len();
        }

        // 2. Exhaustive: every role/profile × every single-action deny override (both orderings).
        for (role_name, role_actions) in &profiles {
            for &denied_action in ACTIONS {
                for deny_first in [false, true] {
                    let mut effects: Vec<(String, String)> =
                        Vec::with_capacity(role_actions.len() + 1);
                    if deny_first {
                        effects.push((denied_action.to_owned(), "deny".to_owned()));
                    }
                    for &a in role_actions {
                        effects.push((a.to_owned(), "allow".to_owned()));
                    }
                    if !deny_first {
                        effects.push((denied_action.to_owned(), "deny".to_owned()));
                    }
                    let expected = casbin_oracle_with_model(
                        &model,
                        actor,
                        org,
                        resource,
                        &effects,
                        &query_actions,
                    )
                    .await;
                    let actual: Vec<bool> = query_actions
                        .iter()
                        .map(|&a| action_allowed_by_effects(a, &effects))
                        .collect();
                    assert_eq!(
                        actual, expected,
                        "diverged on role `{role_name}` with deny `{denied_action}` (deny_first={deny_first})"
                    );
                    total_checks += query_actions.len();
                }
            }
        }

        // 3. Exhaustive: all 6 × 6 (allow_role, deny_role) pairs across all query actions.
        for (allow_name, allow_actions) in &profiles {
            for (deny_name, deny_actions) in &profiles {
                let mut effects: Vec<(String, String)> = allow_actions
                    .iter()
                    .map(|&a| (a.to_owned(), "allow".to_owned()))
                    .collect();
                effects.extend(
                    deny_actions
                        .iter()
                        .map(|&a| (a.to_owned(), "deny".to_owned())),
                );
                let expected = casbin_oracle_with_model(
                    &model,
                    actor,
                    org,
                    resource,
                    &effects,
                    &query_actions,
                )
                .await;
                let actual: Vec<bool> = query_actions
                    .iter()
                    .map(|&a| action_allowed_by_effects(a, &effects))
                    .collect();
                assert_eq!(
                    actual, expected,
                    "diverged on allow_role `{allow_name}` + deny_role `{deny_name}`"
                );
                total_checks += query_actions.len();
            }
        }

        // 4. Exhaustive: 2^4 = 16 subsets of {"allow", "deny", "unknown", ""} × all 14 ACTIONS.
        const EFFECT_KINDS: [&str; 4] = ["allow", "deny", "unknown", ""];
        for &target_action in ACTIONS {
            for mask in 0u8..(1u8 << EFFECT_KINDS.len()) {
                let effects: Vec<(String, String)> = EFFECT_KINDS
                    .iter()
                    .enumerate()
                    .filter(|(bit, _)| (mask & (1u8 << bit)) != 0)
                    .map(|(_, &eft)| (target_action.to_owned(), eft.to_owned()))
                    .collect();
                let expected = casbin_oracle_with_model(
                    &model,
                    actor,
                    org,
                    resource,
                    &effects,
                    &query_actions,
                )
                .await;
                let actual: Vec<bool> = query_actions
                    .iter()
                    .map(|&a| action_allowed_by_effects(a, &effects))
                    .collect();
                assert_eq!(
                    actual, expected,
                    "diverged on action `{target_action}` effect subset mask {mask:#06b}"
                );
                total_checks += query_actions.len();
            }
        }

        // 5. Edge cases: duplicate rows, wildcard-like strings (no globbing), and distinct
        //    scoped resource UUIDs (org, project, thread, document).
        let edge_cases: Vec<(&str, Vec<(&str, &str)>)> = vec![
            (
                "duplicate_allows_and_denies",
                vec![
                    ("read", "allow"),
                    ("read", "allow"),
                    ("edit", "deny"),
                    ("edit", "deny"),
                    ("comment", "allow"),
                    ("comment", "deny"),
                    ("comment", "allow"),
                ],
            ),
            (
                "wildcard_like_strings_do_not_glob_match",
                vec![
                    ("*", "allow"),
                    ("read*", "allow"),
                    ("edit", "allow"),
                    ("*", "deny"),
                ],
            ),
            (
                "unknown_and_empty_policy_actions",
                vec![
                    ("", "allow"),
                    ("unknown_action", "allow"),
                    ("read", "allow"),
                ],
            ),
        ];
        for (name, raw_effects) in edge_cases {
            let scoped_resource = Uuid::new_v4();
            let effects: Vec<(String, String)> = raw_effects
                .into_iter()
                .map(|(a, e)| (a.to_owned(), e.to_owned()))
                .collect();
            let expected = casbin_oracle_with_model(
                &model,
                actor,
                org,
                scoped_resource,
                &effects,
                &query_actions,
            )
            .await;
            let actual: Vec<bool> = query_actions
                .iter()
                .map(|&a| action_allowed_by_effects(a, &effects))
                .collect();
            assert_eq!(
                actual, expected,
                "diverged from Casbin oracle on edge case `{name}`"
            );
            total_checks += query_actions.len();
        }

        // 6 base + 168 single-deny + 36 role-pairs + 224 truth-table + 3 edge = 437 cases × 18 queries = 7,866 checks.
        assert_eq!(total_checks, (6 + 6 * 14 * 2 + 6 * 6 + 14 * 16 + 3) * 18);
    }
}
