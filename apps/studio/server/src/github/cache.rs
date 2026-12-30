//! Short-TTL singleflight cache for GitHub settings reads (reachable repositories
//! per `(app, org, installation, member)` and installation existence per `(app, installation)`).
//!
//! Security & correctness invariants:
//! - Entries are strictly scoped by `(app_api, app_slug, org, installation, member)` so
//!   data never leaks across organizations, members, or GitHub Apps.
//! - Errors are never cached.
//! - Concurrent identical reads coalesce onto one in-flight request; if the leader fails
//!   or is cancelled, waiters fall back cleanly without hanging.
//! - Every mutation (link, unlink, install connect, disconnect, repository selection save,
//!   GitHub App change) invalidates affected keys and bumps the generation counter so a
//!   stale in-flight fetch from before the mutation never writes back into the cache.
use super::app::RepositoryBranches;
use crate::error::AppResult;
use std::{
    collections::HashMap,
    future::Future,
    hash::Hash,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};
use system_github_authority::Repository;
use tokio::sync::watch;
use uuid::Uuid;

/// How long successful GitHub overview reads are reused before re-querying GitHub. A cold
/// read of every installation took 6 to 9 seconds on a hosted tenant, and the picker reads
/// again on each focus. Whatever the person did on GitHub (installing, sharing more, a new
/// repository) comes back with a forced refresh, and a save still checks write access live.
pub(crate) const CACHE_TTL: Duration = Duration::from_secs(5 * 60);
/// How long an expired GitHub overview entry may still be served immediately while a singleflight
/// background refresh updates it (`stale-while-revalidate`). Explicit `force_refresh` bypasses this.
pub(crate) const CACHE_STALE_TTL: Duration = Duration::from_secs(60 * 60);
/// How long successful repository branch listings are reused before re-querying GitHub.
pub(crate) const BRANCHES_CACHE_TTL: Duration = Duration::from_secs(60);
/// Stale-while-revalidate window for repository branch listings.
pub(crate) const BRANCHES_STALE_TTL: Duration = Duration::from_secs(10 * 60);
/// Hard cap on entries per cache map so memory stays bounded.
const MAX_ENTRIES: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct BranchCacheKey {
    pub app_api: String,
    pub app_slug: String,
    pub installation: u64,
    pub repository: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct RepoCacheKey {
    pub app_api: String,
    pub app_slug: String,
    pub org: Uuid,
    pub installation: u64,
    pub member: Uuid,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct InstallationCacheKey {
    pub app_api: String,
    pub app_slug: String,
    pub installation: u64,
}

struct Cached<V> {
    value: Arc<V>,
    stored_at: Instant,
}

/// `None` while pending, `Some(Some(val))` on leader success, `Some(None)` on leader error/drop.
type FlightState<V> = Option<Option<Arc<V>>>;

struct InFlight<V> {
    id: u64,
    tx: Arc<watch::Sender<FlightState<V>>>,
}

struct Inner<K, V> {
    generation: u64,
    next_flight_id: u64,
    entries: HashMap<K, Cached<V>>,
    in_flight: HashMap<K, InFlight<V>>,
}

impl<K, V> Default for Inner<K, V> {
    fn default() -> Self {
        Self {
            generation: 0,
            next_flight_id: 1,
            entries: HashMap::new(),
            in_flight: HashMap::new(),
        }
    }
}

pub(crate) struct SingleFlightCache<K, V> {
    ttl: Duration,
    stale_ttl: Duration,
    max_entries: usize,
    inner: Arc<Mutex<Inner<K, V>>>,
}

struct FlightGuard<K: Eq + Hash + Clone, V> {
    inner: Arc<Mutex<Inner<K, V>>>,
    key: K,
    flight_id: u64,
    tx: Arc<watch::Sender<FlightState<V>>>,
    armed: bool,
}

impl<K: Eq + Hash + Clone, V> Drop for FlightGuard<K, V> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state
            .in_flight
            .get(&self.key)
            .is_some_and(|flight| flight.id == self.flight_id)
        {
            state.in_flight.remove(&self.key);
        }
        let _ = self.tx.send(Some(None));
    }
}

