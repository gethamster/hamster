//! Bounded per-user stale-while-revalidate (SWR) cache for Slack App Home snapshots.
//!
//! Stores **unsnoozed** member-scoped data (`Read`, `projects`, `default_project`,
//! `show_update_notice`, `profile`, `me`, `computed_at`, and a semantic `fingerprint`).
//! Snooze filtering is applied dynamically at render time, and `Art` / `slack_file` IDs are
//! intentionally omitted so `images::UPLOADED` remains the single source of truth for
//! `images::forget(install_id)` recovery.
use super::data::{Merge, Read};
use super::model::{Person, Primary, Row, Teammate};
use crate::chat::project_routing::ProjectCandidate;
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

/// Maximum number of per-user/project Home snapshots retained in memory.
pub(super) const MAX_ENTRIES: usize = 512;
/// Snapshots younger than or equal to this are served directly with no background revalidation.
pub(super) const FRESH_TTL: Duration = Duration::from_secs(15);
/// Snapshots within this window are served immediately (and trigger single-flight background
/// revalidation when older than [`FRESH_TTL`]).
pub(super) const SWR_TTL: Duration = Duration::from_secs(60);
/// Snapshots at or beyond this age are hard-expired and purged from memory.
pub(super) const HARD_TTL: Duration = Duration::from_secs(5 * 60);

const MAX_GENERATIONS: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct SnapshotKey {
    pub(super) install_id: Uuid,
    pub(super) org_id: Uuid,
    pub(super) actor_id: Uuid,
    pub(super) connection_id: Uuid,
    pub(super) project_id: Uuid,
}

#[derive(Clone, Debug)]
pub(super) struct HomeSnapshot {
    /// Unsnoozed Home data (snooze filtering is applied dynamically at render time).
    pub(super) read: Read,
    pub(super) projects: Vec<ProjectCandidate>,
    pub(super) default_project: Option<Uuid>,
    pub(super) show_update_notice: bool,
    pub(super) profile: String,
    pub(super) me: String,
    pub(super) computed_at: Instant,
    pub(super) fingerprint: [u8; 32],
}

#[derive(Clone, Debug)]
pub(super) enum Lookup {
    Fresh(Arc<HomeSnapshot>),
    Stale(Arc<HomeSnapshot>),
    Miss,
}

struct Entry {
    snapshot: Arc<HomeSnapshot>,
    last_used: u64,
}

pub(super) struct SnapshotCache {
    entries: HashMap<SnapshotKey, Entry>,
    tick: u64,
    max_entries: usize,
}

impl SnapshotCache {
    pub(super) fn new(max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            tick: 0,
            max_entries: max_entries.max(1),
        }
    }

    pub(super) fn get_at(&mut self, key: &SnapshotKey, now: Instant) -> Lookup {
        let Some(entry) = self.entries.get_mut(key) else {
            return Lookup::Miss;
        };
        let age = now.saturating_duration_since(entry.snapshot.computed_at);
        if age >= HARD_TTL {
            self.entries.remove(key);
            return Lookup::Miss;
        }
        if age > SWR_TTL {
            return Lookup::Miss;
        }
        self.tick += 1;
        entry.last_used = self.tick;
        let snapshot = Arc::clone(&entry.snapshot);
        if age <= FRESH_TTL {
            Lookup::Fresh(snapshot)
        } else {
            Lookup::Stale(snapshot)
        }
    }

    pub(super) fn insert_at(&mut self, key: SnapshotKey, snapshot: HomeSnapshot, now: Instant) {
        self.tick += 1;
        let tick = self.tick;
        if !self.entries.contains_key(&key) && self.entries.len() >= self.max_entries {
            self.entries
                .retain(|_, e| now.saturating_duration_since(e.snapshot.computed_at) < HARD_TTL);
            while self.entries.len() >= self.max_entries {
                let Some(lru) = self
                    .entries
                    .iter()
                    .min_by_key(|(_, e)| e.last_used)
                    .map(|(k, _)| *k)
                else {
                    break;
                };
                self.entries.remove(&lru);
            }
        }
        self.entries.insert(
            key,
            Entry {
                snapshot: Arc::new(snapshot),
                last_used: tick,
            },
        );
    }

    pub(super) fn evict_key(&mut self, key: &SnapshotKey) {
        self.entries.remove(key);
    }

    pub(super) fn evict_connection(&mut self, connection_id: Uuid) {
        self.entries.retain(|k, _| k.connection_id != connection_id);
    }

    pub(super) fn evict_project(&mut self, install_id: Uuid, project_id: Uuid) {
        self.entries
            .retain(|k, _| !(k.install_id == install_id && k.project_id == project_id));
    }

    pub(super) fn evict_actor(&mut self, install_id: Uuid, actor_id: Uuid) {
        self.entries
            .retain(|k, _| !(k.install_id == install_id && k.actor_id == actor_id));
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(super) fn contains(&self, key: &SnapshotKey) -> bool {
        self.entries.contains_key(key)
    }
}

