//! Audience-scoped cross-project discovery (`projects.search`, `projects.read`) and
//! the shared [`AllowedProjects`] primitive.
//!
//! Every cross-project read starts by computing [`AllowedProjects::load`] under the
//! caller's identity and conversation audience, then enters each per-project handler
//! through [`AllowedProjects::state_for`] (which returns a single-project
//! `within_project` [`AppState`]) so raw `across_projects()` authorization is never
//! passed into per-project code.

use super::{ExecutionContext, projects_records, workspace};
use crate::{
    AppState, agent_access,
    error::{AppError, AppResult},
    knowledge_files::{ProjectKnowledgeHit, Storage},
};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    cmp::Ordering,
    collections::{BTreeSet, HashMap, HashSet},
    sync::Arc,
    time::Duration,
};
use uuid::Uuid;

/// Maximum audience size accepted before failing closed, matching `intelligence::knowledge`.
const MAX_AUDIENCE_MEMBERS: usize = 500;
/// Bounded concurrency for per-project BM25 knowledge searches.
const KNOWLEDGE_SEARCH_CONCURRENCY: usize = 4;
/// Per-project timeout for BM25 knowledge graph load/search inside `projects.search`.
const PROJECT_SEARCH_TIMEOUT: Duration = Duration::from_millis(2500);
const DEFAULT_SEARCH_LIMIT: usize = 10;
const MAX_SEARCH_LIMIT: usize = 25;
const MAX_QUERY_LEN: usize = 200;
const STANDINGS: [&str; 4] = ["accepted", "proposed", "historical", "reference"];

/// One active project the conversation's asker and full audience may read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AllowedProject {
    pub(crate) id: Uuid,
    pub(crate) name: String,
    pub(crate) slug: String,
}

/// Verified set of projects a conversation may read across.
///
/// Always enter per-project handlers via [`Self::state_for`] and [`Self::context_for`].
#[derive(Clone, Debug)]
pub(crate) struct AllowedProjects {
    org_id: Uuid,
    home: Option<Uuid>,
    grant_id: Option<Uuid>,
    fallback: bool,
    allowed: Vec<AllowedProject>,
}

/// One row of the session-stable project and repository directory sent in `[HOST CONTEXT]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProjectDirectoryEntry {
    pub(crate) id: Uuid,
    pub(crate) name: String,
    pub(crate) current: bool,
    pub(crate) repositories: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ChatAudienceFlags {
    pub(crate) external: bool,
    pub(crate) fallback: bool,
}

fn effective_external_grant(state: &AppState, ctx: &ExecutionContext) -> AppResult<Option<Uuid>> {
    match (ctx.external_grant_id, state.authz.external_grant_id()) {
        (Some(a), Some(b)) if a != b => Err(AppError::Forbidden),
        (a, b) => Ok(a.or(b)),
    }
}

/// The arguments of a call with a project's name in `projectId` replaced by that project's
/// ID. Chief sees names everywhere and sends one where the ID belongs. Only a project this
/// conversation may read is matched, and only when exactly one has the name.
pub(super) async fn with_project_id(
    state: &AppState,
    ctx: &ExecutionContext,
    mut args: Value,
) -> AppResult<Value> {
    let Some(given) = args.get("projectId").and_then(Value::as_str) else {
        return Ok(args);
    };
    if Uuid::parse_str(given).is_ok() {
        return Ok(args);
    }
    let allowed = AllowedProjects::load(state, ctx).await?;
    let id = allowed.named(given)?;
    args["projectId"] = json!(id);
    Ok(args)
}

impl AllowedProjects {
    /// The one readable project with this name or slug.
    fn named(&self, name: &str) -> AppResult<Uuid> {
        let name = name.trim();
        let mut found = self
            .allowed
            .iter()
            .filter(|p| p.name.eq_ignore_ascii_case(name) || p.slug.eq_ignore_ascii_case(name));
        match (found.next(), found.next()) {
            (Some(project), None) => Ok(project.id),
            (None, _) => Err(AppError::Invalid(
                "`projectId` is not a project ID, and no project this conversation can read has that name. Take the ID from organization_list, or leave `projectId` out.".into(),
            )),
            (Some(_), Some(_)) => Err(AppError::Invalid(
                "Several projects have that name. Send the project's ID as `projectId`; organization_list gives it.".into(),
            )),
        }
    }

    /// Computes the projects allowed for `ctx` under the unified audience rule:
    /// 1. Same organization and `archived_at IS NULL`.
    /// 2. Acting member has `read` on the project.
    /// 3. Every member of `ctx.audience` has `read` on the project (set-based).
    /// 4. Grant coverage: unrestricted for web or a verified chat link; ordinary external
    ///    connections stay limited to their covered projects.
    /// 5. Fallback audience (`chat_ask_audiences.fallback = true`): non-home projects must
    ///    also be readable by every active member of the organization.
    /// 6. External channel (`chat_ask_audiences.external = true`): restricted to projects
    ///    mapped to that channel (or the home project only when unmapped).
    pub(crate) async fn load(state: &AppState, ctx: &ExecutionContext) -> AppResult<Self> {
        let mut conn = state.pool.acquire().await?;
        Self::load_in_conn(&mut conn, state, ctx).await
    }