fn finish_flight<K: Eq + Hash + Clone, V>(
    inner: &Arc<Mutex<Inner<K, V>>>,
    key: K,
    flight_id: u64,
    started_gen: u64,
    stale_ttl: Duration,
    max_entries: usize,
    tx: &Arc<watch::Sender<FlightState<V>>>,
    mut guard: FlightGuard<K, V>,
    result: AppResult<V>,
) -> AppResult<Arc<V>> {
    match result {
        Ok(value) => {
            let value = Arc::new(value);
            guard.armed = false;
            {
                let mut state = inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let still_active = state
                    .in_flight
                    .get(&key)
                    .is_some_and(|flight| flight.id == flight_id);
                if still_active {
                    state.in_flight.remove(&key);
                }
                if still_active && state.generation == started_gen {
                    let now = Instant::now();
                    if state.entries.len() >= max_entries {
                        state.entries.retain(|_, entry| {
                            now.saturating_duration_since(entry.stored_at) < stale_ttl
                        });
                        if state.entries.len() >= max_entries
                            && let Some(oldest) = state
                                .entries
                                .iter()
                                .min_by_key(|(_, entry)| entry.stored_at)
                                .map(|(k, _)| k.clone())
                        {
                            state.entries.remove(&oldest);
                        }
                    }
                    state.entries.insert(
                        key,
                        Cached {
                            value: Arc::clone(&value),
                            stored_at: now,
                        },
                    );
                }
            }
            let _ = tx.send(Some(Some(Arc::clone(&value))));
            Ok(value)
        }
        Err(error) => {
            // Drop guard removes in_flight and wakes waiters with None.
            drop(guard);
            Err(error)
        }
    }
}

enum FlightAction<V> {
    StaleAndRefresh {
        stale: Arc<V>,
        flight_id: u64,
        tx: Arc<watch::Sender<FlightState<V>>>,
        started_gen: u64,
    },
    Wait(watch::Receiver<FlightState<V>>),
    Lead {
        flight_id: u64,
        tx: Arc<watch::Sender<FlightState<V>>>,
        started_gen: u64,
    },
}

