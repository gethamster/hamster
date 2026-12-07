//! A thread's scope, derived from its work, and the links it makes (decision "Agents help each
//! other's threads", phase 2, items 9 and 10).
//!
//! Nobody writes a scope. A thread's scope is read from what it already has: the repositories
//! and top-level paths its changes touch (every change not rejected), plus the repository of
//! each joined session. A session says only its repository, so it counts as that whole
//! repository until the thread has a change there; after that the thread's changes say where in
//! the repository it works. A link needs a change on at least one side: two threads that
//! each have only a session in one repository have touched nothing yet, so they are not
//! linked until one of them raises a change.
//!
//! When a change is raised, or a session joins, inside another active thread's scope, the
//! raise or join result carries, every time, each such thread's latest progress comment, the
//! help waiting on it, its holds in force and its "more coming" line. Nothing is refused and
//! nothing waits.
//!
//! Where the two threads meet on a top-level path, they are also linked with the overlap
//! check's own `overlap` entry ([`super::overlap::record_links`]): once per pair, whichever
//! check found the pair first, and both threads' people hear once. Where they share only a
//! repository (one side is a session with no change yet), the thread is described in the
//! result and nobody is told: in a repository many threads work in, every join and raise
//! would otherwise alert all of them.
//!
//! Candidates are the overlap check's own ([`super::overlap::candidates`]): the project's
//! threads active lately whose work is not finished, without the thread's declared follow-ups.
//! A thread with nobody else in its scope gets no entry and no field: every result this module
//! adds to is unchanged then.
use super::overlap::{self, Candidate};
use crate::{AppState, error::AppResult};
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::{BTreeSet, HashMap};
use uuid::Uuid;

/// The most threads one raise or join describes; `more` counts the rest. A change in a busy
/// part of a repository must not alert every thread there at once: the threads that share a
/// path come first, then the most recently active.
pub(crate) const LINKS_MAX: usize = 5;
/// How much of a linked thread's latest progress comment a result carries.
const PROGRESS_MAX: usize = 600;

/// One place a thread works: a repository, and a top-level path in it, or the whole repository
/// when only a session named it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Place {
    /// The repository's own name, lower case, without its owner: a session says `oss-system`
    /// where Our Git says `gethamster/oss-system`.
    pub repository: String,
    pub path: Option<String>,
}

impl Place {
    fn json(&self) -> Value {
        json!({"repository": self.repository, "path": self.path})
    }
}

/// The name two records of one repository share: its last path segment, lower case.
pub(crate) fn repository_key(name: &str) -> Option<String> {
    let name = name.trim().trim_end_matches('/');
    let name = name.strip_suffix(".git").unwrap_or(name);
    let last = name.rsplit('/').next().unwrap_or_default().trim();
    (!last.is_empty()).then(|| last.to_lowercase())
}

/// The top-level path a changed file is under: its first segment, which for a file at the
/// repository's root is the file itself.
pub(crate) fn top_level(path: &str) -> Option<&str> {
    path.trim_start_matches("./")
        .split('/')
        .find(|segment| !segment.is_empty())
}

/// The places the files of one change in `repository` touch.
pub(crate) fn change_places<'a>(
    repository: &str,
    paths: impl IntoIterator<Item = &'a str>,
) -> BTreeSet<Place> {
    let Some(repository) = repository_key(repository) else {
        return BTreeSet::new();
    };
    paths
        .into_iter()
        .filter_map(top_level)
        .map(|path| Place {
            repository: repository.clone(),
            path: Some(path.to_owned()),
        })
        .collect()
}

/// A thread's scope from its changes' places and its sessions' repositories: a session's
/// repository counts whole only where no change of the thread says more.
pub(crate) fn scope(changes: BTreeSet<Place>, sessions: &BTreeSet<String>) -> BTreeSet<Place> {
    let whole: Vec<Place> = sessions
        .iter()
        .filter(|repository| !changes.iter().any(|p| &p.repository == *repository))
        .map(|repository| Place {
            repository: repository.clone(),
            path: None,
        })
        .collect();
    changes.into_iter().chain(whole).collect()
}