    /// Computes [`AllowedProjects`] on an already-open PostgreSQL connection or transaction so
    /// callers holding `FOR SHARE` / `FOR UPDATE` locks never acquire a second pool connection.
    pub(crate) async fn load_in_conn(
        conn: &mut sqlx::PgConnection,
        state: &AppState,
        ctx: &ExecutionContext,
    ) -> AppResult<Self> {
        let grant_id = effective_external_grant(state, ctx)?;
        let flags = load_chat_flags_in(&mut *conn, ctx.conversation_id).await?;
        Self::load_inner(
            conn,
            ctx.organization_id,
            ctx.actor_id,
            ctx.project_id,
            ctx.conversation_id,
            grant_id,
            &ctx.audience,
            flags,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn load_inner(
        conn: &mut sqlx::PgConnection,
        org_id: Uuid,
        actor_id: Uuid,
        home: Option<Uuid>,
        conversation_id: Option<Uuid>,
        external_grant_id: Option<Uuid>,
        audience: &[Uuid],
        flags: ChatAudienceFlags,
    ) -> AppResult<Self> {
        let recipients: Vec<Uuid> = std::iter::once(actor_id)
            .chain(audience.iter().copied())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if recipients.len() > MAX_AUDIENCE_MEMBERS {
            return Err(AppError::Forbidden);
        }

        let active_rows: Vec<(Uuid, String, String)> = sqlx::query_as(
            "SELECT id, name, slug FROM projects \
             WHERE org_id = $1 AND archived_at IS NULL \
             ORDER BY name, id",
        )
        .bind(org_id)
        .fetch_all(&mut *conn)
        .await?;
        if active_rows.is_empty() {
            return Ok(Self {
                org_id,
                home,
                grant_id: external_grant_id,
                fallback: flags.fallback,
                allowed: Vec::new(),
            });
        }

        let active_ids: Vec<Uuid> = active_rows.iter().map(|(id, _, _)| *id).collect();
        let permitted_ids: HashSet<Uuid> =
            permitted_by_all_actors(&mut *conn, org_id, &active_ids, &recipients, "read")
                .await?
                .into_iter()
                .collect();

        let mut allowed: Vec<AllowedProject> = active_rows
            .into_iter()
            .filter(|(id, _, _)| permitted_ids.contains(id))
            .map(|(id, name, slug)| AllowedProject { id, name, slug })
            .collect();

        // Rule 4: grant coverage for non-chat external connections.
        if let Some(grant) = external_grant_id {
            let is_chat = match conversation_id {
                Some(conv) => {
                    agent_access::is_verified_chat_link(&mut *conn, conv, grant, actor_id, org_id)
                        .await?
                }
                None => false,
            };
            if !is_chat {
                let covered: HashSet<Uuid> = agent_access::covering(&mut *conn, grant)
                    .await?
                    .into_iter()
                    .map(|p| p.id)
                    .collect();
                allowed.retain(|p| covered.contains(&p.id));
            }
        }

        // Rule 5: in fallback channels (public, oversized, or part-unlinked), non-home projects
        // must be readable by every active member of the organization.
        if flags.fallback {
            let non_home_ids: Vec<Uuid> = allowed
                .iter()
                .map(|p| p.id)
                .filter(|id| Some(*id) != home)
                .collect();
            if !non_home_ids.is_empty() {
                let open_org_ids: HashSet<Uuid> =
                    permitted_by_all_active_members(&mut *conn, org_id, &non_home_ids, "read")
                        .await?
                        .into_iter()
                        .collect();
                allowed.retain(|p| Some(p.id) == home || open_org_ids.contains(&p.id));
            }
        }

        // Rule 6: external (Slack Connect) channels are limited to channel-mapped projects,
        // or the home project only when unmapped.
        if flags.external {
            let mapped = match conversation_id {
                Some(conv) => mapped_projects_for_conversation(&mut *conn, org_id, conv).await?,
                None => Vec::new(),
            };
            if mapped.is_empty() {
                allowed.retain(|p| Some(p.id) == home);
            } else {
                let mapped_set: HashSet<Uuid> = mapped.into_iter().collect();
                allowed.retain(|p| mapped_set.contains(&p.id));
            }
        }

        // Home project first, then by name and id.
        allowed.sort_by(|a, b| {
            let a_home = Some(a.id) == home;
            let b_home = Some(b.id) == home;
            b_home
                .cmp(&a_home)
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.id.cmp(&b.id))
        });

        Ok(Self {
            org_id,
            home,
            grant_id: external_grant_id,
            fallback: flags.fallback,
            allowed,
        })
    }

    /// Adds a project the caller has checked for the asker and everyone who reads the answer.
    pub(crate) async fn admit(&mut self, pool: &sqlx::PgPool, project: Uuid) -> AppResult<bool> {
        let found: Option<(String, String)> = sqlx::query_as(
            "SELECT name, slug FROM projects WHERE id=$1 AND org_id=$2 AND archived_at IS NULL",
        )
        .bind(project)
        .bind(self.org_id)
        .fetch_optional(pool)
        .await?;
        self.allowed
            .extend(found.map(|(name, slug)| AllowedProject {
                id: project,
                name,
                slug,
            }));
        Ok(self.contains(project))
    }

    pub(crate) fn home(&self) -> Option<Uuid> {
        self.home
    }

    pub(crate) fn fallback(&self) -> bool {
        self.fallback
    }

    /// Filters `resource_ids` to those where every member in `recipients` holds `permission`,
    /// and when this conversation runs under a `fallback = true` channel audience, also requires
    /// every active organization member to hold `permission` on any non-home resource.
    pub(crate) async fn filter_permitted(
        &self,
        pool: &sqlx::PgPool,
        recipients: &[Uuid],
        resource_ids: &[Uuid],
        permission: &str,
    ) -> AppResult<HashSet<Uuid>> {
        let mut conn = pool.acquire().await?;
        self.filter_permitted_on(&mut conn, recipients, resource_ids, permission)
            .await
    }

    /// [`filter_permitted`](Self::filter_permitted) over a connection the caller holds.
    async fn filter_permitted_on(
        &self,
        conn: &mut sqlx::PgConnection,
        recipients: &[Uuid],
        resource_ids: &[Uuid],
        permission: &str,
    ) -> AppResult<HashSet<Uuid>> {
        let mut permitted: HashSet<Uuid> = permitted_by_all_actors(
            &mut *conn,
            self.org_id,
            resource_ids,
            recipients,
            permission,
        )
        .await?
        .into_iter()
        .collect();
        if self.fallback {
            let non_home: Vec<Uuid> = permitted
                .iter()
                .copied()
                .filter(|id| Some(*id) != self.home)
                .collect();
            if !non_home.is_empty() {
                let org_wide: HashSet<Uuid> =
                    permitted_by_all_active_members(conn, self.org_id, &non_home, permission)
                        .await?
                        .into_iter()
                        .collect();
                permitted.retain(|id| Some(*id) == self.home || org_wide.contains(id));
            }
        }
        Ok(permitted)
    }

    pub(crate) fn projects(&self) -> &[AllowedProject] {
        &self.allowed
    }

    pub(crate) fn contains(&self, project: Uuid) -> bool {
        self.allowed.iter().any(|p| p.id == project)
    }

    pub(crate) fn get(&self, project: Uuid) -> Option<&AllowedProject> {
        self.allowed.iter().find(|p| p.id == project)
    }

    /// Type-safe per-project state guard: verifies `project ∈ self.allowed` and returns a
    /// single-project `within_project(org, project, grant)` [`AppState`] when an external
    /// grant is active (or `base.clone()` for web requests). Never passes raw
    /// `across_projects()` into per-project handlers.
    pub(crate) fn state_for(&self, base: &AppState, project: Uuid) -> AppResult<AppState> {
        if !self.contains(project) {
            return Err(AppError::NotFound);
        }
        let grant = self.grant_id.or_else(|| base.authz.external_grant_id());
        match grant {
            Some(grant) => Ok(AppState {
                authz: Arc::new(base.authz.within_project(self.org_id, project, grant)),
                ..base.clone()
            }),
            None => Ok(base.clone()),
        }
    }

    /// Returns a cloned [`ExecutionContext`] scoped to `project` after verifying
    /// `project ∈ self.allowed`.
    pub(crate) fn context_for(
        &self,
        ctx: &ExecutionContext,
        project: Uuid,
    ) -> AppResult<ExecutionContext> {
        if !self.contains(project) {
            return Err(AppError::NotFound);
        }
        let mut scoped = ctx.clone();
        scoped.project_id = Some(project);
        scoped.resource_id = Some(project);
        Ok(scoped)
    }
}

pub(crate) async fn load_chat_flags(
    state: &AppState,
    conversation_id: Option<Uuid>,
) -> AppResult<ChatAudienceFlags> {
    load_chat_flags_in(&state.pool, conversation_id).await
}

async fn load_chat_flags_in<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    conversation_id: Option<Uuid>,
) -> AppResult<ChatAudienceFlags> {
    let Some(conv) = conversation_id else {
        return Ok(ChatAudienceFlags::default());
    };
    let row: Option<(bool, bool)> = sqlx::query_as(
        "SELECT a.external, a.fallback \
         FROM agent_conversations c \
         JOIN chat_ask_audiences a \
           ON a.org_id = c.org_id \
          AND a.actor_id = c.creator_id \
          AND a.creation_operation = c.creation_operation \
         WHERE c.id = $1",
    )
    .bind(conv)
    .fetch_optional(executor)
    .await?;
    Ok(match row {
        Some((external, fallback)) => ChatAudienceFlags { external, fallback },
        None => ChatAudienceFlags::default(),
    })
}