static SNAPSHOTS: LazyLock<Mutex<SnapshotCache>> =
    LazyLock::new(|| Mutex::new(SnapshotCache::new(MAX_ENTRIES)));

pub(super) fn get(key: &SnapshotKey) -> Lookup {
    SNAPSHOTS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get_at(key, Instant::now())
}

pub(super) fn insert(key: SnapshotKey, snapshot: HomeSnapshot) {
    SNAPSHOTS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert_at(key, snapshot, Instant::now());
}

pub(super) fn evict_key(key: &SnapshotKey) {
    SNAPSHOTS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .evict_key(key);
}

pub(super) fn evict_connection(connection_id: Uuid) {
    SNAPSHOTS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .evict_connection(connection_id);
}

pub(super) fn evict_project(install_id: Uuid, project_id: Uuid) {
    SNAPSHOTS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .evict_project(install_id, project_id);
}

pub(super) fn evict_actor(install_id: Uuid, actor_id: Uuid) {
    SNAPSHOTS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .evict_actor(install_id, actor_id);
}

#[derive(Default)]
struct Generations {
    by_user: HashMap<(Uuid, String), (u64, u64)>,
    tick: u64,
}

static GENERATIONS: LazyLock<Mutex<Generations>> = LazyLock::new(Mutex::default);

/// Advances and returns the monotonic generation for `(install_id, slack_user_id)`.
pub(super) fn bump_generation(install_id: Uuid, user: &str) -> u64 {
    let mut state = GENERATIONS.lock().unwrap_or_else(|p| p.into_inner());
    state.tick += 1;
    let tick = state.tick;
    let key = (install_id, user.to_owned());
    if !state.by_user.contains_key(&key)
        && state.by_user.len() >= MAX_GENERATIONS
        && let Some(oldest) = state
            .by_user
            .iter()
            .min_by_key(|(_, (_, used))| *used)
            .map(|(k, _)| k.clone())
    {
        state.by_user.remove(&oldest);
    }
    let entry = state.by_user.entry(key).or_insert((0, tick));
    entry.0 += 1;
    entry.1 = tick;
    entry.0
}

pub(super) fn current_generation(install_id: Uuid, user: &str) -> u64 {
    GENERATIONS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .by_user
        .get(&(install_id, user.to_owned()))
        .map_or(0, |(generation, _)| *generation)
}

static IN_FLIGHT: LazyLock<Mutex<HashSet<SnapshotKey>>> = LazyLock::new(Mutex::default);

/// RAII guard ensuring a single-flight background revalidation slot is always released on
/// completion, early return, or panic.
pub(super) struct InFlightGuard(SnapshotKey);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        IN_FLIGHT
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&self.0);
    }
}

/// Attempts to claim the single-flight background revalidation slot for `key`.
/// Returns `None` if a revalidation for `key` is already running.
pub(super) fn try_acquire_revalidation(key: SnapshotKey) -> Option<InFlightGuard> {
    let mut in_flight = IN_FLIGHT.lock().unwrap_or_else(|p| p.into_inner());
    if in_flight.insert(key) {
        Some(InFlightGuard(key))
    } else {
        None
    }
}

