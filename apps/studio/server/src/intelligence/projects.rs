//! Audience-scoped cross-project discovery (`projects.search`, `projects.read`) and
//! the shared [`AllowedProjects`] primitive.
//!
//! Every cross-project read starts by computing [`AllowedProjects::load`] under the
//! caller's identity and conversation audience, then enters each per-project handler
//! through [`AllowedProjects::state_for`] (which returns a single-project
//! `within_project` [`AppState`]) so raw `across_projects()` authorization is never
//! passed into per-project code.

use super::{ExecutionContext, workspace};
use crate::{
    AppState, agent_access,
    error::{AppError, AppResult},
    knowledge_files::{ProjectKnowledgeHit, Storage},
};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use std::{
    cmp::{Ordering, Reverse},
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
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

impl AllowedProjects {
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
        let permitted_ids: HashSet<Uuid> = permitted_by_all_actors(
            &mut *conn,
            org_id,
            &active_ids,
            &recipients,
            "read",
        )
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
        let mut permitted: HashSet<Uuid> =
            permitted_by_all_actors(pool, self.org_id, resource_ids, recipients, permission)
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
                    permitted_by_all_active_members(pool, self.org_id, &non_home, permission)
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
    state: &AppState,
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
    .fetch_optional(&state.pool)
    .await?;

    let (audience, flags) = match chat_row {
        Some((aud, external, fallback)) => (aud, ChatAudienceFlags { external, fallback }),
        None => (Vec::new(), ChatAudienceFlags::default()),
    };

    let allowed = {
        let mut conn = state.pool.acquire().await?;
        AllowedProjects::load_inner(
            &mut conn,
            org_id,
            actor_id,
            home_project_id,
            Some(conversation_id),
            external_grant_id,
            &audience,
            flags,
        )
        .await?
    };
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
    .fetch_all(&state.pool)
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
        .filter_permitted(&state.pool, &recipients, &access_project_ids, "git_read")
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
    query: String,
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
    project_id: Uuid,
    kind: String,
    id: Uuid,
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
            "Provide query (1-200 characters) and optional kinds, types, standing, projectIds, limit (1-25)."
                .into(),
        )
    })?;
    let query = input.query.trim();
    if query.is_empty() || query.len() > MAX_QUERY_LEN {
        return Err(AppError::Invalid(format!(
            "Provide a search query between 1 and {MAX_QUERY_LEN} characters."
        )));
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
    if target_projects.is_empty() {
        return Ok(json!({
            "results": [],
            "searched": 0,
            "truncated": false,
        }));
    }

    let project_map: HashMap<Uuid, &AllowedProject> =
        target_projects.iter().map(|p| (p.id, p)).collect();
    let home = allowed.home();
    let origin = state.config.origin();
    let mut truncated = false;
    let mut results: Vec<Value> = Vec::new();

    // 1. Knowledge fan-out (bounded concurrency 4, per-project timeout, partial-failure tolerant).
    if kinds.contains("knowledge") {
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
            results.push(json!({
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
        let (thread_hits, thread_truncated) =
            search_threads(state, ctx, &allowed, &target_projects, query, limit).await?;
        if thread_truncated {
            truncated = true;
        }
        for hit in thread_hits {
            let Some(proj) = project_map.get(&hit.project_id) else {
                continue;
            };
            let studio_url = crate::system_mcp::links::thread(origin, &hit.id.to_string());
            results.push(json!({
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
        let (change_hits, change_truncated) =
            search_changes(state, ctx, &allowed, &target_projects, query, limit).await?;
        if change_truncated {
            truncated = true;
        }
        for hit in change_hits {
            let Some(proj) = project_map.get(&hit.project_id) else {
                continue;
            };
            let studio_url =
                crate::system_mcp::links::change(origin, proj.id, &hit.id.to_string());
            results.push(json!({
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
                "updatedAt": hit.updated_at,
            }));
        }
    }

    if results.len() > limit {
        results.truncate(limit);
        truncated = true;
    }

    // Deliberately omit any top-level `projects` list: `sources::capture` would record every
    // listed project as a cited source even when it had no hits.
    Ok(json!({
        "results": results,
        "searched": searched,
        "truncated": truncated,
    }))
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

struct ThreadHit {
    id: Uuid,
    project_id: Uuid,
    title: String,
    snippet: String,
    updated_at: chrono::DateTime<chrono::Utc>,
}

async fn search_threads(
    state: &AppState,
    ctx: &ExecutionContext,
    allowed: &AllowedProjects,
    target_projects: &[AllowedProject],
    query: &str,
    limit: usize,
) -> AppResult<(Vec<ThreadHit>, bool)> {
    let patterns = workspace::search_patterns(query)?;
    if patterns.is_empty() {
        return Ok((Vec::new(), false));
    }
    let lowered_patterns: Vec<String> = patterns.iter().map(|p| p.to_lowercase()).collect();
    let project_ids: Vec<Uuid> = target_projects.iter().map(|p| p.id).collect();
    let overfetch = ((limit * 4).clamp(limit, 100)) as i64;

    let rows = sqlx::query(
        "SELECT r.id, r.project_id, t.title, coalesce(t.brief, '') AS brief, r.updated_at \
         FROM resources r \
         JOIN workspace_threads t ON t.id = r.id \
         WHERE r.org_id = $1 \
           AND r.kind = 'thread' \
           AND r.project_id = ANY($5::uuid[]) \
           AND lower(t.title || ' ' || coalesce(t.brief, '')) LIKE ALL ($3::text[]) \
           AND authz_permission_valid($1, $2, r.id, 'read', false, ARRAY[]::uuid[]) \
         ORDER BY r.updated_at DESC, r.id \
         LIMIT $4",
    )
    .bind(ctx.organization_id)
    .bind(ctx.actor_id)
    .bind(&lowered_patterns)
    .bind(overfetch)
    .bind(&project_ids)
    .fetch_all(&state.pool)
    .await?;

    if rows.is_empty() {
        return Ok((Vec::new(), false));
    }

    // Enforce per-project `state_for` visibility on each project's candidate threads.
    let mut by_project: BTreeMap<Uuid, Vec<Uuid>> = BTreeMap::new();
    for row in &rows {
        let Some(pid) = row.get::<Option<Uuid>, _>("project_id") else {
            continue;
        };
        by_project.entry(pid).or_default().push(row.get("id"));
    }
    let mut actor_visible = Vec::new();
    for (pid, ids) in by_project {
        let proj_state = allowed.state_for(state, pid)?;
        let proj_ctx = allowed.context_for(ctx, pid)?;
        actor_visible.extend(workspace::readable(&proj_state, &proj_ctx, ids).await?);
    }

    let audience_ok: HashSet<Uuid> = workspace::audience_visible(state, ctx, actor_visible)
        .await?
        .into_iter()
        .collect();

    let words: Vec<String> = query
        .split_whitespace()
        .map(|w| w.to_lowercase())
        .collect();
    let home = allowed.home();

    let mut hits: Vec<(bool, bool, Reverse<chrono::DateTime<chrono::Utc>>, ThreadHit)> = rows
        .into_iter()
        .filter_map(|row| {
            let id: Uuid = row.get("id");
            if !audience_ok.contains(&id) {
                return None;
            }
            let project_id: Uuid = row.get::<Option<Uuid>, _>("project_id")?;
            let title: String = row.get("title");
            let brief: String = row.get("brief");
            let updated_at: chrono::DateTime<chrono::Utc> = row.get("updated_at");
            let title_lower = title.to_lowercase();
            let all_in_title = words.iter().all(|w| title_lower.contains(w));
            let snippet = truncate_snippet(&brief, 240);
            Some((
                !all_in_title,
                Some(project_id) != home,
                Reverse(updated_at),
                ThreadHit {
                    id,
                    project_id,
                    title,
                    snippet,
                    updated_at,
                },
            ))
        })
        .collect();

    hits.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.3.id.cmp(&b.3.id))
    });
    let truncated = hits.len() > limit;
    hits.truncate(limit);
    Ok((hits.into_iter().map(|(_, _, _, h)| h).collect(), truncated))
}

struct ChangeHit {
    id: Uuid,
    project_id: Uuid,
    thread_id: Uuid,
    title: String,
    snippet: String,
    state: String,
    source_branch: String,
    updated_at: chrono::DateTime<chrono::Utc>,
}

async fn search_changes(
    state: &AppState,
    ctx: &ExecutionContext,
    allowed: &AllowedProjects,
    target_projects: &[AllowedProject],
    query: &str,
    limit: usize,
) -> AppResult<(Vec<ChangeHit>, bool)> {
    let patterns = workspace::search_patterns(query)?;
    if patterns.is_empty() {
        return Ok((Vec::new(), false));
    }
    let lowered_patterns: Vec<String> = patterns.iter().map(|p| p.to_lowercase()).collect();
    let project_ids: Vec<Uuid> = target_projects.iter().map(|p| p.id).collect();
    let recipients: Vec<Uuid> = std::iter::once(ctx.actor_id)
        .chain(ctx.audience.iter().copied())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    // Only search changes in projects where the asker and every audience member hold `git_read`
    // (and every active org member holds `git_read` on non-home projects in fallback channels).
    let git_readable_projects: Vec<Uuid> = allowed
        .filter_permitted(&state.pool, &recipients, &project_ids, "git_read")
        .await?
        .into_iter()
        .collect();
    if git_readable_projects.is_empty() {
        return Ok((Vec::new(), false));
    }

    let overfetch = ((limit * 4).clamp(limit, 100)) as i64;
    let rows = sqlx::query(
        "SELECT s.id, s.project_id, s.thread_id, s.state, \
                coalesce(s.source_branch, '') AS source_branch, \
                coalesce(s.description, '') AS description, \
                t.title AS thread_title, s.updated_at \
         FROM source_submissions s \
         JOIN workspace_threads t ON t.id = s.thread_id \
         JOIN resources r ON r.id = s.thread_id \
         WHERE r.org_id = $1 \
           AND s.project_id = ANY($5::uuid[]) \
           AND lower(t.title || ' ' || coalesce(s.description, '') || ' ' || coalesce(s.source_branch, '')) LIKE ALL ($3::text[]) \
           AND authz_permission_valid($1, $2, r.id, 'read', false, ARRAY[]::uuid[]) \
         ORDER BY s.updated_at DESC, s.id \
         LIMIT $4",
    )
    .bind(ctx.organization_id)
    .bind(ctx.actor_id)
    .bind(&lowered_patterns)
    .bind(overfetch)
    .bind(&git_readable_projects)
    .fetch_all(&state.pool)
    .await?;

    if rows.is_empty() {
        return Ok((Vec::new(), false));
    }

    let mut threads_by_project: BTreeMap<Uuid, Vec<Uuid>> = BTreeMap::new();
    for row in &rows {
        let pid: Uuid = row.get("project_id");
        let tid: Uuid = row.get("thread_id");
        threads_by_project.entry(pid).or_default().push(tid);
    }
    let mut actor_visible_threads = Vec::new();
    for (pid, mut tids) in threads_by_project {
        tids.sort_unstable();
        tids.dedup();
        let proj_state = allowed.state_for(state, pid)?;
        let proj_ctx = allowed.context_for(ctx, pid)?;
        actor_visible_threads.extend(workspace::readable(&proj_state, &proj_ctx, tids).await?);
    }
    let audience_ok_threads: HashSet<Uuid> =
        workspace::audience_visible(state, ctx, actor_visible_threads)
            .await?
            .into_iter()
            .collect();

    let words: Vec<String> = query
        .split_whitespace()
        .map(|w| w.to_lowercase())
        .collect();
    let home = allowed.home();

    let mut hits: Vec<(bool, bool, Reverse<chrono::DateTime<chrono::Utc>>, ChangeHit)> = rows
        .into_iter()
        .filter_map(|row| {
            let thread_id: Uuid = row.get("thread_id");
            if !audience_ok_threads.contains(&thread_id) {
                return None;
            }
            let id: Uuid = row.get("id");
            let project_id: Uuid = row.get("project_id");
            let title: String = row.get("thread_title");
            let description: String = row.get("description");
            let state_str: String = row.get("state");
            let source_branch: String = row.get("source_branch");
            let updated_at: chrono::DateTime<chrono::Utc> = row.get("updated_at");
            let title_lower = title.to_lowercase();
            let all_in_title = words.iter().all(|w| title_lower.contains(w));
            let snippet = truncate_snippet(&description, 240);
            Some((
                !all_in_title,
                Some(project_id) != home,
                Reverse(updated_at),
                ChangeHit {
                    id,
                    project_id,
                    thread_id,
                    title,
                    snippet,
                    state: state_str,
                    source_branch,
                    updated_at,
                },
            ))
        })
        .collect();

    hits.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.3.id.cmp(&b.3.id))
    });
    let truncated = hits.len() > limit;
    hits.truncate(limit);
    Ok((hits.into_iter().map(|(_, _, _, h)| h).collect(), truncated))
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
    let input: ReadInput = serde_json::from_value(args)
        .map_err(|_| AppError::Invalid("Provide projectId, kind (knowledge or thread), and id.".into()))?;
    let allowed = AllowedProjects::load(state, ctx).await?;
    // No-oracle rule: disallowed projectId returns the exact same `NotFound` as a nonexistent id.
    let proj = allowed.get(input.project_id).ok_or(AppError::NotFound)?;
    let proj_state = allowed.state_for(state, proj.id)?;
    let proj_ctx = allowed.context_for(ctx, proj.id)?;

    match input.kind.as_str() {
        "knowledge" => {
            let mut doc = crate::knowledge_files::get_project_document_native_with_storage(
                &proj_state,
                &proj_ctx,
                proj.id,
                input.id,
                storage,
            )
            .await
            .map_err(|err| match err {
                AppError::Forbidden => AppError::NotFound,
                other => other,
            })?;
            doc["project"] = json!({ "id": proj.id, "name": proj.name });
            doc["label"] = json!(format!("[{}]", proj.name));
            Ok(doc)
        }
        "thread" => {
            // Verify the thread belongs to the requested project in this organization before
            // projecting it (web requests have no `within_project` authz fence).
            let in_project: bool = sqlx::query_scalar(
                "SELECT EXISTS( \
                    SELECT 1 FROM resources \
                    WHERE id = $1 AND org_id = $2 AND project_id = $3 AND kind = 'thread' \
                 )",
            )
            .bind(input.id)
            .bind(ctx.organization_id)
            .bind(proj.id)
            .fetch_one(&state.pool)
            .await?;
            if !in_project {
                return Err(AppError::NotFound);
            }
            let mut thread = workspace::projected_thread(&proj_state, &proj_ctx, input.id)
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

fn truncate_snippet(text: &str, max_chars: usize) -> String {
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