async fn mapped_projects_for_conversation(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    conversation_id: Uuid,
) -> AppResult<Vec<Uuid>> {
    let ask: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT install_id, conversation_id FROM chat_asks WHERE invocation_id = $1 LIMIT 1",
    )
    .bind(conversation_id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((install_id, channel_id)) = ask else {
        return Ok(Vec::new());
    };
    crate::chat::project_routing::mapped_projects_for_channel(
        &mut *conn,
        install_id,
        org_id,
        &channel_id,
    )
    .await
}

/// Set-based intersection: returns every id in `resource_ids` for which EVERY actor in
/// `actors` holds `permission`, using `CROSS JOIN LATERAL authz_permitted_resources(...)`.
pub(crate) async fn permitted_by_all_actors<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    org_id: Uuid,
    resource_ids: &[Uuid],
    actors: &[Uuid],
    permission: &str,
) -> AppResult<Vec<Uuid>> {
    if resource_ids.is_empty() || actors.is_empty() {
        return Ok(Vec::new());
    }
    let actors: Vec<Uuid> = actors
        .iter()
        .copied()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let needed = actors.len() as i64;
    Ok(sqlx::query_scalar(
        "WITH permitted AS ( \
            SELECT actor.id AS actor_id, r.id AS resource_id \
            FROM unnest($3::uuid[]) AS actor(id) \
            CROSS JOIN LATERAL authz_permitted_resources($1, actor.id, $2::uuid[], $4) AS r(id) \
         ) \
         SELECT resource_id \
         FROM permitted \
         GROUP BY resource_id \
         HAVING count(DISTINCT actor_id) = $5",
    )
    .bind(org_id)
    .bind(resource_ids)
    .bind(actors)
    .bind(permission)
    .bind(needed)
    .fetch_all(executor)
    .await?)
}

/// Returns every resource in `resource_ids` on which EVERY active member of `org_id` holds
/// `permission` (e.g. `"read"` or `"git_read"`).
pub(crate) async fn permitted_by_all_active_members<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    org_id: Uuid,
    resource_ids: &[Uuid],
    permission: &str,
) -> AppResult<Vec<Uuid>> {
    if resource_ids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(sqlx::query_scalar(
        "WITH active_members AS ( \
            SELECT m.user_id AS id \
            FROM memberships m \
            JOIN users u ON u.id = m.user_id \
            WHERE m.org_id = $1 AND m.active AND u.active \
         ), \
         member_count AS (SELECT count(*)::bigint AS total FROM active_members), \
         permitted AS ( \
            SELECT am.id AS actor_id, r.id AS resource_id \
            FROM active_members am \
            CROSS JOIN LATERAL authz_permitted_resources($1, am.id, $2::uuid[], $3) AS r(id) \
         ) \
         SELECT p.resource_id \
         FROM permitted p \
         CROSS JOIN member_count mc \
         WHERE mc.total > 0 \
         GROUP BY p.resource_id, mc.total \
         HAVING count(DISTINCT p.actor_id) = mc.total",
    )
    .bind(org_id)
    .bind(resource_ids)
    .bind(permission)
    .fetch_all(executor)
    .await?)
}

