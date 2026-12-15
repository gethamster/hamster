//! Thread and change hits for `projects.search`: ranked by how many of the query's topic
//! words they hold, and optionally limited to records changed since a time.
//!
//! A record needs one topic word, not all of them. A question such as "onboarding first run
//! guide agent kit" names several topics at once; requiring every word returned nothing, and
//! Chief then retried word after word (about 40 searches on one Slack ask, 2026-12-14). Hits
//! holding more of the words rank first, then hits with them in the title, then the home
//! project, then the newest.
//!
//! Only projects every reader may open are searched. Candidates are taken a page at a time in
//! rank order before the per-thread permission check, so a broad word never makes the check run
//! over the whole organization; when threads the reader may not open fill a page, the next page
//! is checked too, up to [`MAX_PAGES`], so private work cannot crowd out what the reader may see.

use super::{
    ExecutionContext,
    projects::{AllowedProject, AllowedProjects},
    workspace,
};
use crate::{AppState, error::AppResult};
use chrono::{DateTime, Utc};
use sqlx::Row;
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, HashSet},
};
use uuid::Uuid;

/// Words too common to tell records apart; dropped unless they are all the query has.
const COMMON_WORDS: [&str; 22] = [
    "the", "and", "for", "with", "from", "that", "this", "what", "which", "about", "into", "our",
    "your", "all", "any", "are", "was", "were", "has", "have", "its", "how",
];

/// What a thread or change search looks for: topic words as escaped `LIKE` patterns, and an
/// optional lower bound on the record's last change.
pub(super) struct RecordQuery {
    patterns: Vec<String>,
    since: Option<DateTime<Utc>>,
}

impl RecordQuery {
    /// Topic words of `query`, lowercased and without duplicates. Short and common words are
    /// dropped when the query has other words, because they match almost every record.
    pub(super) fn new(query: &str, since: Option<DateTime<Utc>>) -> AppResult<Self> {
        let words: Vec<String> = query
            .split(|c: char| c.is_whitespace() || matches!(c, '/' | ',' | ';' | '(' | ')' | '"'))
            .map(|word| {
                word.trim_matches(|c: char| !c.is_alphanumeric())
                    .to_lowercase()
            })
            .filter(|word| !word.is_empty())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let telling: Vec<&String> = words
            .iter()
            .filter(|word| word.chars().count() >= 3 && !COMMON_WORDS.contains(&word.as_str()))
            .collect();
        let kept = if telling.is_empty() {
            words.join(" ")
        } else {
            telling
                .iter()
                .map(|word| word.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        };
        Ok(Self {
            patterns: workspace::search_patterns(&kept)?,
            since,
        })
    }

    /// Whether the search can return anything: it needs topic words or a time bound.
    pub(super) fn is_empty(&self) -> bool {
        self.patterns.is_empty() && self.since.is_none()
    }
}

/// A thread hit for `projects.search`.
pub(super) struct ThreadHit {
    pub(super) id: Uuid,
    pub(super) project_id: Uuid,
    pub(super) title: String,
    pub(super) snippet: String,
    pub(super) updated_at: DateTime<Utc>,
}

/// A Built-in Git change hit for `projects.search`. `merged_at` is set for a merged change: the
/// last update a merge stamps, not the approval, which may be days earlier.
pub(super) struct ChangeHit {
    pub(super) id: Uuid,
    pub(super) project_id: Uuid,
    pub(super) thread_id: Uuid,
    pub(super) title: String,
    pub(super) snippet: String,
    pub(super) state: String,
    pub(super) source_branch: String,
    pub(super) created_at: DateTime<Utc>,
    pub(super) updated_at: DateTime<Utc>,
    pub(super) merged_at: Option<DateTime<Utc>>,
}

/// Rank key: more topic words first, then more of them in the title, then the home project,
/// then the newest, then the id so ties are stable.
type Rank = (
    Reverse<i64>,
    Reverse<i64>,
    bool,
    Reverse<DateTime<Utc>>,
    Uuid,
);

/// Most candidate pages checked for one kind, so a search stays bounded.
const MAX_PAGES: i64 = 4;

/// Candidates per page.
fn page_size(limit: usize) -> i64 {
    (limit * 4).clamp(limit, 100) as i64
}

/// The best `limit` hits gathered from candidate pages read in rank order. Pages are read until
/// more than `limit` hits are found, a page comes back short, or [`MAX_PAGES`] are read.
struct Ranked<T> {
    limit: usize,
    hits: Vec<(Rank, T)>,
    more: bool,
}

impl<T> Ranked<T> {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            hits: Vec::new(),
            more: false,
        }
    }

    /// Adds the visible hits of one page and whether the page was full; true when no further
    /// page is needed.
    fn add(&mut self, found: Vec<(Rank, T)>, full: bool) -> bool {
        self.hits.extend(found);
        self.more = full;
        self.hits.len() > self.limit || !full
    }

    /// The best `limit` hits, and whether more matched: more than `limit` were found, or the
    /// page budget ran out with candidates left.
    fn finish(mut self) -> (Vec<T>, bool) {
        self.hits.sort_by(|a, b| a.0.cmp(&b.0));
        let truncated = self.hits.len() > self.limit || self.more;
        self.hits.truncate(self.limit);
        (
            self.hits.into_iter().map(|(_, hit)| hit).collect(),
            truncated,
        )
    }
}