impl<K, V> SingleFlightCache<K, V>
where
    K: Eq + Hash + Clone + Send + Sync + 'static,
    V: Send + Sync + 'static,
{
    #[cfg(test)]
    pub(crate) fn new(ttl: Duration, max_entries: usize) -> Self {
        Self::with_stale_ttl(ttl, ttl, max_entries)
    }

    pub(crate) fn with_stale_ttl(ttl: Duration, stale_ttl: Duration, max_entries: usize) -> Self {
        Self {
            ttl,
            stale_ttl: stale_ttl.max(ttl),
            max_entries,
            inner: Arc::new(Mutex::new(Inner::default())),
        }
    }

    pub(crate) async fn get_or_fetch<F, Fut>(
        &self,
        key: K,
        force_refresh: bool,
        fetch: F,
    ) -> AppResult<Arc<V>>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = AppResult<V>> + Send + 'static,
    {
        let action = {
            let mut state = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if force_refresh {
                state.generation = state.generation.wrapping_add(1);
                state.entries.remove(&key);
                if let Some(flight) = state.in_flight.remove(&key) {
                    let _ = flight.tx.send(Some(None));
                }
                Self::join_or_lead(&mut state, &key)
            } else if let Some(cached) = state.entries.get(&key) {
                let age = cached.stored_at.elapsed();
                if age < self.ttl {
                    return Ok(Arc::clone(&cached.value));
                }
                if age < self.stale_ttl {
                    let stale = Arc::clone(&cached.value);
                    if state.in_flight.contains_key(&key) {
                        return Ok(stale);
                    }
                    let flight_id = state.next_flight_id;
                    state.next_flight_id = state.next_flight_id.wrapping_add(1);
                    let (tx, _rx) = watch::channel(None);
                    let tx = Arc::new(tx);
                    state.in_flight.insert(
                        key.clone(),
                        InFlight {
                            id: flight_id,
                            tx: Arc::clone(&tx),
                        },
                    );
                    let started_gen = state.generation;
                    FlightAction::StaleAndRefresh {
                        stale,
                        flight_id,
                        tx,
                        started_gen,
                    }
                } else {
                    state.entries.remove(&key);
                    Self::join_or_lead(&mut state, &key)
                }
            } else {
                Self::join_or_lead(&mut state, &key)
            }
        };

        match action {
            FlightAction::StaleAndRefresh {
                stale,
                flight_id,
                tx,
                started_gen,
            } => {
                let inner = Arc::clone(&self.inner);
                let stale_ttl = self.stale_ttl;
                let max_entries = self.max_entries;
                let fut = fetch();
                tokio::spawn(async move {
                    let guard = FlightGuard {
                        inner: Arc::clone(&inner),
                        key: key.clone(),
                        flight_id,
                        tx: Arc::clone(&tx),
                        armed: true,
                    };
                    let result = fut.await;
                    let _ = finish_flight(
                        &inner,
                        key,
                        flight_id,
                        started_gen,
                        stale_ttl,
                        max_entries,
                        &tx,
                        guard,
                        result,
                    );
                });
                Ok(stale)
            }
            FlightAction::Wait(mut rx) => loop {
                let outcome = rx.borrow().clone();
                if let Some(outcome) = outcome {
                    return match outcome {
                        Some(val) => Ok(val),
                        // Leader failed or was cancelled; run our own uncoalesced attempt.
                        None => fetch().await.map(Arc::new),
                    };
                }
                if rx.changed().await.is_err() {
                    return fetch().await.map(Arc::new);
                }
            },
            FlightAction::Lead {
                flight_id,
                tx,
                started_gen,
            } => {
                let guard = FlightGuard {
                    inner: Arc::clone(&self.inner),
                    key: key.clone(),
                    flight_id,
                    tx: Arc::clone(&tx),
                    armed: true,
                };
                let result = fetch().await;
                finish_flight(
                    &self.inner,
                    key,
                    flight_id,
                    started_gen,
                    self.stale_ttl,
                    self.max_entries,
                    &tx,
                    guard,
                    result,
                )
            }
        }
    }

    fn join_or_lead(state: &mut Inner<K, V>, key: &K) -> FlightAction<V> {
        if let Some(flight) = state.in_flight.get(key) {
            FlightAction::Wait(flight.tx.subscribe())
        } else {
            let flight_id = state.next_flight_id;
            state.next_flight_id = state.next_flight_id.wrapping_add(1);
            let (tx, _rx) = watch::channel(None);
            let tx = Arc::new(tx);
            state.in_flight.insert(
                key.clone(),
                InFlight {
                    id: flight_id,
                    tx: Arc::clone(&tx),
                },
            );
            FlightAction::Lead {
                flight_id,
                tx,
                started_gen: state.generation,
            }
        }
    }

    pub(crate) fn invalidate_where(&self, predicate: impl Fn(&K) -> bool) {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.generation = state.generation.wrapping_add(1);
        state.entries.retain(|key, _| !predicate(key));
        let keys: Vec<K> = state
            .in_flight
            .keys()
            .filter(|key| predicate(key))
            .cloned()
            .collect();
        for key in keys {
            if let Some(flight) = state.in_flight.remove(&key) {
                let _ = flight.tx.send(Some(None));
            }
        }
    }

    pub(crate) fn clear(&self) {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.generation = state.generation.wrapping_add(1);
        state.entries.clear();
        for (_, flight) in state.in_flight.drain() {
            let _ = flight.tx.send(Some(None));
        }
    }
}