/// Builds the audience-scoped project -> repository directory for `host_context::stable`.
///
/// Explicitly loads `chat_ask_audiences` (`audience`, `external`, `fallback`) for the
/// conversation so shared Slack channels never leak a speaker's private projects or
/// repositories, and checks `git_read` across `allowed_projects × recipients` in a single
/// set-based SQL query.
pub(crate) async fn directory_for_conversation(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    actor_id: Uuid,
    home_project_id: Option<Uuid>,
    conversation_id: Uuid,
    external_grant_id: Option<Uuid>,
) -> AppResult<Vec<ProjectDirectoryEntry>> {
    let chat_row: Option<(Vec<Uuid>, bool, bool)> = sqlx::query_as(
        "SELECT a.audience, a.external, a.fallback \
         FROM agent_conversations c \
         JOIN chat_ask_audiences a \
           ON a.org_id = c.org_id \
          AND a.actor_id = c.creator_id \
          AND a.creation_operation = c.creation_operation \
         WHERE c.id = $1",
    )
    .bind(conversation_id)
    .fetch_optional(&mut *conn)
    .await?;

    let (audience, flags) = match chat_row {
        Some((aud, external, fallback)) => (aud, ChatAudienceFlags { external, fallback }),
        None => (Vec::new(), ChatAudienceFlags::default()),
    };

    let allowed = AllowedProjects::load_inner(
        &mut *conn,
        org_id,
        actor_id,
        home_project_id,
        Some(conversation_id),
        external_grant_id,
        &audience,
        flags,
    )
    .await?;
    if allowed.projects().is_empty() {
        return Ok(Vec::new());
    }

    let project_ids: Vec<Uuid> = allowed.projects().iter().map(|p| p.id).collect();
    let tenant = studio_core::env::var("STUDIO_SANDBOX_ACCESS_TENANT").unwrap_or_default();

    // Load connected repositories for every allowed project in one query, mirroring
    // `source::project_sources_in` precedence (selected Our Git repos first, else GitHub
    // `project_repositories`).
    let repo_rows: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
        "WITH allowed_projects AS ( \
            SELECT id FROM projects WHERE id = ANY($1::uuid[]) AND org_id = $2 AND archived_at IS NULL \
         ), selected_our_git AS ( \
            SELECT r.project_id, \
                   COALESCE(r.access_project_id, r.project_id) AS access_project_id, \
                   r.full_name, \
                   r.created_at AS linked_at \
            FROM our_git_repositories r \
            JOIN allowed_projects ap ON ap.id = r.project_id \
            JOIN provider_connections pc ON pc.id = r.id \
            JOIN projects access_p ON access_p.id = COALESCE(r.access_project_id, r.project_id) AND access_p.org_id = $2 \
            WHERE r.selected \
              AND pc.state = 'active' \
              AND pc.org_id = $2 \
              AND pc.library_id = 'our-git' \
              AND pc.tenant_id = $3 \
         ), has_our_git AS ( \
            SELECT DISTINCT project_id FROM selected_our_git \
         ) \
         SELECT project_id, access_project_id, full_name \
         FROM ( \
            SELECT project_id, access_project_id, full_name, linked_at FROM selected_our_git \
            UNION ALL \
            SELECT pr.project_id, pr.project_id AS access_project_id, pr.full_name, pr.added_at AS linked_at \
            FROM project_repositories pr \
            JOIN allowed_projects ap ON ap.id = pr.project_id \
            WHERE pr.org_id = $2 \
              AND pr.project_id NOT IN (SELECT project_id FROM has_our_git) \
         ) combined \
         ORDER BY linked_at, full_name",
    )
    .bind(&project_ids)
    .bind(org_id)
    .bind(&tenant)
    .fetch_all(&mut *conn)
    .await?;

    let recipients: Vec<Uuid> = std::iter::once(actor_id)
        .chain(audience.iter().copied())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let access_project_ids: Vec<Uuid> = repo_rows
        .iter()
        .map(|(_, access_pid, _)| *access_pid)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let git_readable = allowed
        .filter_permitted_on(conn, &recipients, &access_project_ids, "git_read")
        .await?;

    let mut repos_by_project: HashMap<Uuid, Vec<String>> = HashMap::new();
    for (project_id, access_project_id, full_name) in repo_rows {
        if git_readable.contains(&access_project_id) {
            let entry = repos_by_project.entry(project_id).or_default();
            if !entry.contains(&full_name) {
                entry.push(full_name);
            }
        }
    }

    Ok(allowed
        .projects()
        .iter()
        .map(|p| ProjectDirectoryEntry {
            id: p.id,
            name: p.name.clone(),
            current: Some(p.id) == home_project_id,
            repositories: repos_by_project.remove(&p.id).unwrap_or_default(),
        })
        .collect())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SearchInput {
    #[serde(default)]
    query: String,
    /// Only threads and changes changed at or after this time (`YYYY-MM-DD` or RFC 3339).
    #[serde(default)]
    since: Option<String>,
    #[serde(default)]
    kinds: Option<Vec<String>>,
    #[serde(default)]
    types: Vec<String>,
    standing: Option<String>,
    #[serde(default)]
    project_ids: Option<Vec<Uuid>>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReadInput {
    /// Omitted for a knowledge document, it is looked for in every allowed project.
    #[serde(default)]
    project_id: Option<Uuid>,
    kind: String,
    #[serde(default)]
    id: Option<Uuid>,
    /// A knowledge document's path, in place of its id.
    #[serde(default)]
    path: Option<String>,
}

/// The one knowledge document a read names.
#[derive(Clone, Copy)]
pub(super) enum DocumentKey<'a> {
    Id(Uuid),
    Path(&'a str),
}

pub(super) async fn execute(
    state: &AppState,
    ctx: &ExecutionContext,
    capability: &str,
    args: Value,
) -> AppResult<Value> {
    match capability {
        "projects.search" => search(state, ctx, args).await,
        "projects.read" => read(state, ctx, args).await,
        _ => Err(AppError::Invalid("Unknown projects capability.".into())),
    }
}

async fn search(state: &AppState, ctx: &ExecutionContext, args: Value) -> AppResult<Value> {
    let storage = Storage::configured()?;
    search_with_storage(state, ctx, args, &storage, PROJECT_SEARCH_TIMEOUT).await
}

pub(crate) async fn search_with_storage(
    state: &AppState,
    ctx: &ExecutionContext,
    args: Value,
    storage: &Storage,
    per_project_timeout: Duration,
) -> AppResult<Value> {
    let input: SearchInput = serde_json::from_value(args).map_err(|_| {
        AppError::Invalid(
            "Provide query (1-200 characters) and optional since, kinds, types, standing, projectIds, limit (1-25)."
                .into(),
        )
    })?;
    let query = input.query.trim();
    let since = input.since.as_deref().map(parse_since).transpose()?;
    if query.is_empty() && since.is_none() {
        return Err(AppError::InvalidCode {
            code: "search_query_missing",
            message: "Nothing was searched: this call has no `query`. The same call fails again. Send `query` with the topic words first, for example {\"query\":\"slack notifications\"}, then any filters. To list recent threads and changes without words, send `since` with a date.".into(),
        });
    }
    if query.len() > MAX_QUERY_LEN {
        return Err(AppError::InvalidCode {
            code: "search_query_too_long",
            message: format!(
                "Nothing was searched: `query` is longer than {MAX_QUERY_LEN} characters. Send only the topic words."
            ),
        });
    }
    if input
        .standing
        .as_deref()
        .is_some_and(|s| !STANDINGS.contains(&s))
    {
        return Err(AppError::Invalid(
            "Standing must be accepted, proposed, historical, or reference.".into(),
        ));
    }
    let kinds: BTreeSet<&str> = match input.kinds.as_ref() {
        Some(list) if !list.is_empty() => {
            let mut set = BTreeSet::new();
            for kind in list {
                match kind.as_str() {
                    "knowledge" | "thread" | "change" => {
                        set.insert(kind.as_str());
                    }
                    _ => {
                        return Err(AppError::Invalid(
                            "Kinds must be a subset of knowledge, thread, and change.".into(),
                        ));
                    }
                }
            }
            set
        }
        _ => BTreeSet::from(["knowledge", "thread", "change"]),
    };
    let limit = input
        .limit
        .unwrap_or(DEFAULT_SEARCH_LIMIT)
        .clamp(1, MAX_SEARCH_LIMIT);

    let allowed = AllowedProjects::load(state, ctx).await?;
    let target_projects: Vec<AllowedProject> = match input.project_ids.as_ref() {
        Some(filter) => {
            let filter_set: HashSet<Uuid> = filter.iter().copied().collect();
            allowed
                .projects()
                .iter()
                .filter(|p| filter_set.contains(&p.id))
                .cloned()
                .collect()
        }
        None => allowed.projects().to_vec(),
    };
    let searched = target_projects.len();
    // The same words whether a project does not exist or may not be read, so the answer tells
    // nobody which. Without them an empty list read as "this project has nothing".
    let not_searched: BTreeSet<Uuid> = input
        .project_ids
        .iter()
        .flatten()
        .copied()
        .filter(|id| !allowed.contains(*id))
        .collect();
    let with_not_searched = |mut found: Value| {
        if !not_searched.is_empty() {
            found["notSearched"] = json!({
                "projectIds": not_searched,
                "note": "No project was found with these IDs, or this conversation cannot read it. Take project IDs from the host context, or leave projectIds out to search every project.",
            });
        }
        found
    };
    if target_projects.is_empty() {
        return Ok(with_not_searched(json!({
            "results": [],
            "searched": 0,
            "truncated": false,
        })));
    }

    let project_map: HashMap<Uuid, &AllowedProject> =
        target_projects.iter().map(|p| (p.id, p)).collect();
    let home = allowed.home();
    let origin = state.config.origin();
    let mut truncated = false;
    let mut knowledge_results: Vec<Value> = Vec::new();
    let mut thread_results: Vec<Value> = Vec::new();
    let mut change_results: Vec<Value> = Vec::new();

    let records = projects_records::RecordQuery::new(query, since)?;

    // 1. Knowledge fan-out (bounded concurrency 4, per-project timeout, partial-failure tolerant).
    // Knowledge is found by words only, so a search by time alone skips it.
    if kinds.contains("knowledge") && !query.is_empty() {
        let (knowledge_hits, knowledge_truncated) = search_knowledge_projects(
            state,
            ctx,
            &allowed,
            &target_projects,
            query,
            input.standing.as_deref(),
            &input.types,
            limit,
            storage,
            per_project_timeout,
        )
        .await;
        if knowledge_truncated {
            truncated = true;
        }
        let merged = merge_knowledge_hits(knowledge_hits, home, limit);
        if merged.truncated {
            truncated = true;
        }
        for (proj_id, hit) in merged.hits {
            let Some(proj) = project_map.get(&proj_id) else {
                continue;
            };
            let studio_url =
                crate::system_mcp::links::document(origin, proj.id, &hit.id.to_string());
            knowledge_results.push(json!({
                "kind": "knowledge",
                "id": hit.id,
                "title": hit.title,
                "snippet": hit.snippet,
                "label": format!("[{}]", proj.name),
                "project": { "id": proj.id, "name": proj.name },
                "studioUrl": studio_url,
                "type": hit.doc_type,
                "standing": hit.standing,
                "path": hit.path,
                "revision": hit.revision,
                "rationale": hit.rationale,
            }));
        }
    }

    // 2. Threads (single SQL query with `r.project_id = ANY($5)` + per-project & audience checks).
    if kinds.contains("thread") {
        let (thread_hits, thread_truncated) = projects_records::search_threads(
            state,
            ctx,
            &allowed,
            &target_projects,
            &records,
            limit,
        )
        .await?;
        if thread_truncated {
            truncated = true;
        }
        for hit in thread_hits {
            let Some(proj) = project_map.get(&hit.project_id) else {
                continue;
            };
            let studio_url = crate::system_mcp::links::thread(origin, &hit.id.to_string());
            thread_results.push(json!({
                "kind": "thread",
                "id": hit.id,
                "title": hit.title,
                "snippet": hit.snippet,
                "label": format!("[{}]", proj.name),
                "project": { "id": proj.id, "name": proj.name },
                "studioUrl": studio_url,
                "updatedAt": hit.updated_at,
            }));
        }
    }

    // 3. Changes (single SQL query with `s.project_id = ANY($5)` + thread & git_read checks).
    if kinds.contains("change") {
        let (change_hits, change_truncated) = projects_records::search_changes(
            state,
            ctx,
            &allowed,
            &target_projects,
            &records,
            limit,
        )
        .await?;
        if change_truncated {
            truncated = true;
        }
        for hit in change_hits {
            let Some(proj) = project_map.get(&hit.project_id) else {
                continue;
            };
            let studio_url = crate::system_mcp::links::change(origin, proj.id, &hit.id.to_string());
            change_results.push(json!({
                "kind": "change",
                "id": hit.id,
                "title": hit.title,
                "snippet": hit.snippet,
                "label": format!("[{}]", proj.name),
                "project": { "id": proj.id, "name": proj.name },
                "studioUrl": studio_url,
                "threadId": hit.thread_id,
                "state": hit.state,
                "sourceBranch": hit.source_branch,
                "createdAt": hit.created_at,
                "updatedAt": hit.updated_at,
                "mergedAt": hit.merged_at,
            }));
        }
    }

    // Each requested kind keeps its share of `limit`, so threads that match a broad word never
    // crowd out the changes that say what merged and when.
    let (results, left_out) = projects_records::share_limit(
        vec![knowledge_results, thread_results, change_results],
        limit,
    );
    if left_out {
        truncated = true;
    }

    // Deliberately omit any top-level `projects` list: `sources::capture` would record every
    // listed project as a cited source even when it had no hits.
    Ok(with_not_searched(json!({
        "results": results,
        "searched": searched,
        "truncated": truncated,
    })))
}

type ProjectHitEntry = (Uuid, String, ProjectKnowledgeHit);

#[allow(clippy::too_many_arguments)]
async fn search_knowledge_projects(
    state: &AppState,
    ctx: &ExecutionContext,
    allowed: &AllowedProjects,
    target_projects: &[AllowedProject],
    query: &str,
    standing: Option<&str>,
    types: &[String],
    limit: usize,
    storage: &Storage,
    per_project_timeout: Duration,
) -> (Vec<ProjectHitEntry>, bool) {
    let outcomes: Vec<Result<Vec<ProjectHitEntry>, ()>> =
        futures::stream::iter(target_projects.iter().cloned())
            .map(|proj| async move {
                let Ok(proj_state) = allowed.state_for(state, proj.id) else {
                    return Ok(Vec::new());
                };
                let Ok(proj_ctx) = allowed.context_for(ctx, proj.id) else {
                    return Ok(Vec::new());
                };
                let run = crate::knowledge_files::search_project_native_with_storage(
                    &proj_state,
                    &proj_ctx,
                    proj.id,
                    query,
                    standing,
                    types,
                    limit,
                    storage,
                );
                match tokio::time::timeout(per_project_timeout, run).await {
                    Ok(Ok(hits)) => Ok(hits
                        .into_iter()
                        .map(|h| (proj.id, proj.name.clone(), h))
                        .collect()),
                    Ok(Err(error)) => {
                        tracing::warn!(
                            project = %proj.id,
                            %error,
                            "projects.search knowledge project failed; omitting project"
                        );
                        Err(())
                    }
                    Err(_) => {
                        tracing::warn!(
                            project = %proj.id,
                            timeout_ms = per_project_timeout.as_millis() as u64,
                            "projects.search knowledge project timed out; omitting project"
                        );
                        Err(())
                    }
                }
            })
            .buffer_unordered(KNOWLEDGE_SEARCH_CONCURRENCY)
            .collect()
            .await;

    let mut all_hits = Vec::new();
    let mut partial_failure = false;
    for outcome in outcomes {
        match outcome {
            Ok(hits) => all_hits.extend(hits),
            Err(()) => partial_failure = true,
        }
    }
    (all_hits, partial_failure)
}

struct MergedKnowledgeHits {
    hits: Vec<(Uuid, ProjectKnowledgeHit)>,
    truncated: bool,
}

/// Merges BM25 hits across projects by per-project rank rather than raw BM25 score (which is
/// per-corpus and not comparable across projects): `(rank_within_project, project != home, -score)`.
fn merge_knowledge_hits(
    mut hits: Vec<(Uuid, String, ProjectKnowledgeHit)>,
    home: Option<Uuid>,
    limit: usize,
) -> MergedKnowledgeHits {
    hits.sort_by(|(a_pid, a_name, a), (b_pid, b_name, b)| {
        let a_not_home = Some(*a_pid) != home;
        let b_not_home = Some(*b_pid) != home;
        a.rank
            .cmp(&b.rank)
            .then_with(|| a_not_home.cmp(&b_not_home))
            .then_with(|| b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal))
            .then_with(|| a_name.cmp(b_name))
            .then_with(|| a.id.cmp(&b.id))
    });
    let truncated = hits.len() > limit;
    hits.truncate(limit);
    MergedKnowledgeHits {
        hits: hits.into_iter().map(|(pid, _, hit)| (pid, hit)).collect(),
        truncated,
    }
}

