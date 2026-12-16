//! A thread's scope, derived from its work, and the links it makes (decision "Agents help each
//! other's threads", phase 2, items 9 and 10).
//!
//! Nobody writes a scope. A thread's scope is read from what it already has: the areas of each
//! repository its changes touch (every change not rejected), plus every repository a session
//! joined it from. A linking area is at least two directories deep, or three under a folder
//! that groups apps/crates ([`GROUPING`]): `cmd/dashboard/billing`, not `cmd/dashboard`.
//! Container folders such as `server` and `src` are also too broad: use the module below
//! them. Crates and skills get their own areas; a flat file under `tests` is its own area.
//! Shallower roots are quiet context. A session names only its repository, so it
//! counts as that whole repository until the thread has a change there. After
//! that the thread's changes say where in the repository it works.
//!
//! When a change is raised, or a session joins, inside another active thread's scope, the
//! raise or join result carries, every time, each such thread's latest progress comment, the
//! help waiting on it, its holds in force and its "more coming" line. Nothing is refused and
//! nothing waits.
//!
//! Folder matches rank quiet context only. A raise or push separately checks every
//! open change sharing a file, regardless of age, rank or prior notices. Only a
//! conflicting trial merge tells both threads, only when a new path conflicts.
//!
//! Only unfinished threads the member can read in the same project are
//! described or linked ([`super::overlap::candidates`] leaves out the
//! thread's declared follow-ups). A thread with nobody else in its scope gets no entry and no
//! field: every result this module adds to is unchanged then.
//!
//! The areas are worked out in SQL, one row per thread and area, so a raise or join never
//! loads a file list ([`AREAS`]). [`area`] is the same rule for one path; a test holds the two
//! together.
use super::overlap::{self, Candidate};
use crate::{AppState, error::AppResult};
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::{BTreeMap, HashMap};
#[cfg(test)]
use std::sync::LazyLock;
use uuid::Uuid;

/// How much of a linked thread's latest progress comment a result carries.
const PROGRESS_MAX: usize = 600;
/// The most threads considered for quiet context: the nearest matches, a shared
/// area first, then the most recently changed.
const NEAREST: usize = 12;
/// Recent changes rank above older ones in quiet context.
const LINK_DAYS: i32 = 7;
/// The most recently updated threads looked at for a session with no change yet.
const SESSION_THREADS: i64 = 300;

/// Top-level folders that group apps or crates: link below the app/crate, not at its root.
pub(crate) const GROUPING: [&str; 8] = [
    "apps", "crates", "packages", "cmd", "services", "libs", "modules", "plugins",
];
/// These directories still contain a whole application or source tree, not a submodule.
const CONTAINERS: [&str; 9] = [
    "src", "internal", "pkg", "server", "web", "lib", "crates", "tests", "skills",
];
/// A lockfile, by its lower-case path. Many changes rewrite one; it says nothing of the work.
const LOCKFILE: &str =
    r"(^|/)([^/]*\.lock|go\.sum|bun\.lockb|npm-shrinkwrap\.json|[^/]*-lock\.(json|yaml|yml))$";
/// Generated output, by its lower-case path: a build or vendor folder, or a generated file.
const GENERATED: &str = r"(^|/)(dist|build|target|node_modules|vendor|generated|__generated__|\.next)/|(\.min\.js|\.min\.css|\.snap|\.pb\.go|_pb2\.py)$|\.generated\.[^/]*$";

/// One row per file of the changes `{filter}` selects, with its area. `$1` is [`GROUPING`].
/// Whether the change's thread still works there (`{open}`) is read once per change, not per file.
/// Git's paths have no empty or `.` segment, so none is looked for here.
const FILES: &str = "SELECT s.thread_id,lower(COALESCE(g.full_name,s.repository_id::text)) AS repository,s.updated_at AS at, \
       o.open,x.path,(cardinality(d.parts)>d.depth OR (cardinality(d.parts)=d.depth AND COALESCE(d.parts[d.depth-1]='tests',false))) AS deep, \
       array_to_string(p.parts[1:greatest(1,least(cardinality(p.parts)-1,p.base-1))],'/') AS root, \
       array_to_string(d.parts[1:greatest(1,least(cardinality(d.parts)-CASE WHEN cardinality(d.parts)=d.depth AND d.parts[d.depth-1]='tests' THEN 0 ELSE 1 END,d.depth))],'/') AS area \
     FROM source_submissions s LEFT JOIN our_git_repositories g ON g.id=s.repository_id \
     CROSS JOIN LATERAL (SELECT {open} AS open OFFSET 0) o \
     CROSS JOIN LATERAL jsonb_array_elements(CASE WHEN jsonb_typeof(s.file_stats->'files')='array' THEN s.file_stats->'files' ELSE '[]'::jsonb END) f \
     CROSS JOIN LATERAL (SELECT f->>'path' AS path) x \
     CROSS JOIN LATERAL (SELECT string_to_array(x.path,'/') AS parts, \
       CASE WHEN split_part(x.path,'/',1)=ANY($1) THEN 3 ELSE 2 END AS base OFFSET 0) p \
     CROSS JOIN LATERAL (SELECT p.parts,CASE WHEN NOT(COALESCE(p.parts[p.base],'')=ANY('{containers}'::text[])) \
       THEN p.base ELSE COALESCE((SELECT i FROM generate_subscripts(p.parts,1) n(i) \
       WHERE i>=p.base AND NOT(p.parts[i]=ANY('{containers}'::text[])) ORDER BY i LIMIT 1),cardinality(p.parts)+1) END AS depth OFFSET 0) d \
     WHERE s.state<>'rejected' AND x.path IS NOT NULL AND x.path<>'' AND {filter}";

/// One row per thread, repository and area of `{files}`: whether any file there can link
/// (`links`), when the newest such change moved, and whether one still waits (`open`). `$2` is
/// the paths that never link ([`quiet`]).
const AREAS: &str = "SELECT p.thread_id,p.repository,p.area,bool_or(p.open AND p.deep AND lower(p.path) !~ $2) AS links, \
       bool_or(p.deep AND lower(p.path) !~ $2) AS narrow, \
       max(p.at) AS at,bool_or(p.open) AS open FROM ({files}) p GROUP BY 1,2,3";

/// Cheap candidate paths: a prefix of a canonical linking area says whether the file
/// can share it, without deriving fine areas for every file in the project.
const NEAR_FILES: &str = "SELECT s.thread_id,s.updated_at AS at,o.open,x.path, \
       CASE WHEN split_part(x.path,'/',1)=ANY($1) AND split_part(x.path,'/',3)<>'' \
         THEN split_part(x.path,'/',1)||'/'||split_part(x.path,'/',2) ELSE split_part(x.path,'/',1) END AS root \
     FROM source_submissions s \
     CROSS JOIN LATERAL (SELECT {open} AS open OFFSET 0) o \
     CROSS JOIN LATERAL jsonb_array_elements(CASE WHEN jsonb_typeof(s.file_stats->'files')='array' THEN s.file_stats->'files' ELSE '[]'::jsonb END) f \
     CROSS JOIN LATERAL (SELECT f->>'path' AS path) x \
     WHERE s.state<>'rejected' AND x.path IS NOT NULL AND x.path<>'' AND {filter}";

