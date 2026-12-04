//! Read-only side-by-side parity runner comparing the legacy Casbin + multi-query
//! authorization evaluator against the new single-query direct Rust evaluator on any
//! migrated Studio PostgreSQL database (such as a copy of Foundry's production DB).
//!
//! Every connection enforces `SET SESSION CHARACTERISTICS AS TRANSACTION READ ONLY` and
//! evaluates both engines on the same `REPEATABLE READ READ ONLY` snapshot.
//!
//! Usage:
//! ```sh
//! DATABASE_URL="postgres://..." cargo run --release -p studio-identity --features test-util --example authz_parity
//! ```
//! (`AUTHZ_PARITY_DATABASE_URL` is also accepted and takes precedence over `DATABASE_URL`.)

use casbin::{CoreApi, DefaultModel, Enforcer, MemoryAdapter, MgmtApi};
use futures::stream::{self, StreamExt};
use sqlx::{PgConnection, PgPool, Row, postgres::PgPoolOptions};
use std::collections::{BTreeMap, HashMap};
use std::process::ExitCode;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::time::Instant;
use studio_identity::authz::{ACTIONS, Authorization, RESOURCE_KINDS};
use uuid::Uuid;

const MODEL: &str = include_str!("../src/authz/model.conf");

#[derive(Clone, Debug)]
struct MemberRow {
    user_id: Uuid,
    kind: String,
    membership_active: bool,
    user_active: bool,
    is_outsider: bool,
}

#[derive(Clone, Debug)]
struct ResourceRow {
    id: Uuid,
    kind: String,
    project_id: Option<Uuid>,
    version: i64,
}

#[derive(Clone, Debug)]
enum ScopeKind {
    Unscoped,
    WithinProject(Uuid),
    WithinResource(Uuid),
    WithinResourceWithApprovedSource {
        scope_resource: Uuid,
        approved_resource: Uuid,
        approved_version: i64,
    },
}

impl ScopeKind {
    fn label(&self) -> String {
        match self {
            Self::Unscoped => "unscoped".to_owned(),
            Self::WithinProject(p) => format!("within_project({p})"),
            Self::WithinResource(r) => format!("within_resource({r})"),
            Self::WithinResourceWithApprovedSource {
                scope_resource,
                approved_resource,
                approved_version,
            } => format!(
                "within_resource({scope_resource})+approved({approved_resource}@v{approved_version})"
            ),
        }
    }
}

#[derive(Clone, Debug)]
struct CheckJob {
    org_id: Uuid,
    actor_id: Uuid,
    actor_kind: String,
    resource_id: Uuid,
    resource_kind: String,
    scope: ScopeKind,
}

#[derive(Debug)]
struct Mismatch {
    org_id: Uuid,
    actor_id: Uuid,
    actor_kind: String,
    resource_id: Uuid,
    resource_kind: String,
    scope: String,
    delegation: bool,
    action: &'static str,
    legacy_allowed: bool,
    new_allowed: bool,
}