async fn read(state: &AppState, ctx: &ExecutionContext, args: Value) -> AppResult<Value> {
    let storage = Storage::configured()?;
    read_with_storage(state, ctx, args, &storage).await
}

pub(crate) async fn read_with_storage(
    state: &AppState,
    ctx: &ExecutionContext,
    args: Value,
    storage: &Storage,
) -> AppResult<Value> {
    let input: ReadInput = serde_json::from_value(args).map_err(|_| {
        AppError::Invalid(
            "Provide projectId, kind (knowledge or thread), and id. For knowledge, path may replace id, and projectId may be omitted to look in every project this conversation can read."
                .into(),
        )
    })?;
    let allowed = AllowedProjects::load(state, ctx).await?;
    if input.kind == "knowledge" {
        let key = match (input.id, input.path.as_deref()) {
            (Some(id), None) => DocumentKey::Id(id),
            (None, Some(path)) => DocumentKey::Path(path),
            _ => {
                return Err(AppError::Invalid(
                    "Provide exactly one of id or path.".into(),
                ));
            }
        };
        return match input.project_id {
            // No-oracle rule: a disallowed projectId returns the exact same `NotFound` as a
            // nonexistent id.
            Some(project) => {
                let proj = allowed.get(project).ok_or(AppError::NotFound)?;
                read_document(state, ctx, &allowed, proj, key, storage).await
            }
            None => find_document(state, ctx, &allowed, key, storage, PROJECT_SEARCH_TIMEOUT).await,
        };
    }
    let (Some(project), Some(id)) = (input.project_id, input.id) else {
        return Err(AppError::Invalid("Provide projectId and id.".into()));
    };
    let proj = allowed.get(project).ok_or(AppError::NotFound)?;
    let proj_state = allowed.state_for(state, proj.id)?;
    let proj_ctx = allowed.context_for(ctx, proj.id)?;

    match input.kind.as_str() {
        "thread" => {
            // Verify the thread belongs to the requested project in this organization before
            // projecting it (web requests have no `within_project` authz fence).
            let in_project: bool = sqlx::query_scalar(
                "SELECT EXISTS( \
                    SELECT 1 FROM resources \
                    WHERE id = $1 AND org_id = $2 AND project_id = $3 AND kind = 'thread' \
                 )",
            )
            .bind(id)
            .bind(ctx.organization_id)
            .bind(proj.id)
            .fetch_one(&state.pool)
            .await?;
            if !in_project {
                return Err(AppError::NotFound);
            }
            let mut thread = workspace::projected_thread(&proj_state, &proj_ctx, id)
                .await
                .map_err(|err| match err {
                    AppError::Forbidden => AppError::NotFound,
                    other => other,
                })?;
            thread["project"] = json!({ "id": proj.id, "name": proj.name });
            thread["label"] = json!(format!("[{}]", proj.name));
            Ok(thread)
        }
        _ => Err(AppError::Invalid(
            "Kind must be knowledge or thread.".into(),
        )),
    }
}