static REPOSITORIES: LazyLock<SingleFlightCache<RepoCacheKey, Vec<Repository>>> =
    LazyLock::new(|| SingleFlightCache::with_stale_ttl(CACHE_TTL, CACHE_STALE_TTL, MAX_ENTRIES));

static INSTALLATIONS: LazyLock<SingleFlightCache<InstallationCacheKey, ()>> =
    LazyLock::new(|| SingleFlightCache::with_stale_ttl(CACHE_TTL, CACHE_STALE_TTL, MAX_ENTRIES));

static BRANCHES: LazyLock<SingleFlightCache<BranchCacheKey, RepositoryBranches>> =
    LazyLock::new(|| {
        SingleFlightCache::with_stale_ttl(BRANCHES_CACHE_TTL, BRANCHES_STALE_TTL, MAX_ENTRIES)
    });

pub(crate) async fn branches<F, Fut>(
    key: BranchCacheKey,
    force_refresh: bool,
    fetch: F,
) -> AppResult<Arc<RepositoryBranches>>
where
    F: Fn() -> Fut,
    Fut: Future<Output = AppResult<RepositoryBranches>> + Send + 'static,
{
    BRANCHES.get_or_fetch(key, force_refresh, fetch).await
}

pub(crate) async fn repositories<F, Fut>(
    key: RepoCacheKey,
    force_refresh: bool,
    fetch: F,
) -> AppResult<Arc<Vec<Repository>>>
where
    F: Fn() -> Fut,
    Fut: Future<Output = AppResult<Vec<Repository>>> + Send + 'static,
{
    REPOSITORIES.get_or_fetch(key, force_refresh, fetch).await
}

pub(crate) async fn installation_exists<F, Fut>(
    key: InstallationCacheKey,
    force_refresh: bool,
    fetch: F,
) -> AppResult<()>
where
    F: Fn() -> Fut,
    Fut: Future<Output = AppResult<()>> + Send + 'static,
{
    INSTALLATIONS
        .get_or_fetch(key, force_refresh, fetch)
        .await
        .map(|_| ())
}

/// Invalidate cached repository listings for every member in `org`.
pub(crate) fn invalidate_org(org: Uuid) {
    REPOSITORIES.invalidate_where(|key| key.org == org);
}

/// Invalidate cached repository listings for `member` across all organizations.
pub(crate) fn invalidate_member(member: Uuid) {
    REPOSITORIES.invalidate_where(|key| key.member == member);
}

/// Invalidate `member`'s cached listings of these installations only.
pub(crate) fn invalidate_member_installations(member: Uuid, installations: &[u64]) {
    if installations.is_empty() {
        return;
    }
    REPOSITORIES
        .invalidate_where(|key| key.member == member && installations.contains(&key.installation));
}

/// Invalidate cached branch listing for one repository (e.g. after seeding an empty repository).
pub(crate) fn invalidate_repository_branches(installation: u64, repository: u64) {
    BRANCHES
        .invalidate_where(|key| key.installation == installation && key.repository == repository);
}

/// Invalidate cached listings and existence checks for `installation`.
pub(crate) fn invalidate_installation(installation: u64) {
    REPOSITORIES.invalidate_where(|key| key.installation == installation);
    INSTALLATIONS.invalidate_where(|key| key.installation == installation);
    BRANCHES.invalidate_where(|key| key.installation == installation);
}