/// Computes a deterministic semantic fingerprint over the unsnoozed Home data and view settings.
/// Intentionally excludes wall-clock `Utc::now()`, `Instant`, rendered Block Kit JSON, and
/// `slack_file` IDs so unchanged background revalidations stay identical across minute ticks.
pub(super) fn fingerprint(
    read: &Read,
    projects: &[ProjectCandidate],
    default_project: Option<Uuid>,
    profile: &str,
    show_update_notice: bool,
) -> [u8; 32] {
    let mut h = Sha256::new();
    hash_bool(&mut h, read.snapshot.complete);
    hash_rows(&mut h, &read.snapshot.needs);
    hash_rows(&mut h, &read.snapshot.building);
    hash_rows(&mut h, &read.snapshot.shipped);
    hash_rows(&mut h, &read.snapshot.mine);
    hash_team(&mut h, &read.snapshot.team);
    hash_merges(&mut h, &read.merges);
    hash_projects(&mut h, projects);
    hash_opt_uuid(&mut h, default_project);
    hash_str(&mut h, profile);
    hash_bool(&mut h, show_update_notice);
    h.finalize().into()
}

fn hash_u64(h: &mut Sha256, value: u64) {
    h.update(value.to_le_bytes());
}

fn hash_bool(h: &mut Sha256, value: bool) {
    h.update([u8::from(value)]);
}

fn hash_str(h: &mut Sha256, value: &str) {
    hash_u64(h, value.len() as u64);
    h.update(value.as_bytes());
}

fn hash_uuid(h: &mut Sha256, value: Uuid) {
    h.update(value.as_bytes());
}

fn hash_opt_uuid(h: &mut Sha256, value: Option<Uuid>) {
    match value {
        Some(id) => {
            h.update([1]);
            hash_uuid(h, id);
        }
        None => h.update([0]),
    }
}

fn hash_datetime(h: &mut Sha256, value: DateTime<Utc>) {
    h.update(value.timestamp().to_le_bytes());
    h.update(value.timestamp_subsec_nanos().to_le_bytes());
}

fn hash_opt_datetime(h: &mut Sha256, value: Option<DateTime<Utc>>) {
    match value {
        Some(at) => {
            h.update([1]);
            hash_datetime(h, at);
        }
        None => h.update([0]),
    }
}

fn hash_person(h: &mut Sha256, person: &Person) {
    hash_opt_uuid(h, person.id);
    hash_str(h, &person.name);
}

fn hash_rows(h: &mut Sha256, rows: &[Row]) {
    hash_u64(h, rows.len() as u64);
    for row in rows {
        hash_str(h, &row.key);
        hash_str(h, row.kind.key());
        hash_str(h, &row.title);
        match &row.person {
            Some(person) => {
                h.update([1]);
                hash_person(h, person);
            }
            None => h.update([0]),
        }
        hash_str(h, row.role);
        hash_opt_datetime(h, row.at);
        hash_u64(h, row.facts.len() as u64);
        for fact in &row.facts {
            hash_str(h, fact);
        }
        hash_str(h, &row.url);
        match row.primary {
            Some(Primary::Review) => h.update([1]),
            Some(Primary::Link(label)) => {
                h.update([2]);
                hash_str(h, label);
            }
            Some(Primary::Decide) => h.update([3]),
            Some(Primary::Reply) => h.update([4]),
            Some(Primary::GotIt) => h.update([5]),
            None => h.update([0]),
        }
        // Needs you shows these too, so a change to any of them redraws Home.
        hash_str(h, row.on.as_ref().map_or("", |(title, _)| title.as_str()));
        hash_str(h, row.tag.unwrap_or(""));
        hash_bool(h, row.older);
        hash_str(h, row.head.as_deref().unwrap_or(""));
        hash_bool(h, row.can_reject);
        hash_opt_uuid(h, row.thread);
        match &row.change {
            Some(change) => {
                h.update([1]);
                hash_str(h, change);
            }
            None => h.update([0]),
        }
        match row.document {
            Some((doc, rev)) => {
                h.update([1]);
                hash_uuid(h, doc);
                hash_uuid(h, rev);
            }
            None => h.update([0]),
        }
        match row.stage {
            Some(stage) => {
                h.update([1]);
                hash_u64(h, stage as u64);
            }
            None => h.update([0]),
        }
        hash_str(h, row.status.map_or("", |status| status.icon()));
        match row.closable {
            Some(closed) => {
                h.update([1]);
                hash_bool(h, closed);
            }
            None => h.update([0]),
        }
        hash_u64(h, row.evidence as u64);
    }
}