/// One knowledge document of an allowed project, under that project's own state and context.
/// A document the readers may not see answers like one that does not exist.
async fn read_document(
    state: &AppState,
    ctx: &ExecutionContext,
    allowed: &AllowedProjects,
    proj: &AllowedProject,
    key: DocumentKey<'_>,
    storage: &Storage,
) -> AppResult<Value> {
    let proj_state = allowed.state_for(state, proj.id)?;
    let proj_ctx = allowed.context_for(ctx, proj.id)?;
    let args = match key {
        DocumentKey::Id(id) => json!({ "id": id }),
        DocumentKey::Path(path) => json!({ "path": path }),
    };
    let mut doc = crate::knowledge_files::get_project_document_native_with_storage(
        &proj_state,
        &proj_ctx,
        proj.id,
        &args,
        storage,
    )
    .await
    .map_err(|err| match err {
        AppError::Forbidden => AppError::NotFound,
        other => other,
    })?;
    doc["project"] = json!({ "id": proj.id, "name": proj.name });
    doc["label"] = json!(format!("[{}]", proj.name));
    if let Some(id) = doc["document"]["id"].as_str() {
        doc["studioUrl"] = json!(crate::system_mcp::links::document(
            state.config.origin(),
            proj.id,
            id
        ));
    }
    Ok(doc)
}