/// Clear all cached GitHub overview data (e.g. after switching GitHub App).
pub(crate) fn invalidate_all() {
    REPOSITORIES.clear();
    INSTALLATIONS.clear();
    BRANCHES.clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::AppError;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Barrier;

    fn repo(id: u64, name: &str) -> Repository {
        Repository {
            id,
            full_name: name.into(),
            default_branch: "main".into(),
            private: true,
        }
    }

    fn key(org: Uuid, installation: u64, member: Uuid) -> RepoCacheKey {
        RepoCacheKey {
            app_api: "https://api.example".into(),
            app_slug: "test-app".into(),
            org,
            installation,
            member,
        }
    }

    #[tokio::test]
    async fn coalesces_concurrent_requests_and_caches_within_ttl() {
        let cache: SingleFlightCache<RepoCacheKey, Vec<Repository>> =
            SingleFlightCache::new(Duration::from_secs(30), 64);
        let calls = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(Barrier::new(2));
        let k = key(Uuid::new_v4(), 10, Uuid::new_v4());

        let c1 = Arc::clone(&calls);
        let b1 = Arc::clone(&barrier);
        let k1 = k.clone();
        let fut1 = cache.get_or_fetch(k1, false, move || {
            let c = Arc::clone(&c1);
            let b = Arc::clone(&b1);
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                b.wait().await;
                Ok(vec![repo(1, "acme/one")])
            }
        });

        // Give leader a moment to register in-flight, then launch second caller.
        let c2 = Arc::clone(&calls);
        let k2 = k.clone();
        let fut2 = async {
            tokio::task::yield_now().await;

            cache
                .get_or_fetch(k2, false, move || {
                    let c = Arc::clone(&c2);
                    async move {
                        c.fetch_add(1, Ordering::SeqCst);
                        Ok(vec![repo(2, "acme/two")])
                    }
                })
                .await
        };

        // Release barrier once the second caller is waiting.
        let release = async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            barrier.wait().await;
        };

        let (r1, r2, ()) = tokio::join!(fut1, fut2, release);
        assert_eq!(r1.unwrap()[0].full_name, "acme/one");
        assert_eq!(r2.unwrap()[0].full_name, "acme/one");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "concurrent reads coalesce");

        // Subsequent read hits TTL cache.
        let r3 = cache
            .get_or_fetch(k.clone(), false, {
                let calls = Arc::clone(&calls);
                move || {
                    let calls = Arc::clone(&calls);
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        Ok(vec![repo(3, "acme/three")])
                    }
                }
            })
            .await
            .unwrap();
        assert_eq!(r3[0].full_name, "acme/one");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "TTL cache hit");

        // force_refresh bypasses cache and updates it.
        let r4 = cache
            .get_or_fetch(k, true, {
                let calls = Arc::clone(&calls);
                move || {
                    let calls = Arc::clone(&calls);
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        Ok(vec![repo(4, "acme/four")])
                    }
                }
            })
            .await
            .unwrap();
        assert_eq!(r4[0].full_name, "acme/four");
        assert_eq!(calls.load(Ordering::SeqCst), 2, "force_refresh re-fetches");
    }

    #[tokio::test]
    async fn isolates_entries_across_orgs_and_members() {
        let cache: SingleFlightCache<RepoCacheKey, Vec<Repository>> =
            SingleFlightCache::new(Duration::from_secs(30), 64);
        let org_a = Uuid::new_v4();
        let org_b = Uuid::new_v4();
        let user_a = Uuid::new_v4();
        let user_b = Uuid::new_v4();

        let a = cache
            .get_or_fetch(key(org_a, 7, user_a), false, || async {
                Ok(vec![repo(1, "org-a/user-a")])
            })
            .await
            .unwrap();
        let b = cache
            .get_or_fetch(key(org_a, 7, user_b), false, || async {
                Ok(vec![repo(2, "org-a/user-b")])
            })
            .await
            .unwrap();
        let c = cache
            .get_or_fetch(key(org_b, 7, user_a), false, || async {
                Ok(vec![repo(3, "org-b/user-a")])
            })
            .await
            .unwrap();

        assert_eq!(a[0].full_name, "org-a/user-a");
        assert_eq!(b[0].full_name, "org-a/user-b");
        assert_eq!(c[0].full_name, "org-b/user-a");
    }

    #[tokio::test]
    async fn never_caches_errors() {
        let cache: SingleFlightCache<RepoCacheKey, Vec<Repository>> =
            SingleFlightCache::new(Duration::from_secs(30), 64);
        let k = key(Uuid::new_v4(), 7, Uuid::new_v4());
        let calls = Arc::new(AtomicUsize::new(0));

        let err = cache
            .get_or_fetch(k.clone(), false, {
                let calls = Arc::clone(&calls);
                move || {
                    let calls = Arc::clone(&calls);
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        Err(AppError::Unavailable("github down".into()))
                    }
                }
            })
            .await;
        assert!(err.is_err());

        let ok = cache
            .get_or_fetch(k, false, {
                let calls = Arc::clone(&calls);
                move || {
                    let calls = Arc::clone(&calls);
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        Ok(vec![repo(1, "acme/recovered")])
                    }
                }
            })
            .await
            .unwrap();
        assert_eq!(ok[0].full_name, "acme/recovered");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn generation_bump_stops_stale_writeback() {
        let cache = Arc::new(SingleFlightCache::<RepoCacheKey, Vec<Repository>>::new(
            Duration::from_secs(30),
            64,
        ));
        let org = Uuid::new_v4();
        let member = Uuid::new_v4();
        let k = key(org, 7, member);
        let started = Arc::new(tokio::sync::Notify::new());
        let proceed = Arc::new(tokio::sync::Notify::new());

        let c1 = Arc::clone(&cache);
        let s = Arc::clone(&started);
        let p = Arc::clone(&proceed);
        let k1 = k.clone();
        let leader = tokio::spawn(async move {
            c1.get_or_fetch(k1, false, move || {
                let s = Arc::clone(&s);
                let p = Arc::clone(&p);
                async move {
                    s.notify_one();
                    p.notified().await;
                    Ok(vec![repo(1, "acme/stale")])
                }
            })
            .await
        });

        started.notified().await;
        cache.invalidate_where(|entry| entry.org == org);
        proceed.notify_one();
        assert_eq!(leader.await.unwrap().unwrap()[0].full_name, "acme/stale");

        // Cache must NOT have stored the stale value from before invalidation.
        let fresh = cache
            .get_or_fetch(k, false, || async { Ok(vec![repo(2, "acme/fresh")]) })
            .await
            .unwrap();
        assert_eq!(fresh[0].full_name, "acme/fresh");
    }

    #[tokio::test]
    async fn ttl_expiry_refetches() {
        let cache: SingleFlightCache<RepoCacheKey, Vec<Repository>> =
            SingleFlightCache::new(Duration::from_millis(20), 64);
        let k = key(Uuid::new_v4(), 7, Uuid::new_v4());

        let first = cache
            .get_or_fetch(k.clone(), false, || async { Ok(vec![repo(1, "acme/v1")]) })
            .await
            .unwrap();
        assert_eq!(first[0].full_name, "acme/v1");

        tokio::time::sleep(Duration::from_millis(35)).await;

        let second = cache
            .get_or_fetch(k, false, || async { Ok(vec![repo(2, "acme/v2")]) })
            .await
            .unwrap();
        assert_eq!(second[0].full_name, "acme/v2");
    }

    #[tokio::test]
    async fn branch_cache_reuses_entries_and_invalidates_by_repository() {
        let key = BranchCacheKey {
            app_api: format!("https://api.branch-cache-test.{}", Uuid::new_v4()),
            app_slug: "test-app".into(),
            installation: 77,
            repository: 88,
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let fetch = |branch: &'static str| {
            let calls = Arc::clone(&calls);
            move || {
                let calls = Arc::clone(&calls);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(RepositoryBranches {
                        branches: vec![branch.into()],
                        default_branch: branch.into(),
                        empty: false,
                    })
                }
            }
        };

        let first = branches(key.clone(), false, fetch("main")).await.unwrap();
        assert_eq!(first.branches, vec!["main"]);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let cached = branches(key.clone(), false, fetch("develop"))
            .await
            .unwrap();
        assert_eq!(
            cached.branches,
            vec!["main"],
            "second read hits 60s TTL cache"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        invalidate_repository_branches(77, 88);

        let refreshed = branches(key, false, fetch("develop")).await.unwrap();
        assert_eq!(refreshed.branches, vec!["develop"]);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    /// Makes everything `cache` holds older than its fresh time.
    fn expire<K, V>(cache: &SingleFlightCache<K, V>) {
        for entry in cache.inner.lock().unwrap().entries.values_mut() {
            entry.stored_at -= cache.ttl;
        }
    }

    /// Waits until the background refresh has ended.
    async fn refreshed<K, V>(cache: &SingleFlightCache<K, V>) {
        tokio::time::timeout(Duration::from_secs(30), async {
            while !cache.inner.lock().unwrap().in_flight.is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("a background refresh leaves nothing in flight when it ends");
    }

    #[tokio::test]
    async fn swr_returns_stale_immediately_deduplicates_and_respects_force_refresh_and_invalidation()
     {
        use futures::FutureExt;
        // Long enough that nothing expires unless the test says so (`expire`).
        let cache: SingleFlightCache<RepoCacheKey, Vec<Repository>> =
            SingleFlightCache::with_stale_ttl(
                Duration::from_secs(60),
                Duration::from_secs(60 * 60),
                64,
            );
        let org = Uuid::new_v4();
        let member = Uuid::new_v4();
        let k = key(org, 42, member);
        let calls = Arc::new(AtomicUsize::new(0));

        // 1. Cold miss loads v1.
        let v1 = cache
            .get_or_fetch(k.clone(), false, {
                let calls = Arc::clone(&calls);
                move || {
                    let calls = Arc::clone(&calls);
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        Ok(vec![repo(1, "acme/v1")])
                    }
                }
            })
            .await
            .unwrap();
        assert_eq!(v1[0].full_name, "acme/v1");
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // 2. Stale reads while GitHub has not answered the refresh: each gets v1 without a
        //    single wait.
        expire(&cache);
        let answer = Arc::new(tokio::sync::Notify::new());
        for _ in 0..4 {
            let (calls, answer) = (Arc::clone(&calls), Arc::clone(&answer));
            let stale = cache
                .get_or_fetch(k.clone(), false, move || {
                    let (calls, answer) = (Arc::clone(&calls), Arc::clone(&answer));
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        answer.notified().await;
                        Ok(vec![repo(2, "acme/v2")])
                    }
                })
                .now_or_never()
                .expect("a stale hit must not wait for anything")
                .unwrap();
            assert_eq!(stale[0].full_name, "acme/v1");
            // Lets a refresh this read started reach GitHub.
            tokio::task::yield_now().await;
        }

        // 3. GitHub answers: there was one refresh, and the cache serves v2.
        answer.notify_one();
        refreshed(&cache).await;
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "singleflight deduplicates stale refreshes"
        );
        let v2 = cache
            .get_or_fetch(k.clone(), false, || async {
                Ok(vec![repo(99, "acme/unused")])
            })
            .await
            .unwrap();
        assert_eq!(v2[0].full_name, "acme/v2");

        // 4. Explicit force_refresh bypasses stale/fresh cache and blocks for v3.
        expire(&cache);
        let v3 = cache
            .get_or_fetch(k.clone(), true, {
                let calls = Arc::clone(&calls);
                move || {
                    let calls = Arc::clone(&calls);
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        Ok(vec![repo(3, "acme/v3")])
                    }
                }
            })
            .await
            .unwrap();
        assert_eq!(v3[0].full_name, "acme/v3");
        assert_eq!(calls.load(Ordering::SeqCst), 3);

        // 5. Invalidation clears the entry so next read is a blocking miss.
        cache.invalidate_where(|entry| entry.org == org);
        let v4 = cache
            .get_or_fetch(k, false, {
                let calls = Arc::clone(&calls);
                move || {
                    let calls = Arc::clone(&calls);
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        Ok(vec![repo(4, "acme/v4")])
                    }
                }
            })
            .await
            .unwrap();
        assert_eq!(v4[0].full_name, "acme/v4");
        assert_eq!(calls.load(Ordering::SeqCst), 4);
    }
}
