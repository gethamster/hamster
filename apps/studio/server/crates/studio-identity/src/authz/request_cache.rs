//! Strictly request-scoped authorization decision deduplication.
//!
//! Within a single read (such as `project_thread`), downstream projections repeatedly
//! check `(actor, org, resource, action)` under the same scopes. This cache lives only in a
//! `tokio::task_local!` for the duration of that one future, installed by
//! `ensure_request_cache` at the read's entry:
//! - Never shared across requests (0s TTL; dropped at the end of the request).
//! - Never populated or read by `check_in_tx` / `check_read_in_tx` / mutation handlers.
//! - Immediately cleared (and generation-bumped so in-flight queries cannot repopulate it)
//!   by any authorization mutation (`bump_in_tx`, `record_in_tx`, `check_in_tx`, etc.) or
//!   explicit revalidation (`invalidate_request_cache`) after a remote backend wait.

use super::ACTIONS;
use std::{
    collections::HashMap,
    future::Future,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct RequestAuthzKey {
    pub actor: Uuid,
    pub org: Uuid,
    pub resource: Uuid,
    pub project_scope: Option<Uuid>,
    pub resource_scope: Option<Uuid>,
    pub approved_version: Option<i64>,
}

#[derive(Clone, Copy, Default)]
pub(super) struct ActionMask {
    known: u32,
    allowed: u32,
}

impl ActionMask {
    pub(super) fn get(self, bit: u32) -> Option<bool> {
        if (self.known & bit) != 0 {
            Some((self.allowed & bit) != 0)
        } else {
            None
        }
    }

    pub(super) fn set(&mut self, bit: u32, allowed: bool) {
        self.known |= bit;
        if allowed {
            self.allowed |= bit;
        } else {
            self.allowed &= !bit;
        }
    }
}

const _: () = assert!(ACTIONS.len() <= 32, "ActionMask holds one bit per action");

pub(super) fn action_bit(action: &str) -> Option<u32> {
    ACTIONS
        .iter()
        .position(|&candidate| candidate == action)
        .map(|index| 1u32 << index)
}

#[derive(Default)]
struct CacheInner {
    generation: u64,
    entries: HashMap<RequestAuthzKey, ActionMask>,
}

/// Snapshot of intra-request authorization cache counters for the active request scope.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RequestAuthzStats {
    pub cache_hits: usize,
    pub sql_evaluations: usize,
    pub invalidations: usize,
}

#[derive(Default)]
pub(super) struct RequestAuthzCache {
    inner: Mutex<CacheInner>,
    cache_hits: AtomicUsize,
    sql_evaluations: AtomicUsize,
    invalidations: AtomicUsize,
}

impl RequestAuthzCache {
    pub(super) fn lookup(&self, key: &RequestAuthzKey) -> (u64, ActionMask) {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mask = guard.entries.get(key).copied().unwrap_or_default();
        (guard.generation, mask)
    }