/// The document in whichever allowed project holds it. A path can be in several: the home
/// project's document is then the one meant, else the first project by name answers and
/// `otherMatches` names the rest, so a reader never takes one for the only one. Each project
/// has `per_project_timeout`. One that cannot be read right now is an error only when no other
/// project has the document.
pub(super) async fn find_document(
    state: &AppState,
    ctx: &ExecutionContext,
    allowed: &AllowedProjects,
    key: DocumentKey<'_>,
    storage: &Storage,
    per_project_timeout: Duration,
) -> AppResult<Value> {
    // Boxed so the stream's type names no borrowed closure, which would not be `Send`.
    let reads: Vec<futures::future::BoxFuture<'_, (usize, AppResult<Value>)>> = allowed
        .projects()
        .iter()
        .enumerate()
        .map(|(position, proj)| {
            Box::pin(async move {
                let read = read_document(state, ctx, allowed, proj, key, storage);
                let outcome = tokio::time::timeout(per_project_timeout, read)
                    .await
                    .unwrap_or_else(|_| {
                        tracing::warn!(
                            project = %proj.id,
                            timeout_ms = per_project_timeout.as_millis() as u64,
                            "projects.read project timed out"
                        );
                        Err(AppError::Unavailable(format!(
                            "The knowledge of the project {} did not answer in time. Try again.",
                            proj.name
                        )))
                    });
                (position, outcome)
            }) as futures::future::BoxFuture<'_, (usize, AppResult<Value>)>
        })
        .collect();
    let mut reads = futures::stream::iter(reads).buffer_unordered(KNOWLEDGE_SEARCH_CONCURRENCY);
    let mut found: Vec<(usize, Value)> = Vec::new();
    let mut failed = None;
    while let Some((position, outcome)) = reads.next().await {
        match outcome {
            Ok(document) => {
                let settled = matches!(key, DocumentKey::Id(_))
                    || allowed.projects().get(position).map(|proj| proj.id) == allowed.home();
                if settled {
                    return Ok(document);
                }
                found.push((position, document));
            }
            Err(AppError::NotFound) => {}
            Err(error) => failed = failed.or(Some(error)),
        }
    }
    found.sort_by_key(|(position, _)| *position);
    let mut found = found.into_iter().map(|(_, document)| document);
    let Some(mut document) = found.next() else {
        return Err(failed.unwrap_or(AppError::NotFound));
    };
    let others: Vec<Value> = found
        .map(|other| {
            json!({
                "id": other["document"]["id"],
                "path": other["document"]["path"],
                "project": other["project"],
                "studioUrl": other["studioUrl"],
            })
        })
        .collect();
    if !others.is_empty() {
        document["otherMatches"] = json!(others);
    }
    Ok(document)
}