/// [`AREAS`] for the changes of a project's other threads, closed ones left out, in some
/// repositories that moved lately, in roots `$3` only. Canonical area prefixes `$8` rank
/// shared submodules first, then changes still waiting, then the most
/// recently changed, at most `$9`. The pattern that says which files never link is matched for
/// those threads alone. `picked` also keeps fine-area derivation after the limit, rather than
/// letting the planner derive areas before applying the selected threads.
const NEAR: &str = "WITH k AS MATERIALIZED (SELECT * FROM ({near}) p WHERE p.root=ANY($3)), \
     t AS (SELECT k.thread_id FROM k GROUP BY 1 \
       ORDER BY bool_or(k.open AND (k.path ^@ ANY($8) OR k.path=ANY($10))) DESC,bool_or(k.open) DESC,max(k.at) DESC,1 LIMIT $9), \
     picked AS MATERIALIZED (SELECT s.* FROM source_submissions s WHERE {picked}) \
     SELECT p.thread_id,p.repository,p.area,bool_or(p.open AND p.deep AND lower(p.path) !~ $2) AS links, \
       bool_or(p.deep AND lower(p.path) !~ $2) AS narrow, \
       max(p.at) AS at,bool_or(p.open) AS open FROM ({files}) p WHERE p.root=ANY($3) GROUP BY 1,2,3";
const NEAR_FILTER: &str = "s.project_id=$4 AND s.thread_id<>$5 AND s.repository_id=ANY($6) AND s.updated_at>now()-make_interval(days=>$7) AND {open_thread}";

/// Only a recent open change can justify a link. New heads record their observed push time;
/// older rows conservatively use creation time, never review or merge-retry activity.
/// A later join or "more coming" line cannot make a merged change alert again.
const OPEN: &str = "(s.state IN ('pending','held','approved') AND COALESCE(s.head_pushed_at,s.created_at)>now()-make_interval(days=>{link_days}))";

/// The change's thread is not closed. A closed thread is never near: it is dropped here, before
/// the nearest are limited, so closed threads cannot take an active thread's place.
fn open_thread() -> String {
    format!(
        "NOT EXISTS(SELECT 1 FROM resources r LEFT JOIN thread_closures k ON k.thread_id=r.id \
         LEFT JOIN team_work w ON w.thread_id=r.id WHERE r.id=s.thread_id AND ({}) IS NOT NULL)",
        super::lifecycle::closed_as_sql()
    )
}

/// The threads of a project, other than one, with a change in some repositories that moved
/// lately and is not closed, nearest first and at most `$5`: no file is read. For work that names only a
/// repository, where any area there counts.
const CHANGED: &str = "SELECT s.thread_id,lower(COALESCE(g.full_name,s.repository_id::text)) AS repository, \
       max(s.updated_at) AS at,bool_or({open}) AS open \
     FROM source_submissions s LEFT JOIN our_git_repositories g ON g.id=s.repository_id \
     WHERE s.state<>'rejected' AND s.project_id=$1 AND s.thread_id<>$2 AND s.repository_id=ANY($3) \
       AND s.updated_at>now()-make_interval(days=>$4) AND {open_thread} \
     GROUP BY 1,2 ORDER BY 4 DESC,3 DESC,1 LIMIT $5";
/// The area [`CHANGED`] stands for: some area of the repository, whichever.
const ANY_AREA: &str = "*";

/// The paths that never link, as one pattern.
fn quiet() -> String {
    format!("{LOCKFILE}|{GENERATED}")
}

/// One place a thread works: a repository, and an area in it, or the whole repository when
/// only a session named it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Place {
    /// The repository as it was named, lower case: `gethamster/oss-system` from Our Git, and
    /// whatever a session said, which may be `oss-system` alone.
    pub repository: String,
    pub path: Option<String>,
}

/// The places a thread works, each with whether it can link: a change touched a file there
/// that is not a lockfile, generated output or a file at the repository's root.
pub(crate) type Scope = BTreeMap<Place, Eligibility>;

/// Whether an area's files are specific enough, and its current head recent enough, to link.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Eligibility {
    #[default]
    Broad,
    Stale,
    Recent,
}

/// A place two threads share, and whether it links them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Shared {
    pub place: Place,
    pub links: bool,
    pub stale: bool,
}

impl Shared {
    fn json(&self) -> Value {
        json!({"repository": self.place.repository, "path": self.place.path, "links": self.links})
    }
}

/// A repository's name as two records of it can be compared: lower case, without `.git`, and
/// at most its owner and its own name (`https://host/git/owner/name.git` is `owner/name`).
pub(crate) fn repository_name(name: &str) -> Option<String> {
    let name = name.trim().trim_end_matches('/');
    let name = name.strip_suffix(".git").unwrap_or(name).to_lowercase();
    // An address names its host first, which is not an owner.
    let path = match name.split_once("://") {
        Some((_, rest)) => rest.split_once('/').map(|(_, path)| path).unwrap_or(""),
        None => &name,
    };
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    let kept = &parts[parts.len().saturating_sub(2)..];
    (!kept.is_empty()).then(|| kept.join("/"))
}

/// The repository's own name, without its owner.
fn short(repository: &str) -> &str {
    repository.rsplit('/').next().unwrap_or(repository)
}

/// Whether two names are one repository: the full names when both have an owner, else the
/// repository's own name, since a session may say `oss-system` for `gethamster/oss-system`.
pub(crate) fn same_repository(a: &str, b: &str) -> bool {
    match (a.contains('/'), b.contains('/')) {
        (true, true) => a == b,
        _ => short(a) == short(b),
    }
}

/// The area a changed file is in, and whether a change there can link two threads. `None` for
/// an empty path.
#[cfg(test)]
pub(crate) fn area(path: &str) -> Option<(String, bool)> {
    static QUIET: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(&quiet()).expect("a fixed pattern"));
    let parts: Vec<&str> = path
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    let first = parts.first()?;
    let mut depth = if GROUPING.contains(first) { 3 } else { 2 };
    while parts
        .get(depth - 1)
        .is_some_and(|part| CONTAINERS.contains(part))
    {
        depth += 1;
    }
    let test_file = parts.len() == depth && parts.get(depth - 2) == Some(&"tests");
    let area = parts[..(parts.len() - usize::from(!test_file)).min(depth).max(1)].join("/");
    let low = path.to_lowercase();
    let links = (parts.len() > depth || test_file) && !QUIET.is_match(&low);
    Some((area, links))
}

/// The app/crate or top-level folder that can be described quietly even when areas differ.
fn area_root(path: &str) -> &str {
    let Some((first, rest)) = path.split_once('/') else {
        return path;
    };
    if GROUPING.contains(&first) {
        rest.find('/')
            .map_or(path, |end| &path[..first.len() + 1 + end])
    } else {
        first
    }
}

/// The places the files of one change in `repository` touch.
#[cfg(test)]
pub(crate) fn change_places<'a>(
    repository: &str,
    paths: impl IntoIterator<Item = &'a str>,
) -> Scope {
    let mut scope = Scope::new();
    let Some(repository) = repository_name(repository) else {
        return scope;
    };
    for (path, links) in paths.into_iter().filter_map(area) {
        let entry = scope
            .entry(Place {
                repository: repository.clone(),
                path: Some(path),
            })
            .or_default();
        *entry = (*entry).max(if links {
            Eligibility::Recent
        } else {
            Eligibility::Broad
        });
    }
    scope
}