/// Exact pre-Phase-2A multi-query + Casbin evaluator, preserved here solely for
/// read-only parity verification against real database snapshots.
#[allow(clippy::too_many_arguments)]
async fn legacy_evaluate_all(
    conn: &mut PgConnection,
    actor: Uuid,
    org: Uuid,
    resource: Uuid,
    actions: &[&str],
    delegation: bool,
    project_scope: Option<(Uuid, Uuid)>,
    resource_scope: Option<(Uuid, Uuid)>,
    approved_read_sources: Option<(Uuid, &[(Uuid, i64)])>,
) -> anyhow::Result<Vec<bool>> {
    let denied = vec![false; actions.len()];
    let mut allowed: Vec<bool> = actions.iter().map(|a| ACTIONS.contains(a)).collect();

    if let Some((scope_org, scope)) = resource_scope {
        if org != scope_org {
            return Ok(denied);
        }
        let within: bool = sqlx::query_scalar(
            "WITH RECURSIVE ancestors AS (
                SELECT id, parent_id, ARRAY[id] AS seen
                FROM resources
                WHERE id = $1 AND org_id = $2
                UNION ALL
                SELECT r.id, r.parent_id, a.seen || r.id
                FROM resources r
                JOIN ancestors a ON r.id = a.parent_id
                WHERE r.org_id = $2 AND NOT r.id = ANY(a.seen) AND cardinality(a.seen) < 128
            )
            SELECT EXISTS(SELECT 1 FROM ancestors WHERE id = $3)",
        )
        .bind(resource)
        .bind(org)
        .bind(scope)
        .fetch_one(&mut *conn)
        .await?;
        if !within {
            let approved = approved_read_sources
                .filter(|(scope_org, _)| !delegation && *scope_org == org)
                .and_then(|(_, sources)| sources.iter().find(|(id, _)| *id == resource))
                .map(|(_, version)| *version);
            let current: Option<i64> =
                sqlx::query_scalar("SELECT version FROM resources WHERE id=$1 AND org_id=$2")
                    .bind(resource)
                    .bind(org)
                    .fetch_optional(&mut *conn)
                    .await?;
            let readable = approved.is_some() && approved == current;
            for (slot, action) in allowed.iter_mut().zip(actions) {
                *slot &= readable && *action == "read";
            }
        }
    }

    if let Some((scope_org, project)) = project_scope {
        if org != scope_org {
            return Ok(denied);
        }
        let matches: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM resources WHERE org_id=$1 AND id=$2 AND (project_id=$3 OR (id=$3 AND kind='project')))",
        )
        .bind(org)
        .bind(resource)
        .bind(project)
        .fetch_one(&mut *conn)
        .await?;
        if !matches {
            return Ok(denied);
        }
    }

    if !allowed.contains(&true) {
        return Ok(denied);
    }

    let revision: Option<i64> = sqlx::query_scalar(
        "SELECT o.auth_revision
         FROM organizations o
         JOIN memberships m ON m.org_id=o.id
         JOIN users u ON u.id=m.user_id
         WHERE o.id=$1 AND m.user_id=$2 AND m.active AND u.active AND authz_member_valid(o.id,u.id)",
    )
    .bind(org)
    .bind(actor)
    .fetch_optional(&mut *conn)
    .await?;
    if revision.is_none() {
        return Ok(denied);
    }

    let kind: Option<(String, bool)> = sqlx::query_as(
        "SELECT r.kind, p.archived_at IS NOT NULL
         FROM resources r
         LEFT JOIN projects p ON p.id=COALESCE(r.project_id,r.id) AND p.org_id=r.org_id
         WHERE r.org_id=$1 AND r.id=$2",
    )
    .bind(org)
    .bind(resource)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((kind, archived)) = kind.filter(|(kind, _)| RESOURCE_KINDS.contains(&kind.as_str()))
    else {
        return Ok(denied);
    };

    let guest: bool =
        sqlx::query_scalar("SELECT kind='guest' FROM memberships WHERE org_id=$1 AND user_id=$2")
            .bind(org)
            .bind(actor)
            .fetch_one(&mut *conn)
            .await?;

    for (slot, action) in allowed.iter_mut().zip(actions) {
        *slot &= (!archived || matches!(*action, "read" | "git_read"))
            && !(*action == "manage_org" && kind != "organization")
            && !(guest
                && (["organization", "business_unit", "project"].contains(&kind.as_str())
                    || !["read", "comment", "edit", "create", "review", "approve"]
                        .contains(action)));
    }

    let candidates: Vec<&str> = actions
        .iter()
        .zip(&allowed)
        .filter(|(_, allowed)| **allowed)
        .map(|(action, _)| *action)
        .collect();
    if candidates.is_empty() {
        return Ok(denied);
    }

    let rows = sqlx::query(
        r#"WITH scope_grants AS MATERIALIZED (
            SELECT * FROM authz_scope_grants($1, $3, $2)
        ), candidates AS MATERIALIZED (
            SELECT q.action, g.id, g.effect,
                CASE WHEN q.action = ANY(g.actions) THEN q.action ELSE 'manage_org' END AS checked
            FROM unnest($4::text[]) q(action)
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
        SELECT q.action, 'deny' FROM unnest($4::text[]) q(action) WHERE EXISTS (SELECT 1 FROM scope_grants WHERE overflow)"#,
    )
    .bind(org)
    .bind(resource)
    .bind(actor)
    .bind(&candidates)
    .bind(delegation)
    .fetch_all(&mut *conn)
    .await?;

    let model = DefaultModel::from_str(MODEL)
        .await
        .map_err(|e| anyhow::anyhow!(e))?;
    let mut enforcer = Enforcer::new(model, MemoryAdapter::default())
        .await
        .map_err(|e| anyhow::anyhow!(e))?;
    enforcer.enable_auto_save(false);
    let actor_s = actor.to_string();
    let org_s = org.to_string();
    let resource_s = resource.to_string();
    for row in rows {
        enforcer
            .add_policy(vec![
                actor_s.clone(),
                org_s.clone(),
                resource_s.clone(),
                row.get::<String, _>("action"),
                row.get::<String, _>("effect"),
            ])
            .await
            .map_err(|e| anyhow::anyhow!(e))?;
    }
    for (slot, action) in allowed.iter_mut().zip(actions) {
        if *slot {
            *slot = enforcer
                .enforce((
                    actor_s.clone(),
                    org_s.clone(),
                    resource_s.clone(),
                    (*action).to_owned(),
                ))
                .map_err(|e| anyhow::anyhow!(e))?;
        }
    }
    Ok(allowed)
}