/// Where `mine` is inside `theirs`: each top-level path both name, and a whole repository
/// where one side has a change there and the other only a session. Two sessions in one
/// repository with no change on either side share nothing yet.
pub(crate) fn shared(mine: &BTreeSet<Place>, theirs: &BTreeSet<Place>) -> Vec<Place> {
    let mut paths = BTreeSet::new();
    let mut whole = BTreeSet::new();
    for m in mine {
        for t in theirs.iter().filter(|t| t.repository == m.repository) {
            match (&m.path, &t.path) {
                (Some(a), Some(b)) if a == b => {
                    paths.insert(m.clone());
                }
                // Different paths, or two sessions with no change between them: nothing
                // either side touched meets, so there is nothing to tell.
                (Some(_), Some(_)) | (None, None) => {}
                _ => {
                    whole.insert(m.repository.clone());
                }
            }
        }
    }
    let whole: Vec<Place> = whole
        .into_iter()
        .filter(|repository| !paths.iter().any(|p: &Place| &p.repository == repository))
        .map(|repository| Place {
            repository,
            path: None,
        })
        .collect();
    paths.into_iter().chain(whole).collect()
}

/// "oss-system: apps, contracts; oss-sre", for the entry and the notice.
pub(crate) fn words(places: &[Place]) -> String {
    let mut by_repository: Vec<(&str, Vec<&str>)> = Vec::new();
    for place in places {
        let at = match by_repository
            .iter()
            .position(|(repository, _)| *repository == place.repository)
        {
            Some(at) => at,
            None => {
                by_repository.push((&place.repository, Vec::new()));
                by_repository.len() - 1
            }
        };
        if let Some(path) = &place.path {
            by_repository[at].1.push(path);
        }
    }
    by_repository
        .into_iter()
        .map(|(repository, paths)| match paths.is_empty() {
            true => repository.to_owned(),
            false => format!("{repository}: {}", paths.join(", ")),
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// The places each of `threads` works, from its changes not rejected and its members' newest
/// joined sessions.
pub(crate) async fn scopes(
    pool: &sqlx::PgPool,
    org: Uuid,
    threads: &[Uuid],
) -> AppResult<HashMap<Uuid, BTreeSet<Place>>> {
    let mut changes: HashMap<Uuid, BTreeSet<Place>> = HashMap::new();
    // A repository outside Our Git has no name here, so its id stands for it: its changes
    // still match each other.
    for row in sqlx::query(
        "SELECT DISTINCT s.thread_id,COALESCE(g.full_name,s.repository_id::text) AS repository,f->>'path' AS path \
         FROM source_submissions s LEFT JOIN our_git_repositories g ON g.id=s.repository_id \
         CROSS JOIN LATERAL jsonb_array_elements(CASE WHEN jsonb_typeof(s.file_stats->'files')='array' THEN s.file_stats->'files' ELSE '[]'::jsonb END) f \
         WHERE s.thread_id=ANY($1) AND s.state<>'rejected' AND f->>'path' IS NOT NULL",
    )
    .bind(threads)
    .fetch_all(pool)
    .await?
    {
        let repository: String = row.get("repository");
        let path: String = row.get("path");
        changes
            .entry(row.get("thread_id"))
            .or_default()
            .extend(change_places(&repository, [path.as_str()]));
    }
    let mut sessions: HashMap<Uuid, BTreeSet<String>> = HashMap::new();
    for row in sqlx::query(
        "SELECT DISTINCT ON (e.resource_id,e.actor_id) e.resource_id,e.data->>'repository' AS repository \
         FROM audit_events e WHERE e.org_id=$1 AND e.resource_id=ANY($2) AND e.action='local_session' \
         ORDER BY e.resource_id,e.actor_id,e.id DESC",
    )
    .bind(org)
    .bind(threads)
    .fetch_all(pool)
    .await?
    {
        if let Some(repository) = row
            .get::<Option<String>, _>("repository")
            .as_deref()
            .and_then(repository_key)
        {
            sessions
                .entry(row.get("resource_id"))
                .or_default()
                .insert(repository);
        }
    }
    Ok(threads
        .iter()
        .map(|thread| {
            let changes = changes.remove(thread).unwrap_or_default();
            let sessions = sessions.remove(thread).unwrap_or_default();
            (*thread, scope(changes, &sessions))
        })
        .filter(|(_, places)| !places.is_empty())
        .collect())
}

/// The places the raised change `submission` touches.
async fn raised_places(pool: &sqlx::PgPool, submission: Uuid) -> AppResult<BTreeSet<Place>> {
    let row: Option<(String, Option<Value>)> = sqlx::query_as(
        "SELECT COALESCE(g.full_name,s.repository_id::text),s.file_stats->'files' FROM source_submissions s \
         LEFT JOIN our_git_repositories g ON g.id=s.repository_id WHERE s.id=$1",
    )
    .bind(submission)
    .fetch_optional(pool)
    .await?;
    let Some((repository, files)) = row else {
        return Ok(BTreeSet::new());
    };
    let files = files
        .and_then(|files| files.as_array().cloned())
        .unwrap_or_default();
    Ok(change_places(
        &repository,
        files.iter().filter_map(|file| file["path"].as_str()),
    ))
}

/// What a raise adds to its result when the change is inside other active threads' scopes:
/// links them (first time per pair) and returns their context. `None` when nothing matches, so
/// a thread alone in its scope reads as before. Never fails the raise: an error is logged.
pub(crate) async fn on_raise(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    submission: Uuid,
) -> Option<Value> {
    let linked = async {
        let mine = raised_places(&state.pool, submission).await?;
        link(
            state,
            actor,
            org,
            project,
            thread,
            mine,
            "This change touches",
        )
        .await
    };
    match linked.await {
        Ok(found) => found,
        Err(error) => {
            tracing::warn!(%thread, %submission, %error, "scope links could not be read for the raise");
            None
        }
    }
}

/// What a join adds to its result when the session's repository is inside other active
/// threads' scopes; as [`on_raise`]. A session that names no repository links nothing.
pub(crate) async fn on_join(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    thread: Uuid,
    repository: Option<&str>,
) -> Option<Value> {
    let repository = repository.and_then(repository_key)?;
    let linked = async {
        let project: Option<Uuid> =
            sqlx::query_scalar("SELECT project_id FROM resources WHERE id=$1 AND org_id=$2")
                .bind(thread)
                .bind(org)
                .fetch_optional(&state.pool)
                .await?
                .flatten();
        let Some(project) = project else {
            return Ok(None);
        };
        // Where this thread works in the session's repository: its own changes there, else
        // the whole repository.
        let mine: BTreeSet<Place> = scopes(&state.pool, org, &[thread])
            .await?
            .remove(&thread)
            .unwrap_or_default()
            .into_iter()
            .filter(|place| place.repository == repository)
            .collect();
        link(
            state,
            actor,
            org,
            project,
            thread,
            mine,
            "This session works in",
        )
        .await
    };
    match linked.await {
        Ok(found) => found,
        Err(error) => {
            tracing::warn!(%thread, %error, "scope links could not be read for the join");
            None
        }
    }
}

/// Links `thread` with the active threads whose scope `mine` is inside, and describes them.
async fn link(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    mine: BTreeSet<Place>,
    lead: &str,
) -> AppResult<Option<Value>> {
    if mine.is_empty() {
        return Ok(None);
    }
    let active: Vec<Candidate> = overlap::candidates(&state.pool, org, project, Some(thread))
        .await?
        .into_iter()
        .filter(|candidate| !candidate.finished)
        .collect();
    if active.is_empty() {
        return Ok(None);
    }
    let ids: Vec<Uuid> = active.iter().map(|candidate| candidate.thread).collect();
    let theirs = scopes(&state.pool, org, &ids).await?;
    let mut inside: Vec<(Candidate, Vec<Place>)> = Vec::new();
    for candidate in active {
        let Some(places) = theirs.get(&candidate.thread) else {
            continue;
        };
        let places = shared(&mine, places);
        // As the overlap check: a thread the member cannot read is neither named nor linked.
        if !places.is_empty()
            && state
                .authz
                .check(actor, org, candidate.thread, "read")
                .await
                .is_ok()
        {
            inside.push((candidate, places));
        }
    }
    if inside.is_empty() {
        return Ok(None);
    }
    // A shared path says more than a shared repository; the candidates are newest first.
    inside.sort_by_key(|(_, places)| !by_path(places));
    let more = inside.len().saturating_sub(LINKS_MAX);
    inside.truncate(LINKS_MAX);
    // Only a shared path links two threads and tells their people. A whole repository is
    // too wide to alert on, so such a thread is described in the result and nothing more.
    let links: Vec<overlap::Link<'_>> = inside
        .iter()
        .filter(|(_, places)| by_path(places))
        .map(|(other, places)| overlap::Link {
            other,
            data: json!({
                "matchedBy": "scope",
                "why": format!("Both threads work in {}.", words(places)),
                "shared": places.iter().map(Place::json).collect::<Vec<_>>(),
            }),
        })
        .collect();
    let mut first = overlap::record_links(state, org, project, thread, &links)
        .await?
        .into_iter();
    let mut described = Vec::with_capacity(inside.len());
    for (other, places) in &inside {
        let first = by_path(places).then(|| first.next().unwrap_or(false));
        described.push(describe(state, org, other, places, first).await?);
    }
    Ok(Some(json!({
        "notice": notice(lead, &inside, more),
        "links": described,
        "more": more,
    })))
}

/// Whether two threads meet on a top-level path, not only in a repository.
fn by_path(places: &[Place]) -> bool {
    places.iter().any(|place| place.path.is_some())
}

/// The line the agent reads first.
fn notice(lead: &str, inside: &[(Candidate, Vec<Place>)], more: usize) -> String {
    let named = inside
        .iter()
        .map(|(other, places)| {
            let owner = other
                .owner
                .as_ref()
                .map(|(_, name)| name.as_str())
                .unwrap_or("no owner");
            format!(
                "“{}” ({owner}, {}; {})",
                other.title,
                other.state,
                words(places)
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    let linked = inside.iter().filter(|(_, places)| by_path(places)).count();
    let told = match (linked, inside.len() - linked) {
        (0, _) => {
            " These threads share only the repository with you, so they are shown here and nobody on them was told."
        }
        (_, 0) => " The people on both threads were told once, when the threads were first linked.",
        _ => {
            " Where a path is shared (linked true), the people on both threads were told once, when the threads were first linked; a thread that shares only the repository is shown here and nobody on it was told."
        }
    };
    let rest = match more {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    format!(
        "{lead} code that other active threads work on: {named}{rest}. Nothing is refused and nothing waits. Each link below carries that thread's latest progress, the help waiting on it, its holds in force and what it says is still coming: read them before you go on. If your work affects theirs, add a help entry on their thread (create threads/<threadId>/comments?key=<key>&kind=help) instead of objecting or pausing anything.{told}"
    )
}

/// One linked thread with what its people last said and what waits on it.
async fn describe(
    state: &AppState,
    org: Uuid,
    other: &Candidate,
    places: &[Place],
    first: Option<bool>,
) -> AppResult<Value> {
    let progress: Option<(String, chrono::DateTime<chrono::Utc>, Option<String>)> = sqlx::query_as(
        "SELECT a.body,a.created_at,u.name FROM thread_activity a LEFT JOIN users u ON u.id=a.actor_id \
         WHERE a.org_id=$1 AND a.thread_id=$2 AND a.kind='comment' AND a.subject_kind IS NULL \
         AND a.data->>'kind' IS DISTINCT FROM 'help' AND a.body IS NOT NULL \
         ORDER BY a.created_at DESC,a.id DESC LIMIT 1",
    )
    .bind(org)
    .bind(other.thread)
    .fetch_optional(&state.pool)
    .await?;
    let more_coming: Option<String> = sqlx::query_scalar(
        "SELECT reason FROM thread_closeouts WHERE thread_id=$1 AND kind='more_coming'",
    )
    .bind(other.thread)
    .fetch_optional(&state.pool)
    .await?
    .flatten();
    let (waiting, entries) = {
        let mut conn = state.pool.acquire().await?;
        crate::thread_conversation::help::waiting(&mut conn, org, other.thread, None).await?
    };
    let holds =
        crate::managed_releases::thread_holds::in_force_on_thread(state, other.thread).await?;
    Ok(json!({
        "threadId": other.thread,
        "title": other.title,
        "owner": other.owner.as_ref().map(|(id, name)| json!({"id": id, "name": name})),
        "state": other.state,
        "shared": places.iter().map(Place::json).collect::<Vec<_>>(),
        "where": words(places),
        "linked": first.is_some(),
        "firstLinked": first.unwrap_or(false),
        "studioUrl": crate::system_mcp::links::thread(
            state.config.origin().trim_end_matches('/'),
            &other.thread.to_string(),
        ),
        "latestProgress": progress.map(|(body, at, by)| json!({
            "by": by,
            "at": at,
            "body": cut(&body),
        })),
        "help": {"waiting": waiting, "entries": entries},
        "holds": holds,
        "moreComing": more_coming,
    }))
}

fn cut(text: &str) -> String {
    let kept: String = text.chars().take(PROGRESS_MAX).collect();
    match kept.len() < text.len() {
        true => format!("{kept}…"),
        false => kept,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(repository: &str, path: Option<&str>) -> Place {
        Place {
            repository: repository.into(),
            path: path.map(str::to_owned),
        }
    }

    fn set(places: &[Place]) -> BTreeSet<Place> {
        places.iter().cloned().collect()
    }

    #[test]
    fn a_session_and_our_git_name_one_repository_the_same() {
        assert_eq!(
            repository_key("gethamster/oss-system").as_deref(),
            Some("oss-system")
        );
        assert_eq!(
            repository_key(" OSS-System ").as_deref(),
            Some("oss-system")
        );
        assert_eq!(
            repository_key("https://foundry.example/git/gethamster/oss-sre.git").as_deref(),
            Some("oss-sre")
        );
        assert_eq!(repository_key("  "), None);
    }

    #[test]
    fn a_change_touches_the_top_level_paths_of_its_files() {
        let got = change_places(
            "gethamster/oss-system",
            [
                "apps/studio/server/src/lib.rs",
                "apps/agent/src/main.rs",
                "contracts/interfaces.json",
                "./README.md",
            ],
        );
        assert_eq!(
            got,
            set(&[
                place("oss-system", Some("README.md")),
                place("oss-system", Some("apps")),
                place("oss-system", Some("contracts")),
            ])
        );
    }

    #[test]
    fn a_sessions_repository_counts_whole_only_until_a_change_says_where() {
        let sessions: BTreeSet<String> = ["oss-system".to_owned(), "oss-sre".to_owned()].into();
        let changes = set(&[place("oss-system", Some("apps"))]);
        assert_eq!(
            scope(changes, &sessions),
            set(&[place("oss-system", Some("apps")), place("oss-sre", None)])
        );
    }

    #[test]
    fn two_changes_share_only_the_paths_both_touch() {
        let mine = set(&[
            place("oss-system", Some("apps")),
            place("oss-system", Some("docs")),
        ]);
        let theirs = set(&[
            place("oss-system", Some("apps")),
            place("oss-system", Some("contracts")),
        ]);
        assert_eq!(shared(&mine, &theirs), [place("oss-system", Some("apps"))]);
        // The same repository, different paths: not inside each other's scope.
        let elsewhere = set(&[place("oss-system", Some("contracts"))]);
        assert_eq!(
            shared(&set(&[place("oss-system", Some("docs"))]), &elsewhere),
            []
        );
        // Another repository never matches.
        assert_eq!(shared(&mine, &set(&[place("oss-sre", Some("apps"))])), []);
    }

    #[test]
    fn a_change_and_a_session_with_no_change_yet_share_the_whole_repository() {
        let change = set(&[place("oss-sre", Some("managed-releases"))]);
        let session = set(&[place("oss-sre", None)]);
        assert_eq!(shared(&change, &session), [place("oss-sre", None)]);
        assert_eq!(shared(&session, &change), [place("oss-sre", None)]);
        // Two sessions and no change yet: nothing either touched meets.
        assert_eq!(shared(&session, &session), []);
    }

    #[test]
    fn the_shared_places_read_in_plain_words() {
        assert_eq!(
            words(&[
                place("oss-system", Some("apps")),
                place("oss-system", Some("contracts")),
                place("oss-sre", None),
            ]),
            "oss-system: apps, contracts; oss-sre"
        );
    }

    #[test]
    fn a_long_progress_comment_is_cut() {
        assert_eq!(cut("short"), "short");
        let long = "é".repeat(PROGRESS_MAX + 5);
        let got = cut(&long);
        assert_eq!(got.chars().count(), PROGRESS_MAX + 1);
        assert!(got.ends_with('…'));
    }
}