/// A thread's scope from its changes' places and its sessions' repositories: a session's
/// repository counts whole only where no change of the thread says more.
pub(crate) fn scope(mut changes: Scope, sessions: impl IntoIterator<Item = String>) -> Scope {
    for repository in sessions {
        if !changes
            .keys()
            .any(|place| same_repository(&place.repository, &repository))
        {
            changes.insert(
                Place {
                    repository,
                    path: None,
                },
                Eligibility::Broad,
            );
        }
    }
    changes
}

/// Where `mine` is inside `theirs`: each area both name, which links when both sides touched a
/// file there that can link, and a whole repository where one side has a change and the other
/// only a session. Two sessions in one repository with no change on either side share nothing
/// yet. Places are named as `mine` names them.
pub(crate) fn shared(mine: &Scope, theirs: &Scope) -> Vec<Shared> {
    let mut found: Scope = BTreeMap::new();
    for (m, m_links) in mine {
        for (t, t_links) in theirs
            .iter()
            .filter(|(t, _)| same_repository(&m.repository, &t.repository))
        {
            match (&m.path, &t.path) {
                (Some(a), Some(b)) if a == b => {
                    let entry = found.entry(m.clone()).or_default();
                    *entry = (*entry).max((*m_links).min(*t_links));
                }
                (Some(a), Some(b)) if area_root(a) == area_root(b) => {
                    found
                        .entry(Place {
                            repository: m.repository.clone(),
                            path: Some(area_root(a).to_owned()),
                        })
                        .or_default();
                }
                // Different areas, or two sessions with no change between them: nothing
                // either side touched meets, so there is nothing to tell.
                (Some(_), Some(_)) | (None, None) => {}
                _ => {
                    found
                        .entry(Place {
                            repository: m.repository.clone(),
                            path: None,
                        })
                        .or_default();
                }
            }
        }
    }
    let by_area: Vec<String> = found
        .keys()
        .filter(|place| place.path.is_some())
        .map(|place| place.repository.clone())
        .collect();
    found
        .into_iter()
        .filter(|(place, _)| place.path.is_some() || !by_area.contains(&place.repository))
        .map(|(place, eligibility)| Shared {
            place,
            links: eligibility == Eligibility::Recent,
            stale: eligibility == Eligibility::Stale,
        })
        .collect()
}

/// Whether what two threads share links them and tells their people.
pub(crate) fn links(shared: &[Shared]) -> bool {
    shared.iter().any(|shared| shared.links)
}