/// How far ahead of UTC the earliest time zone runs (UTC+14), so a calendar day starts there first.
const EARLIEST_DAY_START_HOURS: i64 = 14;

/// A `since` bound: a calendar day (`YYYY-MM-DD`) or an RFC 3339 time. A day counts from when it
/// begins anywhere, because the asker's day is not UTC's: "since 10 Dec" keeps work from the
/// evening of 9 Dec in UTC.
fn parse_since(value: &str) -> AppResult<chrono::DateTime<chrono::Utc>> {
    let value = value.trim();
    if let Ok(day) = chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d") {
        return Ok(day.and_time(chrono::NaiveTime::MIN).and_utc()
            - chrono::Duration::hours(EARLIEST_DAY_START_HOURS));
    }
    chrono::DateTime::parse_from_rfc3339(value)
        .map(|time| time.with_timezone(&chrono::Utc))
        .map_err(|_| {
            AppError::Invalid("Give since as a date (2026-12-09) or an RFC 3339 time.".into())
        })
}

pub(super) fn truncate_snippet(text: &str, max_chars: usize) -> String {
    let compact: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.chars().count() <= max_chars {
        compact
    } else {
        let mut out: String = compact.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(id: Uuid, rank: usize, score: f64) -> ProjectKnowledgeHit {
        ProjectKnowledgeHit {
            id,
            title: format!("Doc {rank}"),
            doc_type: "decision".into(),
            standing: "accepted".into(),
            path: format!("decisions/doc-{rank}.md"),
            snippet: "snippet".into(),
            rationale: None,
            score,
            rank,
            revision: Uuid::nil(),
        }
    }

    #[test]
    fn a_project_name_stands_for_its_id_only_when_one_readable_project_has_it() {
        let project = |name: &str, slug: &str| AllowedProject {
            id: Uuid::new_v4(),
            name: name.into(),
            slug: slug.into(),
        };
        let allowed = AllowedProjects {
            org_id: Uuid::new_v4(),
            home: None,
            grant_id: None,
            fallback: false,
            allowed: vec![
                project("Platform", "platform"),
                project("System", "system"),
                project("Docs", "docs"),
                project("docs", "docs-2"),
            ],
        };
        assert_eq!(allowed.named(" platform ").unwrap(), allowed.allowed[0].id);
        assert_eq!(allowed.named("System").unwrap(), allowed.allowed[1].id);
        assert!(allowed.named("Docs").is_err());
        let hidden = allowed.named("Finance").unwrap_err().to_string();
        assert!(hidden.contains("organization_list"), "{hidden}");
    }

    #[test]
    fn a_day_bound_starts_where_that_day_starts_first() {
        // Late on 9 Dec in UTC is already 10 Dec east of UTC, so "since 10 Dec" keeps it.
        let since = parse_since("2026-12-10").unwrap();
        let merged = chrono::DateTime::parse_from_rfc3339("2026-12-09T22:37:00Z").unwrap();
        assert!(merged >= since);
        let day_before = chrono::DateTime::parse_from_rfc3339("2026-12-09T09:59:00Z").unwrap();
        assert!(day_before < since);
        // An exact time is taken as given.
        let exact = parse_since("2026-12-10T00:00:00Z").unwrap();
        assert_eq!(exact.to_rfc3339(), "2026-12-10T00:00:00+00:00");
    }

    #[test]
    fn merge_knowledge_hits_interleaves_by_rank_and_home_wins_ties() {
        let home = Uuid::new_v4();
        let other = Uuid::new_v4();
        let h0 = Uuid::new_v4();
        let h1 = Uuid::new_v4();
        let o0 = Uuid::new_v4();
        let o1 = Uuid::new_v4();

        // `other` has much higher raw BM25 scores, but merge must order by per-project rank
        // and let `home` win ties at the same rank.
        let merged = merge_knowledge_hits(
            vec![
                (other, "Alpha".into(), hit(o0, 0, 99.0)),
                (other, "Alpha".into(), hit(o1, 1, 88.0)),
                (home, "Zeta".into(), hit(h0, 0, 1.5)),
                (home, "Zeta".into(), hit(h1, 1, 1.0)),
            ],
            Some(home),
            10,
        );

        assert!(!merged.truncated);
        let ids: Vec<Uuid> = merged.hits.iter().map(|(_, h)| h.id).collect();
        assert_eq!(ids, vec![h0, o0, h1, o1]);
    }

    #[test]
    fn merge_knowledge_hits_truncates_and_marks_truncated() {
        let home = Uuid::new_v4();
        let merged = merge_knowledge_hits(
            vec![
                (home, "Home".into(), hit(Uuid::new_v4(), 0, 2.0)),
                (home, "Home".into(), hit(Uuid::new_v4(), 1, 1.0)),
                (home, "Home".into(), hit(Uuid::new_v4(), 2, 0.5)),
            ],
            Some(home),
            2,
        );
        assert!(merged.truncated);
        assert_eq!(merged.hits.len(), 2);
    }
}