async fn run_job(
    pool: &PgPool,
    base_authz: &Authorization,
    job: &CheckJob,
) -> anyhow::Result<(u64, u64, u64, Vec<Mismatch>)> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;

    let (scoped_authz, project_scope, resource_scope, approved_vec) = match &job.scope {
        ScopeKind::Unscoped => (base_authz.clone(), None, None, Vec::new()),
        ScopeKind::WithinProject(project_id) => (
            base_authz.within_project(job.org_id, *project_id, Uuid::nil()),
            Some((job.org_id, *project_id)),
            None,
            Vec::new(),
        ),
        ScopeKind::WithinResource(scope_res) => (
            base_authz.within_resource(job.org_id, *scope_res),
            None,
            Some((job.org_id, *scope_res)),
            Vec::new(),
        ),
        ScopeKind::WithinResourceWithApprovedSource {
            scope_resource,
            approved_resource,
            approved_version,
        } => {
            let sources = vec![(*approved_resource, *approved_version)];
            let scoped = base_authz
                .within_resource(job.org_id, *scope_resource)
                .within_approved_read_sources(job.org_id, sources.clone())
                .map_err(|e| anyhow::anyhow!("within_approved_read_sources failed: {e:?}"))?;
            (scoped, None, Some((job.org_id, *scope_resource)), sources)
        }
    };
    let approved_ref = if approved_vec.is_empty() {
        None
    } else {
        Some((job.org_id, approved_vec.as_slice()))
    };

    let mut checks: u64 = 0;
    let mut legacy_ns: u64 = 0;
    let mut new_ns: u64 = 0;
    let mut mismatches = Vec::new();

    for delegation in [false, true] {
        let t0 = Instant::now();
        let legacy = legacy_evaluate_all(
            &mut tx,
            job.actor_id,
            job.org_id,
            job.resource_id,
            ACTIONS,
            delegation,
            project_scope,
            resource_scope,
            approved_ref,
        )
        .await?;
        legacy_ns += t0.elapsed().as_nanos() as u64;

        let t1 = Instant::now();
        let new_res = scoped_authz
            .evaluate_all_in_tx(
                &mut tx,
                job.actor_id,
                job.org_id,
                job.resource_id,
                ACTIONS,
                delegation,
            )
            .await
            .map_err(|e| anyhow::anyhow!("new evaluate_all failed: {e:?}"))?;
        new_ns += t1.elapsed().as_nanos() as u64;

        for ((&action, &l), &n) in ACTIONS.iter().zip(&legacy).zip(&new_res) {
            checks += 1;
            if l != n {
                mismatches.push(Mismatch {
                    org_id: job.org_id,
                    actor_id: job.actor_id,
                    actor_kind: job.actor_kind.clone(),
                    resource_id: job.resource_id,
                    resource_kind: job.resource_kind.clone(),
                    scope: job.scope.label(),
                    delegation,
                    action,
                    legacy_allowed: l,
                    new_allowed: n,
                });
            }
        }
    }

    tx.commit().await?;
    Ok((checks, legacy_ns, new_ns, mismatches))
}