    pub(super) fn record_hit(&self) {
        self.cache_hits.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn record_sql_and_insert(
        &self,
        expected_generation: u64,
        key: RequestAuthzKey,
        actions: &[&str],
        allowed: &[bool],
    ) {
        self.sql_evaluations.fetch_add(1, Ordering::Relaxed);
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // If an invalidation happened while the SQL query was in flight, do not
        // write potentially pre-invalidation results back into the cache.
        if guard.generation != expected_generation {
            return;
        }
        let entry = guard.entries.entry(key).or_default();
        for (&action, &is_allowed) in actions.iter().zip(allowed) {
            if let Some(bit) = action_bit(action) {
                entry.set(bit, is_allowed);
            }
        }
    }

    pub(super) fn invalidate(&self) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.entries.clear();
        guard.generation = guard.generation.wrapping_add(1);
        self.invalidations.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn stats(&self) -> RequestAuthzStats {
        RequestAuthzStats {
            cache_hits: self.cache_hits.load(Ordering::Relaxed),
            sql_evaluations: self.sql_evaluations.load(Ordering::Relaxed),
            invalidations: self.invalidations.load(Ordering::Relaxed),
        }
    }
}

tokio::task_local! {
    // `None` marks a section that must evaluate every check fresh.
    static REQUEST_AUTHZ_CACHE: Option<Arc<RequestAuthzCache>>;
}

pub(super) fn current_cache() -> Option<Arc<RequestAuthzCache>> {
    REQUEST_AUTHZ_CACHE.try_with(Clone::clone).ok().flatten()
}

/// Runs `future` with a fresh request-scoped authorization cache that is dropped as soon as
/// `future` completes. Never shared across requests.
pub async fn with_request_cache<F: Future>(future: F) -> F::Output {
    REQUEST_AUTHZ_CACHE
        .scope(Some(Arc::new(RequestAuthzCache::default())), future)
        .await
}

/// Runs `future` inside the request-scoped authorization cache already on this task, or a
/// fresh one. Inside `without_request_cache` it stays uncached.
pub async fn ensure_request_cache<F: Future>(future: F) -> F::Output {
    if REQUEST_AUTHZ_CACHE.try_with(|_| ()).is_ok() {
        future.await
    } else {
        with_request_cache(future).await
    }
}

/// Runs `future` with no request cache: every check in it is evaluated fresh. For sections
/// that wait on a backend and recheck access afterwards.
pub async fn without_request_cache<F: Future>(future: F) -> F::Output {
    REQUEST_AUTHZ_CACHE.scope(None, future).await
}

/// Clears any active request-scoped authorization cache on the current task.
/// Called automatically on authorization mutations and explicitly before revalidating
/// permissions after a remote backend or harness wait.
pub fn invalidate_request_cache() {
    if let Some(cache) = current_cache() {
        cache.invalidate();
    }
}

/// Returns cache statistics for the active request scope, if any.
pub fn request_cache_stats() -> Option<RequestAuthzStats> {
    current_cache().map(|cache| cache.stats())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authz::{Authorization, test_roles::seed_test_roles};

    #[tokio::test]
    #[ignore = "requires PostgreSQL 17 and TEST_DATABASE_URL"]
    async fn postgres_request_cache_dedups_within_request_and_sees_revocation_immediately()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("req_authz_cache", |pool| async move {
            let authz = Authorization::new(pool.clone()).await?;
            let owner = Uuid::new_v4();
            let member = Uuid::new_v4();
            let org = Uuid::new_v4();
            let thread = Uuid::new_v4();
            for user in [owner, member] {
                sqlx::query("INSERT INTO users(id,name) VALUES($1,'Cache test')")
                    .bind(user)
                    .execute(&pool)
                    .await?;
            }
            sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Cache test',$2)")
                .bind(org)
                .bind(format!("cache-{org}"))
                .execute(&pool)
                .await?;
            for user in [owner, member] {
                sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
                    .bind(org)
                    .bind(user)
                    .execute(&pool)
                    .await?;
            }
            sqlx::query(
                "INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$1,'organization',$2)",
            )
            .bind(org)
            .bind(owner)
            .execute(&pool)
            .await?;
            let mut tx = pool.begin().await?;
            crate::authz::tiers::seed_tier_roles_in_tx(&mut tx, org).await?;
            seed_test_roles(&mut tx, org).await?;
            authz.grant_owner_in_tx(&mut tx, org, org, owner).await?;
            sqlx::query(
                "INSERT INTO resources(id,org_id,parent_id,kind,private,creator_id) VALUES($1,$2,$2,'thread',true,$3)",
            )
            .bind(thread)
            .bind(org)
            .bind(owner)
            .execute(&mut *tx)
            .await?;
            authz.grant_owner_in_tx(&mut tx, org, thread, owner).await?;
            authz
                .grant_participant(&mut tx, org, thread, owner, member, false)
                .await?;
            tx.commit().await?;

            // Real statement counts from Postgres, when pg_stat_statements is installed.
            let evaluations = || async {
                sqlx::query_scalar::<_, i64>(
                    "SELECT COALESCE(sum(calls),0)::bigint FROM public.pg_stat_statements WHERE query LIKE '%authz_scope_grants($1, $3, $2)%'",
                )
                .fetch_one(&pool)
                .await
                .ok()
            };
            let reset = || async {
                sqlx::query("SELECT public.pg_stat_statements_reset()")
                    .execute(&pool)
                    .await
                    .is_ok()
            };

            // Before: no request cache, 1 permissions() + 10 check() calls = 11 evaluations.
            let counted = reset().await;
            authz
                .permissions(member, org, thread, &["read", "edit", "comment", "manage_access"])
                .await?;
            for _ in 0..9 {
                authz.check(member, org, thread, "read").await?;
            }
            assert!(authz.check(member, org, thread, "manage_access").await.is_err());
            let before = evaluations().await;

            // After: the same 11 calls inside one request scope run one evaluation.
            reset().await;
            let stats = with_request_cache(async {
                let perms = authz
                    .permissions(member, org, thread, &["read", "edit", "comment", "manage_access"])
                    .await?;
                assert!(perms.allows("read"));
                assert!(perms.allows("edit"));
                assert!(!perms.allows("manage_access"));
                for _ in 0..9 {
                    authz.check(member, org, thread, "read").await?;
                }
                assert!(authz.check(member, org, thread, "manage_access").await.is_err());
                Ok::<_, anyhow::Error>(request_cache_stats().expect("active cache"))
            })
            .await?;
            let after = evaluations().await;
            assert_eq!(stats.sql_evaluations, 1, "11 checks should hit Postgres once");
            // A section that rechecks after a backend wait gets no cache, even inside a scope.
            let bypassed = with_request_cache(async {
                authz.check(member, org, thread, "read").await?;
                without_request_cache(async {
                    assert!(request_cache_stats().is_none());
                    authz.check(member, org, thread, "read").await
                })
                .await?;
                Ok::<_, anyhow::Error>(request_cache_stats().expect("active cache"))
            })
            .await?;
            assert_eq!(bypassed.cache_hits, 0);
            assert_eq!(stats.cache_hits, 10, "9 read checks + 1 manage_access check cached");
            if counted {
                println!("authz evaluations per request: before={before:?} after={after:?}");
                assert_eq!(before, Some(11));
                assert_eq!(after, Some(1));
            }

            // Revoke member's participant grant.
            let mut tx = pool.begin().await?;
            authz
                .grant_participant(&mut tx, org, thread, owner, member, true)
                .await?;
            tx.commit().await?;

            // Request 2 (0s TTL): immediately sees the revocation!
            let denied = with_request_cache(async {
                authz.check(member, org, thread, "read").await
            })
            .await;
            assert!(
                denied.is_err(),
                "second request after revocation must immediately see Forbidden (0s TTL)"
            );

            // In-request invalidation: grant back, cache within request, then revoke + invalidate
            // inside the same request and verify immediate revocation.
            let mut tx = pool.begin().await?;
            authz
                .grant_participant(&mut tx, org, thread, owner, member, false)
                .await?;
            tx.commit().await?;

            with_request_cache(async {
                authz.check(member, org, thread, "read").await?;
                let mut tx = pool.begin().await?;
                authz
                    .grant_participant(&mut tx, org, thread, owner, member, true)
                    .await?;
                tx.commit().await?;
                // `revoke_participant` calls `bump_in_tx`, which invalidates the request cache.
                assert!(
                    authz.check(member, org, thread, "read").await.is_err(),
                    "in-request authz mutation must invalidate the request cache"
                );
                let s = request_cache_stats().expect("active cache");
                assert_eq!(s.sql_evaluations, 2);
                assert!(s.invalidations >= 1);
                Ok::<_, anyhow::Error>(())
            })
            .await?;

            Ok(())
        })
        .await
    }
}