/// Threads in `target_projects` matching `query`, visible to the asker and every audience
/// member, best match first. The flag is true when more matched than `limit`.
pub(super) async fn search_threads(
    state: &AppState,
    ctx: &ExecutionContext,
    allowed: &AllowedProjects,
    target_projects: &[AllowedProject],
    query: &RecordQuery,
    limit: usize,
) -> AppResult<(Vec<ThreadHit>, bool)> {
    if query.is_empty() {
        return Ok((Vec::new(), false));
    }
    let project_ids: Vec<Uuid> = target_projects.iter().map(|p| p.id).collect();
    let size = page_size(limit);
    let mut ranked = Ranked::new(limit);
    for number in 0..MAX_PAGES {
        let (found, full) = thread_page(
            state,
            ctx,
            allowed,
            &project_ids,
            query,
            size,
            number * size,
        )
        .await?;
        if ranked.add(found, full) {
            break;
        }
    }
    Ok(ranked.finish())
}

/// One page of thread candidates in rank order, kept to those every reader may see.
async fn thread_page(
    state: &AppState,
    ctx: &ExecutionContext,
    allowed: &AllowedProjects,
    project_ids: &[Uuid],
    query: &RecordQuery,
    size: i64,
    offset: i64,
) -> AppResult<(Vec<(Rank, ThreadHit)>, bool)> {
    let rows = sqlx::query(
        "WITH candidates AS ( \
           SELECT r.id, r.project_id, t.title, coalesce(t.brief, '') AS brief, r.updated_at, \
                  (SELECT count(*) FROM unnest($3::text[]) AS p(w) \
                    WHERE lower(t.title || ' ' || coalesce(t.brief, '')) LIKE p.w) AS matched, \
                  (SELECT count(*) FROM unnest($3::text[]) AS p(w) \
                    WHERE lower(t.title) LIKE p.w) AS in_title \
           FROM resources r \
           JOIN workspace_threads t ON t.id = r.id \
           WHERE r.org_id = $1 \
             AND r.kind = 'thread' \
             AND r.project_id = ANY($5::uuid[]) \
             AND (cardinality($3::text[]) = 0 \
                  OR lower(t.title || ' ' || coalesce(t.brief, '')) LIKE ANY ($3::text[])) \
             AND ($6::timestamptz IS NULL OR r.updated_at >= $6) \
           ORDER BY matched DESC, in_title DESC, r.project_id IS DISTINCT FROM $7, \
                    r.updated_at DESC, r.id \
           LIMIT $4 OFFSET $8) \
         SELECT c.*, authz_permission_valid($1, $2, c.id, 'read', false, ARRAY[]::uuid[]) AS can_read \
         FROM candidates c",
    )
    .bind(ctx.organization_id)
    .bind(ctx.actor_id)
    .bind(&query.patterns)
    .bind(size)
    .bind(project_ids)
    .bind(query.since)
    .bind(allowed.home())
    .bind(offset)
    .fetch_all(&state.pool)
    .await?;
    let full = rows.len() as i64 == size;
    let rows: Vec<_> = rows
        .into_iter()
        .filter(|row| row.get::<bool, _>("can_read"))
        .collect();
    if rows.is_empty() {
        return Ok((Vec::new(), full));
    }

    // Enforce per-project `state_for` visibility on each project's candidate threads.
    let mut by_project: BTreeMap<Uuid, Vec<Uuid>> = BTreeMap::new();
    for row in &rows {
        if let Some(pid) = row.get::<Option<Uuid>, _>("project_id") {
            by_project.entry(pid).or_default().push(row.get("id"));
        }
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

    let home = allowed.home();
    let hits = rows
        .into_iter()
        .filter_map(|row| {
            let id: Uuid = row.get("id");
            if !audience_ok.contains(&id) {
                return None;
            }
            let project_id: Uuid = row.get::<Option<Uuid>, _>("project_id")?;
            let updated_at: DateTime<Utc> = row.get("updated_at");
            let rank = (
                Reverse(row.get::<i64, _>("matched")),
                Reverse(row.get::<i64, _>("in_title")),
                Some(project_id) != home,
                Reverse(updated_at),
                id,
            );
            Some((
                rank,
                ThreadHit {
                    id,
                    project_id,
                    title: row.get("title"),
                    snippet: super::projects::truncate_snippet(&row.get::<String, _>("brief"), 240),
                    updated_at,
                },
            ))
        })
        .collect();
    Ok((hits, full))
}

/// Built-in Git changes in `target_projects` matching `query`, in projects where the asker and
/// every audience member hold `git_read` and on threads they may all read, best match first.
/// With `since`, a change counts when it changed since then, and a merge is a change: one
/// opened before `since` and merged after it is found, with `merged_at` set to its merge.
pub(super) async fn search_changes(
    state: &AppState,
    ctx: &ExecutionContext,
    allowed: &AllowedProjects,
    target_projects: &[AllowedProject],
    query: &RecordQuery,
    limit: usize,
) -> AppResult<(Vec<ChangeHit>, bool)> {
    if query.is_empty() {
        return Ok((Vec::new(), false));
    }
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
    let size = page_size(limit);
    let mut ranked = Ranked::new(limit);
    for number in 0..MAX_PAGES {
        let (found, full) = change_page(
            state,
            ctx,
            allowed,
            &git_readable_projects,
            query,
            size,
            number * size,
        )
        .await?;
        if ranked.add(found, full) {
            break;
        }
    }
    Ok(ranked.finish())
}

/// One page of change candidates in rank order, kept to those on threads every reader may see.
async fn change_page(
    state: &AppState,
    ctx: &ExecutionContext,
    allowed: &AllowedProjects,
    project_ids: &[Uuid],
    query: &RecordQuery,
    size: i64,
    offset: i64,
) -> AppResult<(Vec<(Rank, ChangeHit)>, bool)> {
    // A merge stamps the change's `updated_at`, so that is its merge time; `approved_at` is
    // the approval, which may be days earlier.
    let rows = sqlx::query(
        "WITH candidates AS ( \
           SELECT s.id, s.project_id, s.thread_id, s.state, \
                  coalesce(s.source_branch, '') AS source_branch, \
                  coalesce(s.description, '') AS description, \
                  t.title AS thread_title, s.created_at, s.updated_at, \
                  CASE WHEN s.state = 'merged' THEN s.updated_at END AS merged_at, \
                  (SELECT count(*) FROM unnest($3::text[]) AS p(w) \
                    WHERE lower(t.title || ' ' || coalesce(s.description, '') || ' ' \
                                || coalesce(s.source_branch, '')) LIKE p.w) AS matched, \
                  (SELECT count(*) FROM unnest($3::text[]) AS p(w) \
                    WHERE lower(t.title) LIKE p.w) AS in_title \
           FROM source_submissions s \
           JOIN workspace_threads t ON t.id = s.thread_id \
           JOIN resources r ON r.id = s.thread_id \
           WHERE r.org_id = $1 \
             AND s.project_id = ANY($5::uuid[]) \
             AND (cardinality($3::text[]) = 0 \
                  OR lower(t.title || ' ' || coalesce(s.description, '') || ' ' \
                           || coalesce(s.source_branch, '')) LIKE ANY ($3::text[])) \
             AND ($6::timestamptz IS NULL OR s.updated_at >= $6) \
           ORDER BY matched DESC, in_title DESC, s.project_id IS DISTINCT FROM $7, \
                    s.updated_at DESC, s.id \
           LIMIT $4 OFFSET $8) \
         SELECT c.*, \
                authz_permission_valid($1, $2, c.thread_id, 'read', false, ARRAY[]::uuid[]) AS can_read \
         FROM candidates c",
    )
    .bind(ctx.organization_id)
    .bind(ctx.actor_id)
    .bind(&query.patterns)
    .bind(size)
    .bind(project_ids)
    .bind(query.since)
    .bind(allowed.home())
    .bind(offset)
    .fetch_all(&state.pool)
    .await?;
    let full = rows.len() as i64 == size;
    let rows: Vec<_> = rows
        .into_iter()
        .filter(|row| row.get::<bool, _>("can_read"))
        .collect();
    if rows.is_empty() {
        return Ok((Vec::new(), full));
    }

    let mut threads_by_project: BTreeMap<Uuid, Vec<Uuid>> = BTreeMap::new();
    for row in &rows {
        threads_by_project
            .entry(row.get("project_id"))
            .or_default()
            .push(row.get("thread_id"));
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

    let home = allowed.home();
    let hits = rows
        .into_iter()
        .filter_map(|row| {
            let thread_id: Uuid = row.get("thread_id");
            if !audience_ok_threads.contains(&thread_id) {
                return None;
            }
            let id: Uuid = row.get("id");
            let project_id: Uuid = row.get("project_id");
            let updated_at: DateTime<Utc> = row.get("updated_at");
            let rank = (
                Reverse(row.get::<i64, _>("matched")),
                Reverse(row.get::<i64, _>("in_title")),
                Some(project_id) != home,
                Reverse(updated_at),
                id,
            );
            Some((
                rank,
                ChangeHit {
                    id,
                    project_id,
                    thread_id,
                    title: row.get("thread_title"),
                    snippet: super::projects::truncate_snippet(
                        &row.get::<String, _>("description"),
                        240,
                    ),
                    state: row.get("state"),
                    source_branch: row.get("source_branch"),
                    created_at: row.get("created_at"),
                    updated_at,
                    merged_at: row.get("merged_at"),
                },
            ))
        })
        .collect();
    Ok((hits, full))
}

/// Keeps at most `limit` results across kinds, each kind's best first and in kind order. Every
/// kind gets an even share, and a share one kind does not fill goes to the others. The flag is
/// true when any result was left out.
pub(super) fn share_limit<T>(kinds: Vec<Vec<T>>, limit: usize) -> (Vec<T>, bool) {
    let mut quotas = vec![0usize; kinds.len()];
    let mut left = limit;
    loop {
        let open: Vec<usize> = (0..kinds.len())
            .filter(|&i| quotas[i] < kinds[i].len())
            .collect();
        if open.is_empty() || left == 0 {
            break;
        }
        let share = (left / open.len()).max(1);
        for i in open {
            let add = share.min(kinds[i].len() - quotas[i]).min(left);
            quotas[i] += add;
            left -= add;
        }
    }
    let total: usize = kinds.iter().map(Vec::len).sum();
    let kept: Vec<T> = kinds
        .into_iter()
        .zip(quotas)
        .flat_map(|(kind, quota)| kind.into_iter().take(quota))
        .collect();
    let left_out = kept.len() < total;
    (kept, left_out)
}

#[cfg(test)]
mod tests {
    use super::{RecordQuery, share_limit};

    #[test]
    fn many_threads_leave_room_for_changes() {
        let threads: Vec<String> = (0..30).map(|n| format!("t{n}")).collect();
        let changes: Vec<String> = (0..10).map(|n| format!("c{n}")).collect();
        let (kept, left_out) = share_limit(vec![Vec::new(), threads, changes], 25);
        assert!(left_out);
        assert_eq!(kept.len(), 25);
        assert_eq!(kept.iter().filter(|k| k.starts_with('c')).count(), 10);
        assert_eq!(kept[0], "t0");
        assert_eq!(kept[14], "t14");
        assert_eq!(kept[15], "c0");
    }

    #[test]
    fn even_shares_when_every_kind_has_more() {
        let make = |p: char| (0..20).map(|n| format!("{p}{n}")).collect::<Vec<_>>();
        let (kept, left_out) = share_limit(vec![make('k'), make('t'), make('c')], 10);
        assert!(left_out);
        let count = |p: char| kept.iter().filter(|k| k.starts_with(p)).count();
        assert_eq!((count('k'), count('t'), count('c')), (4, 3, 3));
    }

    #[test]
    fn everything_fits_and_nothing_is_left_out() {
        let (kept, left_out) = share_limit(vec![vec![1, 2], vec![3], vec![]], 25);
        assert_eq!(kept, [1, 2, 3]);
        assert!(!left_out);
    }

    #[test]
    fn topic_words_drop_common_and_short_words_and_split_punctuation() {
        let query = RecordQuery::new("the onboarding/getting started, an MCP guide", None).unwrap();
        assert_eq!(
            query.patterns,
            ["%getting%", "%guide%", "%mcp%", "%onboarding%", "%started%"]
        );
    }

    #[test]
    fn a_query_of_only_short_words_keeps_them() {
        let query = RecordQuery::new("UI of it", None).unwrap();
        assert_eq!(query.patterns, ["%it%", "%of%", "%ui%"]);
    }

    #[test]
    fn a_blank_query_needs_a_time_bound() {
        assert!(RecordQuery::new("  ", None).unwrap().is_empty());
        let since = chrono::Utc::now();
        assert!(!RecordQuery::new("", Some(since)).unwrap().is_empty());
    }

    #[test]
    fn like_wildcards_in_words_are_escaped() {
        let query = RecordQuery::new("100%_done", None).unwrap();
        assert_eq!(query.patterns, [r"%100\%\_done%"]);
    }
}