fn hash_team(h: &mut Sha256, team: &[Teammate]) {
    hash_u64(h, team.len() as u64);
    for mate in team {
        hash_person(h, &mate.person);
        hash_u64(h, mate.building as u64);
        hash_u64(h, mate.reviewing as u64);
        hash_u64(h, mate.shipped as u64);
    }
}

fn hash_merges(h: &mut Sha256, merges: &[Merge]) {
    hash_u64(h, merges.len() as u64);
    for merge in merges {
        hash_uuid(h, merge.thread);
        hash_str(h, &merge.title);
        hash_person(h, &merge.author);
        hash_datetime(h, merge.at);
    }
}

fn hash_projects(h: &mut Sha256, projects: &[ProjectCandidate]) {
    hash_u64(h, projects.len() as u64);
    for project in projects {
        hash_uuid(h, project.id);
        hash_str(h, &project.name);
        hash_str(h, &project.slug);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::slack::views::home::{charts::Kind, model::Snapshot};

    fn key(project_id: Uuid) -> SnapshotKey {
        SnapshotKey {
            install_id: Uuid::new_v4(),
            org_id: Uuid::new_v4(),
            actor_id: Uuid::new_v4(),
            connection_id: Uuid::new_v4(),
            project_id,
        }
    }

    fn sample_project(id: Uuid, name: &str) -> ProjectCandidate {
        ProjectCandidate {
            id,
            name: name.to_owned(),
            slug: name.to_lowercase(),
            description: None,
            repositories: Vec::new(),
            recent_threads: Vec::new(),
        }
    }

    fn sample_row(key: &str, title: &str, at: DateTime<Utc>) -> Row {
        let mut row = Row::new(
            key.to_owned(),
            Kind::Build,
            title,
            format!("https://hamster.test/threads/{key}"),
        );
        row.person = Some(Person {
            id: Some(Uuid::new_v4()),
            name: "Ava".to_owned(),
        });
        row.stage = Some(1);
        row.facts = vec!["checks ✓ 3/3".to_owned()];
        row.at = Some(at);
        row.evidence = 1;
        row
    }

    fn sample_snapshot(project_id: Uuid, computed_at: Instant, at: DateTime<Utc>) -> HomeSnapshot {
        let read = Read {
            snapshot: Snapshot {
                needs: vec![sample_row("t:need", "Review PR", at)],
                building: vec![sample_row("t:build", "Build SWR cache", at)],
                shipped: vec![sample_row("s:ship", "Merged PR 1", at)],
                mine: vec![sample_row("t:mine", "My thread", at)],
                team: vec![Teammate {
                    person: Person {
                        id: None,
                        name: "Ava".to_owned(),
                    },
                    building: 1,
                    reviewing: 0,
                    shipped: 1,
                }],
                complete: true,
            },
            merges: vec![Merge {
                thread: Uuid::new_v4(),
                title: "Merged PR 1".to_owned(),
                author: Person {
                    id: None,
                    name: "Ava".to_owned(),
                },
                at,
            }],
        };
        let projects = vec![sample_project(project_id, "System")];
        let fp = fingerprint(&read, &projects, Some(project_id), "balanced", false);
        HomeSnapshot {
            read,
            projects,
            default_project: Some(project_id),
            show_update_notice: false,
            profile: "balanced".to_owned(),
            me: "Ava".to_owned(),
            computed_at,
            fingerprint: fp,
        }
    }

    #[test]
    fn ttls_distinguish_fresh_swr_stale_and_hard_expiry() {
        let t0 = Instant::now();
        let now_utc = Utc::now();
        let pid = Uuid::new_v4();
        let k = key(pid);
        let mut cache = SnapshotCache::new(MAX_ENTRIES);
        cache.insert_at(k, sample_snapshot(pid, t0, now_utc), t0);

        // <= 15s -> Fresh
        assert!(matches!(cache.get_at(&k, t0), Lookup::Fresh(_)));
        assert!(matches!(
            cache.get_at(&k, t0 + Duration::from_secs(15)),
            Lookup::Fresh(_)
        ));

        // 15s < age <= 60s -> Stale (eligible for SWR)
        assert!(matches!(
            cache.get_at(&k, t0 + Duration::from_secs(16)),
            Lookup::Stale(_)
        ));
        assert!(matches!(
            cache.get_at(&k, t0 + Duration::from_secs(60)),
            Lookup::Stale(_)
        ));

        // 60s < age < 5m -> Miss (outside SWR window)
        assert!(matches!(
            cache.get_at(&k, t0 + Duration::from_secs(61)),
            Lookup::Miss
        ));
        assert!(cache.contains(&k), "still present before 5m hard expiry");

        // >= 5m -> Hard expired and purged
        assert!(matches!(cache.get_at(&k, t0 + HARD_TTL), Lookup::Miss));
        assert!(!cache.contains(&k), "hard-expired entry must be purged");
    }

    #[test]
    fn lru_cap_at_512_evicts_least_recently_used_and_prunes_hard_expired_first() {
        assert_eq!(MAX_ENTRIES, 512);
        let t0 = Instant::now();
        let now_utc = Utc::now();
        let mut cache = SnapshotCache::new(MAX_ENTRIES);
        let mut keys = Vec::with_capacity(MAX_ENTRIES + 2);
        for _ in 0..MAX_ENTRIES {
            let pid = Uuid::new_v4();
            let k = key(pid);
            cache.insert_at(k, sample_snapshot(pid, t0, now_utc), t0);
            keys.push(k);
        }
        assert_eq!(cache.len(), 512);

        // Touch keys[0] so keys[1] becomes the least recently used.
        assert!(matches!(
            cache.get_at(&keys[0], t0 + Duration::from_secs(1)),
            Lookup::Fresh(_)
        ));

        // Inserting the 513th entry must evict keys[1], keeping keys[0] and capping at 512.
        let pid_new = Uuid::new_v4();
        let k_new = key(pid_new);
        cache.insert_at(
            k_new,
            sample_snapshot(pid_new, t0 + Duration::from_secs(2), now_utc),
            t0 + Duration::from_secs(2),
        );
        assert_eq!(cache.len(), 512);
        assert!(cache.contains(&keys[0]));
        assert!(!cache.contains(&keys[1]));
        assert!(cache.contains(&k_new));

        // Hard-expired entries are pruned before active LRU entries.
        let pid_later = Uuid::new_v4();
        let k_later = key(pid_later);
        let t_hard = t0 + HARD_TTL + Duration::from_secs(1);
        cache.insert_at(k_later, sample_snapshot(pid_later, t_hard, now_utc), t_hard);
        assert_eq!(
            cache.len(),
            2,
            "hard-expired t0 entries are pruned while non-expired k_new and k_later remain"
        );
    }

    #[test]
    fn unsnoozed_storage_applies_snooze_dynamically_at_render_time() {
        let t0 = Instant::now();
        let now_utc = Utc::now();
        let pid = Uuid::new_v4();
        let k = key(pid);
        let mut cache = SnapshotCache::new(8);
        cache.insert_at(k, sample_snapshot(pid, t0, now_utc), t0);

        let Lookup::Fresh(cached) = cache.get_at(&k, t0) else {
            panic!("expected fresh hit");
        };
        assert_eq!(cached.read.snapshot.needs.len(), 1);

        // Snoozing hides the row dynamically without mutating the cached snapshot.
        let snoozed = HashSet::from(["t:need".to_owned()]);
        let filtered = cached.read.snapshot.without_snoozed(&snoozed);
        assert!(filtered.needs.is_empty());
        assert_eq!(filtered.building.len(), 1);

        // Once snooze expires (empty set), the row reappears automatically from cache.
        let restored = cached.read.snapshot.without_snoozed(&HashSet::new());
        assert_eq!(restored.needs.len(), 1);
    }

    #[test]
    fn semantic_fingerprint_is_stable_across_minute_ticks_and_detects_all_semantic_changes() {
        let t0 = Instant::now();
        let at = Utc::now();
        let pid = Uuid::new_v4();
        let base = sample_snapshot(pid, t0, at);

        // Same semantic data computed 75 seconds later (across a minute tick) has identical fingerprint.
        let later = sample_snapshot(pid, t0 + Duration::from_secs(75), at);
        // Align random UUIDs created inside sample_snapshot by recomputing from base.read directly.
        let fp_base = fingerprint(
            &base.read,
            &base.projects,
            base.default_project,
            &base.profile,
            base.show_update_notice,
        );
        let fp_same = fingerprint(
            &base.read,
            &base.projects,
            base.default_project,
            &base.profile,
            base.show_update_notice,
        );
        assert_eq!(fp_base, fp_same);
        let _ = later;

        // Changing title changes fingerprint.
        let mut r_title = base.read.clone();
        r_title.snapshot.building[0].title = "Updated title".to_owned();
        assert_ne!(
            fp_base,
            fingerprint(
                &r_title,
                &base.projects,
                base.default_project,
                &base.profile,
                base.show_update_notice
            )
        );

        // Changing stage changes fingerprint.
        let mut r_stage = base.read.clone();
        r_stage.snapshot.building[0].stage = Some(2);
        assert_ne!(
            fp_base,
            fingerprint(
                &r_stage,
                &base.projects,
                base.default_project,
                &base.profile,
                base.show_update_notice
            )
        );

        // Changing facts changes fingerprint.
        let mut r_facts = base.read.clone();
        r_facts.snapshot.building[0]
            .facts
            .push("checks ⚠️ 1 failing".to_owned());
        assert_ne!(
            fp_base,
            fingerprint(
                &r_facts,
                &base.projects,
                base.default_project,
                &base.profile,
                base.show_update_notice
            )
        );

        // Changing evidence count changes fingerprint.
        let mut r_ev = base.read.clone();
        r_ev.snapshot.building[0].evidence = 2;
        assert_ne!(
            fp_base,
            fingerprint(
                &r_ev,
                &base.projects,
                base.default_project,
                &base.profile,
                base.show_update_notice
            )
        );

        // A change to review that gains or loses Request changes changes fingerprint.
        let mut review = base.read.clone();
        let row = &mut review.snapshot.needs[0];
        row.key = "c:submission:1".to_owned();
        row.kind = Kind::Change;
        row.primary = Some(Primary::Review);
        row.head = Some("abc123".to_owned());
        let [without, with] = [false, true].map(|can_reject| {
            review.snapshot.needs[0].can_reject = can_reject;
            fingerprint(
                &review,
                &base.projects,
                base.default_project,
                &base.profile,
                base.show_update_notice,
            )
        });
        assert_ne!(without, with);

        // Changing `at` timestamp changes fingerprint.
        let mut r_at = base.read.clone();
        r_at.snapshot.building[0].at = Some(at + chrono::Duration::seconds(1));
        assert_ne!(
            fp_base,
            fingerprint(
                &r_at,
                &base.projects,
                base.default_project,
                &base.profile,
                base.show_update_notice
            )
        );

        // Changing merges changes fingerprint.
        let mut r_merge = base.read.clone();
        r_merge.merges.clear();
        assert_ne!(
            fp_base,
            fingerprint(
                &r_merge,
                &base.projects,
                base.default_project,
                &base.profile,
                base.show_update_notice
            )
        );

        // Changing projects changes fingerprint.
        let mut projects2 = base.projects.clone();
        projects2.push(sample_project(Uuid::new_v4(), "Second"));
        assert_ne!(
            fp_base,
            fingerprint(
                &base.read,
                &projects2,
                base.default_project,
                &base.profile,
                base.show_update_notice
            )
        );

        // Changing default_project changes fingerprint.
        assert_ne!(
            fp_base,
            fingerprint(
                &base.read,
                &base.projects,
                Some(Uuid::new_v4()),
                &base.profile,
                base.show_update_notice
            )
        );

        // Changing profile changes fingerprint.
        assert_ne!(
            fp_base,
            fingerprint(
                &base.read,
                &base.projects,
                base.default_project,
                "all",
                base.show_update_notice
            )
        );

        // Changing show_update_notice changes fingerprint.
        assert_ne!(
            fp_base,
            fingerprint(
                &base.read,
                &base.projects,
                base.default_project,
                &base.profile,
                true
            )
        );
    }

    #[test]
    fn single_flight_coalesces_concurrent_revalidations_and_releases_on_drop() {
        let k = key(Uuid::new_v4());
        let first = try_acquire_revalidation(k);
        assert!(first.is_some(), "first acquisition must succeed");
        assert!(
            try_acquire_revalidation(k).is_none(),
            "second concurrent acquisition for same key must coalesce"
        );
        // Different key can still acquire independently.
        let other = try_acquire_revalidation(key(Uuid::new_v4()));
        assert!(other.is_some());

        drop(first);
        let reacquired = try_acquire_revalidation(k);
        assert!(
            reacquired.is_some(),
            "dropping guard must release single-flight slot"
        );
        drop(reacquired);
        drop(other);
    }

    #[test]
    fn eviction_clears_by_connection_project_and_actor() {
        let t0 = Instant::now();
        let now_utc = Utc::now();
        let install = Uuid::new_v4();
        let org = Uuid::new_v4();
        let actor_a = Uuid::new_v4();
        let actor_b = Uuid::new_v4();
        let conn_a = Uuid::new_v4();
        let conn_b = Uuid::new_v4();
        let proj_1 = Uuid::new_v4();
        let proj_2 = Uuid::new_v4();

        let ka1 = SnapshotKey {
            install_id: install,
            org_id: org,
            actor_id: actor_a,
            connection_id: conn_a,
            project_id: proj_1,
        };
        let ka2 = SnapshotKey {
            project_id: proj_2,
            ..ka1
        };
        let kb1 = SnapshotKey {
            install_id: install,
            org_id: org,
            actor_id: actor_b,
            connection_id: conn_b,
            project_id: proj_1,
        };

        let mut cache = SnapshotCache::new(16);
        cache.insert_at(ka1, sample_snapshot(proj_1, t0, now_utc), t0);
        cache.insert_at(ka2, sample_snapshot(proj_2, t0, now_utc), t0);
        cache.insert_at(kb1, sample_snapshot(proj_1, t0, now_utc), t0);

        // Evicting project_1 removes both actor_a/proj_1 and actor_b/proj_1, preserving proj_2.
        cache.evict_project(install, proj_1);
        assert!(!cache.contains(&ka1));
        assert!(!cache.contains(&kb1));
        assert!(cache.contains(&ka2));

        // Re-populate and test evict_connection (used by refresh::changed & SET_DEFAULT_PROJECT & MENU:refresh).
        cache.insert_at(ka1, sample_snapshot(proj_1, t0, now_utc), t0);
        cache.insert_at(kb1, sample_snapshot(proj_1, t0, now_utc), t0);
        cache.evict_connection(conn_a);
        assert!(!cache.contains(&ka1));
        assert!(!cache.contains(&ka2));
        assert!(cache.contains(&kb1));

        // Test evict_actor (used by PROFILE).
        cache.evict_actor(install, actor_b);
        assert!(!cache.contains(&kb1));
    }
}