#[tokio::main]
async fn main() -> ExitCode {
    let url = std::env::var("AUTHZ_PARITY_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .unwrap_or_default();
    if url.is_empty() {
        eprintln!(
            "Usage: DATABASE_URL=\"postgres://...\" cargo run --release -p studio-identity --features test-util --example authz_parity"
        );
        eprintln!("(AUTHZ_PARITY_DATABASE_URL is also supported and takes precedence.)");
        return ExitCode::from(2);
    }

    let concurrency: usize = std::env::var("AUTHZ_PARITY_CONCURRENCY")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|&n| n >= 1)
        .unwrap_or(8);

    if let Err(err) = run(&url, concurrency).await {
        eprintln!("authz_parity error: {err:#}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn run(database_url: &str, concurrency: usize) -> anyhow::Result<()> {
    let wall_start = Instant::now();
    let pool = PgPoolOptions::new()
        .max_connections((concurrency + 2) as u32)
        .after_connect(|conn, _meta| {
            Box::pin(async move {
                sqlx::query("SET SESSION CHARACTERISTICS AS TRANSACTION READ ONLY")
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect(database_url)
        .await?;

    let base_authz = Authorization::new(pool.clone())
        .await
        .map_err(|e| anyhow::anyhow!("Authorization::new failed: {e:?}"))?;

    let orgs: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM organizations ORDER BY id")
        .fetch_all(&pool)
        .await?;

    let raw_members: Vec<(Uuid, Uuid, String, bool, bool)> = sqlx::query_as(
        "SELECT m.org_id, m.user_id, m.kind, m.active, u.active
         FROM memberships m
         JOIN users u ON u.id = m.user_id
         ORDER BY m.org_id, m.user_id",
    )
    .fetch_all(&pool)
    .await?;

    let raw_resources: Vec<(Uuid, Uuid, String, Option<Uuid>, i64)> = sqlx::query_as(
        "SELECT id, org_id, kind, project_id, version
         FROM resources
         ORDER BY org_id, kind, id",
    )
    .fetch_all(&pool)
    .await?;

    let mut members_by_org: HashMap<Uuid, Vec<MemberRow>> = HashMap::new();
    let mut active_members = 0usize;
    let mut inactive_members = 0usize;
    let mut guest_members = 0usize;
    let mut admin_members = 0usize;

    for (org_id, user_id, kind, membership_active, user_active) in raw_members {
        if membership_active && user_active {
            active_members += 1;
        } else {
            inactive_members += 1;
        }
        if kind == "guest" {
            guest_members += 1;
        }
        if base_authz
            .check(user_id, org_id, org_id, "manage_org")
            .await
            .is_ok()
        {
            admin_members += 1;
        }
        members_by_org.entry(org_id).or_default().push(MemberRow {
            user_id,
            kind,
            membership_active,
            user_active,
            is_outsider: false,
        });
    }

    // Include one synthetic non-member outsider per organization so non-member denial is verified.
    let mut outsiders = 0usize;
    for &org_id in &orgs {
        outsiders += 1;
        members_by_org.entry(org_id).or_default().push(MemberRow {
            user_id: Uuid::new_v4(),
            kind: "outsider".to_owned(),
            membership_active: false,
            user_active: false,
            is_outsider: true,
        });
    }

    let mut resources_by_org: HashMap<Uuid, Vec<ResourceRow>> = HashMap::new();
    let mut resource_counts_by_kind: BTreeMap<String, usize> = BTreeMap::new();
    for (id, org_id, kind, project_id, version) in raw_resources {
        *resource_counts_by_kind.entry(kind.clone()).or_default() += 1;
        resources_by_org
            .entry(org_id)
            .or_default()
            .push(ResourceRow {
                id,
                kind,
                project_id,
                version,
            });
    }

    let mut jobs: Vec<CheckJob> = Vec::new();
    let mut unscoped_pairs = 0usize;
    let mut scoped_pairs = 0usize;

    // Sweep 1 (EXHAUSTIVE): every member (+ 1 outsider) × every resource in every org.
    for &org_id in &orgs {
        let org_members = members_by_org
            .get(&org_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let org_resources = resources_by_org
            .get(&org_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        for m in org_members {
            let actor_label = if m.is_outsider {
                "outsider".to_owned()
            } else if !m.membership_active || !m.user_active {
                format!("{}(inactive)", m.kind)
            } else {
                m.kind.clone()
            };
            for r in org_resources {
                unscoped_pairs += 1;
                jobs.push(CheckJob {
                    org_id,
                    actor_id: m.user_id,
                    actor_kind: actor_label.clone(),
                    resource_id: r.id,
                    resource_kind: r.kind.clone(),
                    scope: ScopeKind::Unscoped,
                });
            }
        }

        // Sweep 2 (Scoped): within_project, within_resource, and approved_read_sources.
        let projects: Vec<&ResourceRow> = org_resources
            .iter()
            .filter(|r| r.kind == "project")
            .collect();
        let threads: Vec<&ResourceRow> = org_resources
            .iter()
            .filter(|r| r.kind == "thread")
            .collect();
        let org_root = org_resources.iter().find(|r| r.id == org_id);

        for m in org_members {
            let actor_label = if m.is_outsider {
                "outsider".to_owned()
            } else if !m.membership_active || !m.user_active {
                format!("{}(inactive)", m.kind)
            } else {
                m.kind.clone()
            };

            for proj in &projects {
                // In-scope: the project itself
                scoped_pairs += 1;
                jobs.push(CheckJob {
                    org_id,
                    actor_id: m.user_id,
                    actor_kind: actor_label.clone(),
                    resource_id: proj.id,
                    resource_kind: proj.kind.clone(),
                    scope: ScopeKind::WithinProject(proj.id),
                });
                // In-scope child (if any)
                if let Some(child) = org_resources
                    .iter()
                    .find(|r| r.project_id == Some(proj.id) && r.id != proj.id)
                {
                    scoped_pairs += 1;
                    jobs.push(CheckJob {
                        org_id,
                        actor_id: m.user_id,
                        actor_kind: actor_label.clone(),
                        resource_id: child.id,
                        resource_kind: child.kind.clone(),
                        scope: ScopeKind::WithinProject(proj.id),
                    });
                }
                // Out-of-scope resource (org root)
                if let Some(root) = org_root {
                    scoped_pairs += 1;
                    jobs.push(CheckJob {
                        org_id,
                        actor_id: m.user_id,
                        actor_kind: actor_label.clone(),
                        resource_id: root.id,
                        resource_kind: root.kind.clone(),
                        scope: ScopeKind::WithinProject(proj.id),
                    });
                }
            }

            // within_resource + approved_read_sources on threads (up to 25 threads per org to keep scoped sweep bounded)
            for thread in threads.iter().take(25) {
                scoped_pairs += 1;
                jobs.push(CheckJob {
                    org_id,
                    actor_id: m.user_id,
                    actor_kind: actor_label.clone(),
                    resource_id: thread.id,
                    resource_kind: thread.kind.clone(),
                    scope: ScopeKind::WithinResource(thread.id),
                });
                if let Some(root) = org_root {
                    scoped_pairs += 1;
                    jobs.push(CheckJob {
                        org_id,
                        actor_id: m.user_id,
                        actor_kind: actor_label.clone(),
                        resource_id: root.id,
                        resource_kind: root.kind.clone(),
                        scope: ScopeKind::WithinResource(thread.id),
                    });
                    if root.version >= 1 {
                        scoped_pairs += 1;
                        jobs.push(CheckJob {
                            org_id,
                            actor_id: m.user_id,
                            actor_kind: actor_label.clone(),
                            resource_id: root.id,
                            resource_kind: root.kind.clone(),
                            scope: ScopeKind::WithinResourceWithApprovedSource {
                                scope_resource: thread.id,
                                approved_resource: root.id,
                                approved_version: root.version,
                            },
                        });
                    }
                }
            }
        }
    }

    let total_jobs = jobs.len();
    eprintln!(
        "Starting read-only authz parity sweep: {} jobs ({} unscoped + {} scoped) across {} orgs (concurrency={})...",
        total_jobs,
        unscoped_pairs,
        scoped_pairs,
        orgs.len(),
        concurrency
    );

    let total_checks = Arc::new(AtomicU64::new(0));
    let mismatch_count = Arc::new(AtomicU64::new(0));
    let completed_jobs = Arc::new(AtomicU64::new(0));
    let legacy_nanos = Arc::new(AtomicU64::new(0));
    let new_nanos = Arc::new(AtomicU64::new(0));
    let recorded_mismatches: Arc<Mutex<Vec<Mismatch>>> = Arc::new(Mutex::new(Vec::new()));

    let mut results = stream::iter(jobs)
        .map(|job| {
            let pool = pool.clone();
            let base_authz = base_authz.clone();
            let total_checks = Arc::clone(&total_checks);
            let mismatch_count = Arc::clone(&mismatch_count);
            let completed_jobs = Arc::clone(&completed_jobs);
            let legacy_nanos = Arc::clone(&legacy_nanos);
            let new_nanos = Arc::clone(&new_nanos);
            let recorded_mismatches = Arc::clone(&recorded_mismatches);
            async move {
                let (checks, l_ns, n_ns, mismatches) = run_job(&pool, &base_authz, &job).await?;
                total_checks.fetch_add(checks, Ordering::Relaxed);
                legacy_nanos.fetch_add(l_ns, Ordering::Relaxed);
                new_nanos.fetch_add(n_ns, Ordering::Relaxed);
                if !mismatches.is_empty() {
                    mismatch_count.fetch_add(mismatches.len() as u64, Ordering::Relaxed);
                    let mut guard = recorded_mismatches.lock().expect("lock poisoned");
                    for mm in mismatches {
                        if guard.len() < 100 {
                            guard.push(mm);
                        }
                    }
                }
                let done = completed_jobs.fetch_add(1, Ordering::Relaxed) + 1;
                if done.is_multiple_of(500) || done == total_jobs as u64 {
                    eprintln!(
                        "  progress: {done}/{total_jobs} jobs ({} checks, {} mismatches)",
                        total_checks.load(Ordering::Relaxed),
                        mismatch_count.load(Ordering::Relaxed)
                    );
                }
                Ok::<(), anyhow::Error>(())
            }
        })
        .buffer_unordered(concurrency);

    while let Some(res) = results.next().await {
        res?;
    }

    let checks = total_checks.load(Ordering::Relaxed);
    let mismatches = mismatch_count.load(Ordering::Relaxed);
    let legacy_secs = legacy_nanos.load(Ordering::Relaxed) as f64 / 1e9;
    let new_secs = new_nanos.load(Ordering::Relaxed) as f64 / 1e9;
    let wall_secs = wall_start.elapsed().as_secs_f64();
    let total_calls = (total_jobs * 2).max(1) as f64;
    let legacy_ms = (legacy_secs * 1000.0) / total_calls;
    let new_ms = (new_secs * 1000.0) / total_calls;
    let speedup = if new_secs > 0.0 {
        legacy_secs / new_secs
    } else {
        0.0
    };

    let kinds_summary: String = resource_counts_by_kind
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(", ");
    let total_resources: usize = resource_counts_by_kind.values().sum();
    let total_members = active_members + inactive_members;

    println!("=== Authz Parity Report (Legacy Casbin vs Direct Rust Evaluator) ===");
    println!(
        "Read-only mode          : enforced (SET SESSION CHARACTERISTICS AS TRANSACTION READ ONLY)"
    );
    println!("Organizations           : {}", orgs.len());
    println!(
        "Members enumerated      : {} (active={}, inactive={}, guests={}, org_admins={}, synthetic_outsiders={})",
        total_members, active_members, inactive_members, guest_members, admin_members, outsiders
    );
    println!(
        "Resources enumerated    : {} ({})",
        total_resources,
        if kinds_summary.is_empty() {
            "none".to_owned()
        } else {
            kinds_summary
        }
    );
    println!(
        "Actions per evaluation  : {} (ACTIONS) x 2 (delegation=false, delegation=true)",
        ACTIONS.len()
    );
    println!("Unscoped pairs          : {}", unscoped_pairs);
    println!("Scoped pairs            : {}", scoped_pairs);
    println!("Total checks            : {}", checks);
    println!("Mismatches              : {}", mismatches);
    println!(
        "Legacy Casbin time      : {:.3}s cumulative ({:.3} ms/call)",
        legacy_secs, legacy_ms
    );
    println!(
        "New direct Rust time    : {:.3}s cumulative ({:.3} ms/call)",
        new_secs, new_ms
    );
    println!("Speedup (cumulative)    : {:.2}x", speedup);
    println!(
        "Wall-clock time         : {:.3}s (concurrency={})",
        wall_secs, concurrency
    );

    if mismatches > 0 {
        println!("Result                  : FAIL ({mismatches} mismatches)");
        let guard = recorded_mismatches.lock().expect("lock poisoned");
        for (i, mm) in guard.iter().enumerate() {
            eprintln!(
                "MISMATCH #{}: org={} actor={} ({}) resource={} ({}) scope={} delegation={} action={} legacy={} new={}",
                i + 1,
                mm.org_id,
                mm.actor_id,
                mm.actor_kind,
                mm.resource_id,
                mm.resource_kind,
                mm.scope,
                mm.delegation,
                mm.action,
                mm.legacy_allowed,
                mm.new_allowed
            );
        }
        anyhow::bail!("Parity check failed with {mismatches} mismatches");
    }

    println!("Result                  : PASS (0 mismatches)");
    Ok(())
}