/// "oss-system: apps/studio, contracts; oss-sre", for the entry and the notice: the areas that
/// link when any does, else everything shared.
pub(crate) fn words(shared: &[Shared]) -> String {
    let linking = links(shared);
    let mut by_repository: Vec<(&str, Vec<&str>)> = Vec::new();
    for shared in shared.iter().filter(|shared| shared.links || !linking) {
        let repository = short(&shared.place.repository);
        let at = match by_repository
            .iter()
            .position(|(name, _)| *name == repository)
        {
            Some(at) => at,
            None => {
                by_repository.push((repository, Vec::new()));
                by_repository.len() - 1
            }
        };
        if let Some(path) = &shared.place.path {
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

/// A thread's change areas, when its newest change there moved, and whether one still waits.
type Areas = HashMap<Uuid, (Scope, chrono::DateTime<chrono::Utc>, bool)>;

/// What [`AREAS`]'s filter is given.
enum Filter<'a> {
    /// Every change of these threads.
    #[cfg(test)]
    Threads(&'a [Uuid]),
    /// One change.
    Change(Uuid),
    /// One thread's changes in these repositories.
    Own(Uuid, &'a [Uuid]),
    /// The changes of a project's other threads in these repositories that moved lately,
    /// in these areas only, for the nearest threads; `linking` are the areas where this side
    /// can link.
    Near {
        project: Uuid,
        thread: Uuid,
        repositories: &'a [Uuid],
        areas: &'a [String],
        linking: &'a [String],
    },
}

/// Runs [`AREAS`] and gathers its rows per thread.
async fn areas(pool: &sqlx::PgPool, filter: Filter<'_>) -> AppResult<Areas> {
    let build = |template: &str, filter: &str| {
        template
            .replace("{containers}", &format!("{{{}}}", CONTAINERS.join(",")))
            .replace("{filter}", filter)
            .replace("{open_thread}", &open_thread())
            .replace(
                "{open}",
                &OPEN.replace("{link_days}", &LINK_DAYS.to_string()),
            )
    };
    let files = |filter: &str| build(FILES, filter);
    let (sql, only) = match &filter {
        #[cfg(test)]
        Filter::Threads(_) => (
            AREAS.replace(
                "{files}",
                &files("s.thread_id=ANY($4) AND $3::text[] IS NULL"),
            ),
            None,
        ),
        Filter::Change(_) => (
            AREAS.replace("{files}", &files("s.id=$4 AND $3::text[] IS NULL")),
            None,
        ),
        Filter::Own(..) => (
            AREAS.replace(
                "{files}",
                &files("s.thread_id=$4 AND s.repository_id=ANY($5) AND $3::text[] IS NULL"),
            ),
            None,
        ),
        Filter::Near { areas, .. } => (
            NEAR.replace("{near}", &build(NEAR_FILES, NEAR_FILTER))
                .replace(
                    "{picked}",
                    &format!("{NEAR_FILTER} AND s.thread_id IN (SELECT thread_id FROM t)")
                        .replace("{open_thread}", &open_thread()),
                )
                .replace(
                    "{files}",
                    &files(NEAR_FILTER).replace("FROM source_submissions s", "FROM picked s"),
                ),
            Some(*areas),
        ),
    };
    let query = sqlx::query(&sql)
        .bind(&GROUPING[..])
        .bind(quiet())
        .bind(only);
    let query = match filter {
        #[cfg(test)]
        Filter::Threads(threads) => query.bind(threads),
        Filter::Change(change) => query.bind(change),
        Filter::Own(thread, repositories) => query.bind(thread).bind(repositories),
        Filter::Near {
            project,
            thread,
            repositories,
            linking,
            ..
        } => query
            .bind(project)
            .bind(thread)
            .bind(repositories)
            .bind(overlap::ACTIVE_DAYS)
            .bind(linking)
            .bind(NEAREST as i64)
            .bind(
                linking
                    .iter()
                    .map(|path| path.trim_end_matches('/'))
                    .collect::<Vec<_>>(),
            ),
    };
    let mut found = Areas::new();
    for row in query.fetch_all(pool).await? {
        let at: chrono::DateTime<chrono::Utc> = row.get("at");
        let entry = found
            .entry(row.get("thread_id"))
            .or_insert_with(|| (Scope::new(), at, false));
        entry.1 = entry.1.max(at);
        entry.2 |= row.get::<bool, _>("open");
        let eligibility = entry
            .0
            .entry(Place {
                repository: row.get("repository"),
                path: Some(row.get("area")),
            })
            .or_default();
        *eligibility = (*eligibility).max(if row.get("links") {
            Eligibility::Recent
        } else if row.get("narrow") {
            Eligibility::Stale
        } else {
            Eligibility::Broad
        });
    }
    Ok(found)
}

/// Runs [`CHANGED`]: each thread's scope is one place, some area of the repository.
async fn changed(
    state: &AppState,
    project: Uuid,
    thread: Uuid,
    repositories: &[Uuid],
) -> AppResult<Areas> {
    let mut found = Areas::new();
    let sql = CHANGED.replace("{open_thread}", &open_thread()).replace(
        "{open}",
        &OPEN.replace("{link_days}", &LINK_DAYS.to_string()),
    );
    for row in sqlx::query(&sql)
        .bind(project)
        .bind(thread)
        .bind(repositories)
        .bind(overlap::ACTIVE_DAYS)
        .bind(NEAREST as i64)
        .fetch_all(&state.pool)
        .await?
    {
        let at: chrono::DateTime<chrono::Utc> = row.get("at");
        let entry = found
            .entry(row.get("thread_id"))
            .or_insert_with(|| (Scope::new(), at, false));
        entry.1 = entry.1.max(at);
        entry.2 |= row.get::<bool, _>("open");
        entry.0.insert(
            Place {
                repository: row.get("repository"),
                path: Some(ANY_AREA.to_owned()),
            },
            Eligibility::Broad,
        );
    }
    Ok(found)
}

/// The scope of each of `threads`: its changes' areas, and every repository a session joined
/// it from.
#[cfg(test)]
pub(crate) async fn scopes(
    pool: &sqlx::PgPool,
    org: Uuid,
    threads: &[Uuid],
) -> AppResult<HashMap<Uuid, Scope>> {
    let mut changes = areas(pool, Filter::Threads(threads)).await?;
    let mut sessions = session_repositories(pool, org, threads).await?;
    Ok(threads
        .iter()
        .map(|thread| {
            let changes = changes.remove(thread).map(|(scope, ..)| scope);
            let sessions = sessions.remove(thread).unwrap_or_default();
            (*thread, scope(changes.unwrap_or_default(), sessions))
        })
        .filter(|(_, scope)| !scope.is_empty())
        .collect())
}

/// Every repository a session joined each of `threads` from. A member who joined from two
/// repositories works in both; a join that named no repository takes none away.
#[cfg(test)]
async fn session_repositories(
    pool: &sqlx::PgPool,
    org: Uuid,
    threads: &[Uuid],
) -> AppResult<HashMap<Uuid, Vec<String>>> {
    let mut sessions: HashMap<Uuid, Vec<String>> = HashMap::new();
    for (thread, repository) in sqlx::query_as::<_, (Uuid, String)>(
        "SELECT DISTINCT e.resource_id,e.data->>'repository' FROM audit_events e \
         WHERE e.resource_id=ANY($2) AND e.action='local_session' AND e.org_id=$1 \
         AND e.data->>'repository' IS NOT NULL",
    )
    .bind(org)
    .bind(threads)
    .fetch_all(pool)
    .await?
    {
        if let Some(repository) = repository_name(&repository) {
            sessions.entry(thread).or_default().push(repository);
        }
    }
    Ok(sessions)
}

/// Notify on trial-merge conflicts and include quiet context. Never fail a raise.
pub(crate) async fn on_raise(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    submission: Uuid,
) -> Option<Value> {
    let linked = async {
        let repository: Option<Uuid> =
            sqlx::query_scalar("SELECT repository_id FROM source_submissions WHERE id=$1")
                .bind(submission)
                .fetch_optional(&state.pool)
                .await?;
        let Some(repository) = repository else {
            return Ok(None);
        };
        let mine = areas(&state.pool, Filter::Change(submission))
            .await?
            .remove(&thread)
            .map(|(scope, ..)| scope)
            .unwrap_or_default();
        let near = Near {
            repositories: vec![repository],
            sessions: true,
        };
        link(
            state,
            (actor, org, project, thread),
            mine,
            near,
            Some(submission),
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
/// threads' scopes; as [`on_raise`]. A session that names no repository adds nothing.
pub(crate) async fn on_join(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    thread: Uuid,
    repository: Option<&str>,
) -> Option<Value> {
    let named = repository.and_then(repository_name)?;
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
        // The project's repositories the session's name stands for.
        let repositories: Vec<Uuid> = sqlx::query_as::<_, (Uuid, String)>(
            "SELECT id,lower(full_name) FROM our_git_repositories WHERE project_id=$1",
        )
        .bind(project)
        .fetch_all(&state.pool)
        .await?
        .into_iter()
        .filter(|(_, full_name)| same_repository(full_name, &named))
        .map(|(id, _)| id)
        .collect();
        if repositories.is_empty() {
            return Ok(None);
        }
        // Where this thread works in the session's repository: its own changes there, else
        // the whole repository.
        let own = areas(&state.pool, Filter::Own(thread, &repositories))
            .await?
            .remove(&thread)
            .map(|(scope, ..)| scope)
            .unwrap_or_default();
        let near = Near {
            repositories,
            // Two sessions with no change between them share nothing yet.
            sessions: !own.is_empty(),
        };
        link(
            state,
            (actor, org, project, thread),
            scope(own, [named]),
            near,
            None,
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

/// A thread near a raise or join: what is shared, whether it likely still works there, and
/// when its newest change there moved.
type Found = (
    Uuid,
    Vec<Shared>,
    bool,
    Option<chrono::DateTime<chrono::Utc>>,
);

/// Where to look for the threads near a raise or join.
struct Near {
    /// The project's repositories the work is in.
    repositories: Vec<Uuid>,
    /// Whether threads with only a session there count: they do for work that has a change.
    sessions: bool,
}

/// The threads of `project` other than `thread` whose scope `mine` is inside, with what they
/// share, nearest first: a shared area that links, then any shared area, then the repository;
/// within each, threads with a change still waiting first, then the most recently changed.
async fn nearest(
    state: &AppState,
    (org, project, thread): (Uuid, Uuid, Uuid),
    mine: &Scope,
    near: &Near,
) -> AppResult<Vec<(Uuid, Vec<Shared>)>> {
    let mut own: Vec<String> = mine
        .keys()
        .filter_map(|place| place.path.as_deref().map(|path| area_root(path).to_owned()))
        .collect();
    own.sort();
    own.dedup();
    let changed = match own.is_empty() {
        // Only a repository is named: every thread with a change there counts, wherever.
        true => changed(state, project, thread, &near.repositories).await?,
        false => {
            let linking: Vec<String> = mine
                .iter()
                .filter(|(_, eligibility)| **eligibility == Eligibility::Recent)
                .filter_map(|(place, _)| place.path.as_ref().map(|path| format!("{path}/")))
                .collect();
            let near = Filter::Near {
                project,
                thread,
                repositories: &near.repositories,
                areas: &own,
                linking: &linking,
            };
            areas(&state.pool, near).await?
        }
    };
    let mut found: Vec<Found> = changed
        .iter()
        .map(|(id, (theirs, at, open))| (*id, shared(mine, theirs), *open, Some(*at)))
        .collect();
    if near.sessions {
        // Threads with a session in the repository and no change there yet, among the
        // project's most recently updated.
        let rows: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT DISTINCT e.resource_id,e.data->>'repository' FROM audit_events e \
             WHERE e.org_id=$1 AND e.action='local_session' AND e.data->>'repository' IS NOT NULL \
             AND e.resource_id IN (SELECT r.id FROM resources r WHERE r.org_id=$1 AND r.project_id=$2 AND r.kind='thread' \
               AND r.id<>$3 AND r.updated_at>now()-make_interval(days=>$4) ORDER BY r.updated_at DESC LIMIT $5) \
             AND NOT EXISTS(SELECT 1 FROM source_submissions s WHERE s.thread_id=e.resource_id \
               AND s.repository_id=ANY($6) AND s.state<>'rejected')",
        )
        .bind(org)
        .bind(project)
        .bind(thread)
        .bind(overlap::ACTIVE_DAYS)
        .bind(SESSION_THREADS)
        .bind(&near.repositories)
        .fetch_all(&state.pool)
        .await?;
        let mut sessions: HashMap<Uuid, Vec<String>> = HashMap::new();
        for (id, repository) in rows {
            if let Some(repository) = repository_name(&repository) {
                sessions.entry(id).or_default().push(repository);
            }
        }
        for (id, repositories) in sessions {
            found.push((
                id,
                shared(mine, &scope(Scope::new(), repositories)),
                true,
                None,
            ));
        }
    }
    found.retain(|(_, shared, ..)| !shared.is_empty());
    // A thread with a change still waiting is surely active; whether one whose changes all
    // settled is finished is read later, for the nearest only.
    found.sort_by_key(|(id, shared, open, at)| {
        let rank = match (links(shared), shared.iter().any(|s| s.place.path.is_some())) {
            (true, _) => 0,
            (false, true) => 1,
            (false, false) => 2,
        };
        (rank, !open, std::cmp::Reverse(*at), *id)
    });
    Ok(found
        .into_iter()
        .map(|(id, shared, ..)| (id, shared))
        .collect())
}

/// Match shared files and revisit known conflicts even when a push removes
/// the last common path. Only the former need a trip to Git.
#[derive(sqlx::FromRow)]
struct Pair {
    thread_id: Uuid,
    mine_id: Uuid,
    theirs_id: Uuid,
    mine: String,
    theirs: String,
    repository: String,
    compare: bool,
}

async fn pairs(
    pool: &sqlx::PgPool,
    submission: Uuid,
    project: Uuid,
    thread: Uuid,
) -> AppResult<Vec<Pair>> {
    Ok(sqlx::query_as(
        "SELECT * FROM (
           SELECT s.thread_id,m.id AS mine_id,s.id AS theirs_id,
                  m.head_sha AS mine,s.head_sha AS theirs,g.full_name AS repository,
                  m.head_sha<>s.head_sha AND EXISTS (
                    SELECT 1 FROM jsonb_array_elements(m.file_stats->'files') a
                    JOIN jsonb_array_elements(s.file_stats->'files') b ON (a->>'path')=(b->>'path')
                  ) AS compare
           FROM source_submissions m JOIN source_submissions s
             ON s.project_id=m.project_id AND s.repository_id=m.repository_id AND s.thread_id<>m.thread_id
           JOIN our_git_repositories g ON g.id=m.repository_id
           WHERE m.id=$1 AND m.project_id=$2 AND m.thread_id=$3
             AND m.state IN ('pending','held','approved') AND s.state IN ('pending','held','approved')
         ) p WHERE compare OR EXISTS (
           SELECT 1 FROM source_change_conflicts
           WHERE first_change=least(mine_id,theirs_id) AND second_change=greatest(mine_id,theirs_id)
         ) ORDER BY thread_id,theirs_id"
    ).bind(submission).bind(project).bind(thread).fetch_all(pool).await?)
}

/// A settled change can no longer contribute a path to any thread pair.
/// Its row is already locked by the merge or rejection transaction.
pub(crate) async fn clear_changes(conn: &mut sqlx::PgConnection, ids: &[Uuid]) -> AppResult<()> {
    sqlx::query(
        "DELETE FROM source_change_conflicts WHERE first_change=ANY($1) OR second_change=ANY($1)",
    )
    .bind(ids)
    .execute(conn)
    .await?;
    Ok(())
}

/// A close leaves changes open for review. Forget their conflicts so a
/// reopened thread starts fresh. Exclude concurrent writers until commit.
pub(crate) async fn clear_thread(conn: &mut sqlx::PgConnection, thread: Uuid) -> AppResult<()> {
    sqlx::query("SELECT id FROM workspace_threads WHERE id=$1 FOR NO KEY UPDATE")
        .bind(thread)
        .execute(&mut *conn)
        .await?;
    let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM source_submissions WHERE thread_id=$1")
        .bind(thread)
        .fetch_all(&mut *conn)
        .await?;
    clear_changes(conn, &ids).await
}

type Conflicts = BTreeMap<(Uuid, Uuid), Vec<String>>;

fn paths(conflicts: &Conflicts) -> Vec<String> {
    let mut files: Vec<_> = conflicts.values().flatten().cloned().collect();
    files.sort_unstable();
    files.dedup();
    files
}

/// Serialize both directions of the thread pair. Commits only validate the Git
/// read. The union across open changes determines whether to tell people again.
async fn record_conflicts(
    state: &AppState,
    (org, project, repo, thread): (Uuid, Uuid, Uuid, Uuid),
    other: &Candidate,
    results: &[(&Pair, Vec<String>)],
) -> AppResult<Option<(Vec<Shared>, Vec<String>, bool)>> {
    let Some((sample, _)) = results.first() else {
        return Ok(None);
    };
    let (a, b) = overlap::pair(thread, other.thread);
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("conflict:{repo}:{a}:{b}"))
        .execute(&mut *tx)
        .await?;
    let live: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT id,head_sha FROM source_submissions WHERE project_id=$1 AND repository_id=$2
         AND thread_id IN ($3,$4) AND state IN ('pending','held','approved') ORDER BY id FOR SHARE",
    )
    .bind(project)
    .bind(repo)
    .bind(a)
    .bind(b)
    .fetch_all(&mut *tx)
    .await?;
    // Serialize with a close, including a stopped delivery. Check closure in a
    // fresh statement after acquiring the locks in case we waited for it.
    sqlx::query("SELECT id FROM workspace_threads WHERE id IN ($1,$2) ORDER BY id FOR SHARE")
        .bind(a)
        .bind(b)
        .fetch_all(&mut *tx)
        .await?;
    if super::lifecycle::closed_as(&mut tx, a).await?.is_some()
        || super::lifecycle::closed_as(&mut tx, b).await?.is_some()
    {
        return Ok(None);
    }
    let live: HashMap<_, _> = live.into_iter().collect();
    let ids: Vec<_> = live.keys().copied().collect();
    let stored: Vec<(Uuid, Uuid, Vec<String>)> = sqlx::query_as(
        "SELECT first_change,second_change,files FROM source_change_conflicts
         WHERE first_change=ANY($1) AND second_change=ANY($1)",
    )
    .bind(&ids)
    .fetch_all(&mut *tx)
    .await?;
    let mut current: Conflicts = stored
        .into_iter()
        .map(|(l, r, files)| ((l, r), files))
        .collect();
    let previous = paths(&current);
    let mut checked = false;
    for (pair, files) in results {
        if live.get(&pair.mine_id) != Some(&pair.mine)
            || live.get(&pair.theirs_id) != Some(&pair.theirs)
        {
            continue;
        }
        checked = true;
        let key = overlap::pair(pair.mine_id, pair.theirs_id);
        if files.is_empty() {
            if current.remove(&key).is_some() {
                sqlx::query("DELETE FROM source_change_conflicts WHERE first_change=$1 AND second_change=$2")
                    .bind(key.0).bind(key.1).execute(&mut *tx).await?;
            }
        } else if current.get(&key) != Some(files) {
            sqlx::query(
                "INSERT INTO source_change_conflicts(first_change,second_change,files) VALUES($1,$2,$3)
                 ON CONFLICT(first_change,second_change) DO UPDATE SET files=EXCLUDED.files"
            ).bind(key.0).bind(key.1).bind(files).execute(&mut *tx).await?;
            current.insert(key, files.clone());
        }
    }
    let files = paths(&current);
    if !checked || files.is_empty() {
        tx.commit().await?;
        return Ok(None);
    }
    let shared: Vec<_> = files
        .iter()
        .map(|path| Shared {
            place: Place {
                repository: sample.repository.clone(),
                path: Some(path.clone()),
            },
            links: true,
            stale: false,
        })
        .collect();
    // A smaller set is still persisted. Only an entering path warrants a notice.
    let changed = files
        .iter()
        .any(|file| previous.binary_search(file).is_err());
    if changed {
        let data = json!({"matchedBy":"scope","conflictingFiles":files,
            "why":format!("The changes conflict in {}.", words(&shared)),
            "shared":shared.iter().map(Shared::json).collect::<Vec<_>>() });
        // A fresh occurrence needs its own history even when these paths
        // conflicted once before and have since merged cleanly.
        let key = format!("conflict:{}", Uuid::new_v4());
        overlap::record_link(&mut tx, org, project, thread, other, &key, &data).await?;
    }
    tx.commit().await?;
    Ok(Some((shared, files, changed)))
}

async fn link(
    state: &AppState,
    (actor, org, project, thread): (Uuid, Uuid, Uuid, Uuid),
    mine: Scope,
    near: Near,
    submission: Option<Uuid>,
) -> AppResult<Option<Value>> {
    let pairs = match submission {
        Some(id) => pairs(&state.pool, id, project, thread).await?,
        None => Vec::new(),
    };
    let mut nearest = nearest(state, (org, project, thread), &mine, &near).await?;
    nearest.truncate(NEAREST);
    let mut ids: Vec<_> = nearest.iter().map(|(id, _)| *id).collect();
    ids.extend(pairs.iter().map(|p| p.thread_id));
    if ids.is_empty() {
        return Ok(None);
    }
    let mut active = HashMap::new();
    for candidate in
        overlap::candidates(&state.pool, org, project, Some(thread), Some(&ids)).await?
    {
        if !candidate.finished
            && state
                .authz
                .check(actor, org, candidate.thread, "read")
                .await
                .is_ok()
        {
            active.insert(candidate.thread, candidate);
        }
    }
    let origin = state.config.origin();
    let origin = origin.trim_end_matches('/');
    let mut inside = Vec::new();
    let mut linked = std::collections::HashSet::new();
    if !pairs.is_empty() {
        let repo = near.repositories[0];
        crate::source::require_our_git_access(state, actor, org, project, repo, "git_read").await?;
        for group in pairs.chunk_by(|left, right| left.thread_id == right.thread_id) {
            let Some(other) = active.get(&group[0].thread_id) else {
                continue;
            };
            let mut results = Vec::new();
            for pair in group {
                let heads = [pair.mine.as_str(), pair.theirs.as_str()];
                let mut files = if pair.compare {
                    match crate::source::trial_merge(state, org, project, repo, heads).await {
                        Ok(files) => files,
                        Err(error) => {
                            tracing::warn!(%thread, other=%other.thread, %error, "Could not compare open changes");
                            continue;
                        }
                    }
                } else {
                    Vec::new()
                };
                files.sort_unstable();
                files.dedup();
                results.push((pair, files));
            }
            if let Some((shared, files, first)) =
                record_conflicts(state, (org, project, repo, thread), other, &results).await?
            {
                linked.insert(other.thread);
                let mut value = link_json(origin, other, &shared, Some(first));
                value["conflictingFiles"] = json!(files);
                inside.push((other.thread, value));
            }
        }
    }
    let conflicts = inside.len();
    for (id, mut shared) in nearest {
        let Some(other) = active.get(&id) else {
            continue;
        };
        if linked.contains(&id) {
            continue;
        }
        let reason = if links(&shared) {
            "unconfirmed"
        } else if shared.iter().any(|s| s.stale) {
            "stale"
        } else {
            "broad"
        };
        for area in &mut shared {
            area.links = false;
        }
        let mut value = link_json(origin, other, &shared, None);
        value["quietBecause"] = json!(reason);
        inside.push((id, value));
    }
    if inside.is_empty() {
        return Ok(None);
    }
    let limit = conflicts + overlap::SCOPE_LINKS;
    let more = inside.len().saturating_sub(limit);
    inside.truncate(limit);
    let ids: Vec<_> = inside.iter().map(|(id, _)| *id).collect();
    let details = details(state, org, &ids)
        .await
        .inspect_err(|error| {
            tracing::warn!(%thread,%error,"Could not read nearby threads' progress");
        })
        .ok();
    let described: Vec<_> = inside
        .into_iter()
        .map(|(id, link)| described(link, details.as_ref().and_then(|all| all.get(&id))))
        .collect();
    let notice = if conflicts == 0 {
        "Nearby work is shown for context. No conflict notice was sent.".to_owned()
    } else {
        let named = described[..conflicts]
            .iter()
            .map(|link| {
                format!(
                    "{} ({})",
                    link["title"].as_str().unwrap_or_default(),
                    link["where"].as_str().unwrap_or_default()
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "The trial merge found conflicts with {named}. Check the other thread's progress and coordinate the edits."
        )
    };
    Ok(Some(
        json!({"notice": notice,"links":described,"more":more}),
    ))
}

/// One linked or described thread, without what its people said: who, where, and whether the
/// two threads are linked.
fn link_json(origin: &str, other: &Candidate, shared: &[Shared], first: Option<bool>) -> Value {
    json!({
        "threadId": other.thread,
        "title": other.title,
        "owner": other.owner.as_ref().map(|(id, name)| json!({"id": id, "name": name})),
        "state": other.state,
        "shared": shared.iter().map(Shared::json).collect::<Vec<_>>(),
        "where": words(shared),
        "linked": first.is_some(),
        "firstLinked": first.unwrap_or(false),
        "studioUrl": crate::system_mcp::links::thread(origin, &other.thread.to_string()),
    })
}

/// A link with its thread's details, or, when they could not be read, the link alone, saying so.
fn described(mut link: Value, details: Option<&Value>) -> Value {
    match (link.as_object_mut(), details.and_then(Value::as_object)) {
        (Some(link), Some(details)) => link.extend(details.clone()),
        (Some(link), None) => {
            link.insert("detailsUnavailable".into(), json!(true));
        }
        _ => {}
    }
    link
}

/// What each of `threads`' people last said and what waits on it: its latest progress comment,
/// the help waiting on it, its holds in force and its "more coming" line.
async fn details(state: &AppState, org: Uuid, threads: &[Uuid]) -> AppResult<HashMap<Uuid, Value>> {
    let mut progress: HashMap<Uuid, Value> = sqlx::query(
        "SELECT DISTINCT ON (a.thread_id) a.thread_id,a.body,a.created_at,u.name FROM thread_activity a \
         LEFT JOIN users u ON u.id=a.actor_id \
         WHERE a.org_id=$1 AND a.thread_id=ANY($2) AND a.kind='comment' AND a.subject_kind IS NULL \
         AND a.data->>'kind' IS NULL AND a.body IS NOT NULL \
         ORDER BY a.thread_id,a.created_at DESC,a.id DESC",
    )
    .bind(org)
    .bind(threads)
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(|row| {
        (
            row.get("thread_id"),
            json!({
                "by": row.get::<Option<String>, _>("name"),
                "at": row.get::<chrono::DateTime<chrono::Utc>, _>("created_at"),
                "body": cut(&row.get::<String, _>("body")),
            }),
        )
    })
    .collect();
    let mut more_coming: HashMap<Uuid, String> = sqlx::query_as(
        "SELECT thread_id,reason FROM thread_closeouts WHERE thread_id=ANY($1) AND kind='more_coming' AND reason IS NOT NULL",
    )
    .bind(threads)
    .fetch_all(&state.pool)
    .await?
    .into_iter()
    .collect();
    // Help and holds are rare: one read says which threads have any, and only those are read.
    let waits: Vec<(Uuid, bool, bool)> = sqlx::query_as(
        "SELECT t.id, \
           EXISTS(SELECT 1 FROM thread_activity e WHERE e.org_id=$1 AND e.thread_id=t.id AND e.kind='comment' AND e.data->>'kind'='help'), \
           EXISTS(SELECT 1 FROM release_holds h WHERE h.thread_id=t.id AND h.ended_at IS NULL AND h.expires_at>now()) \
         FROM unnest($2::uuid[]) AS t(id)",
    )
    .bind(org)
    .bind(threads)
    .fetch_all(&state.pool)
    .await?;
    let mut found = HashMap::new();
    for (thread, helped, held) in waits {
        let (waiting, entries) = match helped {
            true => {
                let mut conn = state.pool.acquire().await?;
                crate::thread_conversation::help::waiting(&mut conn, org, thread, None).await?
            }
            false => (0, Vec::new()),
        };
        let holds = match held {
            true => {
                crate::managed_releases::thread_holds::in_force_on_thread(state, thread).await?
            }
            false => Vec::new(),
        };
        found.insert(
            thread,
            json!({
                "latestProgress": progress.remove(&thread),
                "help": {"waiting": waiting, "entries": entries},
                "holds": holds,
                "moreComing": more_coming.remove(&thread),
            }),
        );
    }
    Ok(found)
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

    fn touched(repository: &str, paths: &[&str]) -> Scope {
        change_places(repository, paths.iter().copied())
    }

    fn session(repository: &str) -> Scope {
        scope(Scope::new(), [repository.to_owned()])
    }

    const SYSTEM: &str = "gethamster/oss-system";

    #[test]
    fn a_repository_is_named_by_its_owner_and_name() {
        assert_eq!(repository_name(SYSTEM).as_deref(), Some(SYSTEM));
        assert_eq!(
            repository_name(" OSS-System ").as_deref(),
            Some("oss-system")
        );
        assert_eq!(
            repository_name("https://foundry.example/git/gethamster/oss-sre.git").as_deref(),
            Some("gethamster/oss-sre")
        );
        assert_eq!(
            repository_name("https://foundry.example/oss-sre").as_deref(),
            Some("oss-sre")
        );
        assert_eq!(repository_name("  "), None);
        assert_eq!(repository_name("https://foundry.example"), None);
    }

    #[test]
    fn full_names_decide_when_both_sides_have_one() {
        // A session may say the repository's own name for the one Our Git names in full.
        assert!(same_repository(SYSTEM, "oss-system"));
        assert!(same_repository("oss-system", "oss-system"));
        // Two owners' repositories of one name are not one repository.
        assert!(!same_repository("owner/utils", "other/utils"));
        assert!(same_repository("owner/utils", "owner/utils"));
        assert_eq!(
            shared(
                &touched("owner/utils", &["src/a.rs"]),
                &touched("other/utils", &["src/b.rs"])
            ),
            []
        );
        assert_eq!(
            shared(&touched("owner/utils", &["src/a.rs"]), &session("utils")).len(),
            1
        );
    }

    #[test]
    fn a_linking_area_is_below_the_app_or_crate_root() {
        let area = |path| area(path).map(|(area, _)| area);
        assert_eq!(
            area("apps/studio/server/src/lib.rs").as_deref(),
            Some("apps/studio/server/src")
        );
        assert_eq!(
            area("apps/agent/src/main.rs").as_deref(),
            Some("apps/agent/src")
        );
        assert_eq!(
            area("packages/identity/src/lib.rs").as_deref(),
            Some("packages/identity/src")
        );
        assert_eq!(
            area("contracts/v1/run.schema.json").as_deref(),
            Some("contracts/v1")
        );
        assert_eq!(area("./docs/readme.md").as_deref(), Some("docs"));
        // A file directly in a grouping folder belongs to the folder itself.
        assert_eq!(area("apps/README.md").as_deref(), Some("apps"));
        assert_eq!(area(""), None);
    }

    /// Failed on the first cut, where an area was the first folder alone: every change under
    /// apps/ linked with every other.
    #[test]
    fn changes_in_two_projects_under_apps_do_not_link() {
        let agent = touched(SYSTEM, &["apps/agent/src/check.rs"]);
        let studio = touched(SYSTEM, &["apps/studio/server/src/keys.rs"]);
        assert_eq!(shared(&agent, &studio), []);
        let also_studio = touched(SYSTEM, &["apps/studio/web/src/App.tsx"]);
        let met = shared(&studio, &also_studio);
        assert_eq!(
            met,
            [Shared {
                place: place(SYSTEM, Some("apps/studio")),
                links: false,
                stale: false,
            }]
        );
        assert!(!links(&met));
        let same_server = touched(SYSTEM, &["apps/studio/server/src/other.rs"]);
        assert!(!links(&shared(&studio, &same_server)));
        let chat = touched(SYSTEM, &["apps/studio/server/src/chat/prompts.rs"]);
        let other_chat = touched(SYSTEM, &["apps/studio/server/src/chat/slack.rs"]);
        let workspace = touched(SYSTEM, &["apps/studio/server/src/workspace/scope.rs"]);
        assert!(links(&shared(&chat, &other_chat)));
        assert!(!links(&shared(&chat, &workspace)));
    }

    /// Failed on the first cut, where any shared first segment linked: two threads that both
    /// touched Cargo.lock were linked and their people told.
    #[test]
    fn a_shared_lockfile_generated_file_or_root_file_never_links() {
        for (mine, theirs) in [
            (vec!["Cargo.lock"], vec!["Cargo.lock"]),
            (vec!["README.md"], vec!["README.md"]),
            (vec!["package.json"], vec!["package.json"]),
            (
                vec!["apps/studio/web/package-lock.json"],
                vec!["apps/studio/web/src/App.tsx"],
            ),
            (
                vec!["apps/studio/server/Cargo.lock"],
                vec!["apps/studio/server/Cargo.lock"],
            ),
            (
                vec!["apps/studio/web/dist/index.js"],
                vec!["apps/studio/web/dist/index.js"],
            ),
            (vec!["docs/site.min.js"], vec!["docs/guide.md"]),
        ] {
            let met = shared(&touched(SYSTEM, &mine), &touched(SYSTEM, &theirs));
            assert_eq!(met.len(), 1, "{mine:?} and {theirs:?} are still described");
            assert!(
                !links(&met),
                "{mine:?} and {theirs:?} must not link: {met:?}"
            );
        }
        // The same area links once both sides touched a file that says something there.
        let met = shared(
            &touched(
                SYSTEM,
                &[
                    "apps/studio/web/package-lock.json",
                    "apps/studio/web/src/billing/a.ts",
                ],
            ),
            &touched(SYSTEM, &["apps/studio/web/src/billing/b.ts"]),
        );
        assert!(links(&met), "{met:?}");
    }

    #[test]
    fn container_roots_require_a_shared_submodule() {
        for root in [
            "apps/studio/server/src",
            "apps/studio/web/src",
            "apps/agent/src",
            "packages/identity/src",
            "cmd/dashboard/internal/pkg",
            "crates/parser/lib",
        ] {
            let a = format!("{root}/a.rs");
            let b = format!("{root}/b.rs");
            assert!(
                !links(&shared(&touched(SYSTEM, &[&a]), &touched(SYSTEM, &[&b]))),
                "{root}"
            );
            let a = format!("{root}/tokens/a.rs");
            let b = format!("{root}/tokens/b.rs");
            assert!(
                links(&shared(&touched(SYSTEM, &[&a]), &touched(SYSTEM, &[&b]))),
                "{root}"
            );
        }
    }

    #[test]
    fn a_file_is_quiet_by_its_name_or_folder() {
        let links = |path| area(path).map(|(_, links)| links);
        for path in [
            "Cargo.lock",
            "apps/studio/web/package-lock.json",
            "apps/studio/web/pnpm-lock.yaml",
            "services/api/go.sum",
            "apps/studio/web/yarn.lock",
            "apps/studio/web/node_modules/x/index.js",
            "packages/sdk/dist/sdk.js",
            "crates/db/target/debug/build.rs",
            "docs/vendor/lib.js",
            "apps/studio/web/src/__generated__/types.ts",
            "apps/api/proto/run.pb.go",
            "apps/studio/web/src/routes.generated.ts",
            "apps/studio/web/src/App.test.tsx.snap",
            "LICENSE",
            "docs/guide.md",
            "contracts/interfaces.json",
            "cmd/dashboard/onboarding.go",
            "apps/studio/server/src/lib.rs",
            "apps/studio/web/src/locking.ts",
        ] {
            assert_eq!(links(path), Some(false), "{path}");
        }
        for path in [
            "apps/studio/server/src/workspace/scope.rs",
            "apps/studio/web/src/billing/prices.ts",
            "apps/studio/server/src/builder/mod.rs",
        ] {
            assert_eq!(links(path), Some(true), "{path}");
        }
    }

    #[test]
    fn a_sessions_repository_counts_whole_only_until_a_change_says_where() {
        let changes = touched(SYSTEM, &["apps/studio/server/src/lib.rs"]);
        let got = scope(changes, ["oss-system".to_owned(), "oss-sre".to_owned()]);
        assert_eq!(
            got.keys().cloned().collect::<Vec<_>>(),
            [
                place(SYSTEM, Some("apps/studio/server/src")),
                place("oss-sre", None)
            ]
        );
    }

    #[test]
    fn two_changes_share_only_the_areas_both_touch() {
        let mine = touched(
            SYSTEM,
            &["apps/studio/server/src/workspace/a.rs", "docs/a.md"],
        );
        let theirs = touched(
            SYSTEM,
            &["apps/studio/server/src/workspace/b.rs", "contracts/c.json"],
        );
        assert_eq!(
            shared(&mine, &theirs),
            [Shared {
                place: place(SYSTEM, Some("apps/studio/server/src/workspace")),
                links: true,
                stale: false,
            }]
        );
        // The same repository, different areas: not inside each other's scope.
        assert_eq!(
            shared(
                &touched(SYSTEM, &["docs/a.md"]),
                &touched(SYSTEM, &["contracts/c.json"])
            ),
            []
        );
        // Another repository never matches.
        assert_eq!(
            shared(
                &mine,
                &touched(
                    "gethamster/oss-sre",
                    &["apps/studio/server/src/workspace/a.rs"]
                )
            ),
            []
        );
    }

    #[test]
    fn a_change_and_a_session_with_no_change_yet_share_the_whole_repository_and_do_not_link() {
        let change = touched("gethamster/oss-sre", &["managed-releases/run.py"]);
        let whole = [Shared {
            place: place("gethamster/oss-sre", None),
            links: false,
            stale: false,
        }];
        assert_eq!(shared(&change, &session("oss-sre")), whole);
        assert_eq!(
            shared(&session("oss-sre"), &change),
            [Shared {
                place: place("oss-sre", None),
                links: false,
                stale: false,
            }]
        );
        assert!(!links(&whole));
        // Two sessions and no change yet: nothing either touched meets.
        assert_eq!(shared(&session("oss-sre"), &session("oss-sre")), []);
    }

    #[test]
    fn the_shared_places_read_in_plain_words() {
        let all = [
            Shared {
                place: place(SYSTEM, Some("apps/studio")),
                links: true,
                stale: false,
            },
            Shared {
                place: place(SYSTEM, Some("Cargo.lock")),
                links: false,
                stale: false,
            },
            Shared {
                place: place(SYSTEM, Some("contracts")),
                links: true,
                stale: false,
            },
        ];
        // The line names what links the threads, not the lockfile beside it.
        assert_eq!(words(&all), "oss-system: apps/studio, contracts");
        assert_eq!(words(&all[1..2]), "oss-system: Cargo.lock");
        assert_eq!(
            words(&[Shared {
                place: place("oss-sre", None),
                links: false,
                stale: false,
            }]),
            "oss-sre"
        );
    }

    /// Failed on the first cut, where a failed read after the owners were told dropped the
    /// whole block.
    #[test]
    fn a_link_whose_details_could_not_be_read_is_still_returned() {
        let other = Candidate {
            thread: Uuid::new_v4(),
            title: "Migrate key types".into(),
            brief: String::new(),
            private: false,
            owner: None,
            state: "open".into(),
            sessions: vec![],
            decisions: vec![],
            finished: false,
        };
        let met = [Shared {
            place: place(SYSTEM, Some("apps/studio")),
            links: true,
            stale: false,
        }];
        let link = link_json("http://localhost", &other, &met, Some(true));
        let bare = described(link.clone(), None);
        assert_eq!(bare["threadId"], json!(other.thread));
        assert_eq!(bare["linked"], true);
        assert_eq!(bare["firstLinked"], true);
        assert_eq!(bare["where"], "oss-system: apps/studio");
        assert_eq!(bare["detailsUnavailable"], true);
        assert!(bare.get("latestProgress").is_none());
        let full = described(
            link,
            Some(
                &json!({"latestProgress": null, "help": {"waiting": 0, "entries": []}, "holds": [], "moreComing": "Next part"}),
            ),
        );
        assert_eq!(full["moreComing"], "Next part");
        assert!(full.get("detailsUnavailable").is_none());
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
