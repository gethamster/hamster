//! Deterministic home-project selection for Slack asks, plus ambient channel project routing.
//!
//! Home-project selection for a new ask (a Slack thread already bound in `chat_asks` stays pinned
//! to its conversation's `project_id`, unless the speaker explicitly names another project they
//! can read there ([`named_project`]), which starts a new ask in that project). A Slack install has
//! no project of its own; only projects the speaker can read are candidates:
//! 1. **Explicit named project:** if the speaker explicitly names a non-archived project they can
//!    read (e.g. `"in Platform, ..."`), use it.
//! 2. **Channel mapping:** in a non-DM channel, intersect the channel's mapped projects
//!    (`slack_thread_list_project_channels` or `chat_installs.thread_list_channel`) with the
//!    speaker's readable active projects. One → that project; several → first by name; none →
//!    fall through.
//! 3. **Ongoing direct-message conversation:** its project, if readable.
//! 4. **Direct-message default:** in a DM, the speaker's own `/hamster project` choice
//!    (`chat_links.dm_project_id`), if readable.
//! 5. **First readable active project by name.** None → [`RouteOutcome::NoReadableProject`].
//!    An ask never gets a which-project prompt.
//!
//! No decision-model call or clarification prompt runs for Slack `@mentions` or DMs: Chief
//! searches across every project the conversation's audience can read via `projects.search` and
//! `projects.read`. Ambient bursts (`resolve_for_ambient`) still use Jev because they run before
//! any Chief turn.
use super::{
    Install, Message,
    ambient::{
        decide::{Answer, Answers, Question},
        provider, settings,
    },
};
use crate::{AppState, error::AppResult};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use std::collections::{BTreeMap, HashMap};
use uuid::Uuid;

/// Jev question key for selecting the target project (ambient routing).
const PROJECT_QUESTION: &str = "project";
/// Jev question key for classifying whether the message requests a write/create action (ambient).
const WRITE_QUESTION: &str = "is_write";
/// Minimum top-project probability to consider Jev confident.
const CONFIDENCE_MIN: f64 = 0.60;
/// Minimum margin between top-1 and top-2 project probabilities to avoid a tie.
const MARGIN_MIN: f64 = 0.15;
/// Minimum probability / margin to use Jev's best guess on an ambiguous ambient burst.
const READ_GUESS_MIN: f64 = 0.45;
const READ_GUESS_MARGIN: f64 = 0.05;
/// Maximum length of a project description snippet sent to Jev.
const DESCRIPTION_MAX_CHARS: usize = 240;
/// Most recent thread titles per candidate project sent to Jev.
const RECENT_THREADS_MAX: i64 = 12;
/// Maximum length of one recent thread title sent to Jev.
const THREAD_TITLE_MAX_CHARS: usize = 100;
/// Maximum length of the message text sent to Jev.
const MESSAGE_MAX_CHARS: usize = 2_000;
/// Maximum number of project names listed in a Slack reply footer before `+N`.
const FOOTER_MAX_PROJECTS: usize = 4;
/// How a person corrects a wrong pick: [`bare_project_reply`] takes the answer.
pub(crate) const WRONG_PROJECT: &str = "Wrong project? Reply with the right one.";

/// One non-archived candidate project the speaker is allowed to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectCandidate {
    pub id: Uuid,
    pub name: String,
    pub slug: String,
    pub description: Option<String>,
    pub repositories: Vec<String>,
    /// Titles of the project's most recently active shared threads: what the project works on,
    /// for the routing model. Loaded only for projects the speaker can read.
    pub recent_threads: Vec<String>,
}

/// How a project was chosen (used for logging and testing).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RouteReason {
    ChannelDirect,
    SingleProject,
    ExplicitOverride,
    Conversation,
    DmDefault,
    Fallback,
    JevConfident,
    JevBestGuess,
}

impl RouteReason {
    #[allow(dead_code)]
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::ChannelDirect => "channel_direct",
            Self::SingleProject => "single_project",
            Self::ExplicitOverride => "explicit_override",
            Self::Conversation => "conversation",
            Self::DmDefault => "dm_default",
            Self::Fallback => "fallback",
            Self::JevConfident => "jev_confident",
            Self::JevBestGuess => "jev_best_guess",
        }
    }
}

/// Outcome of selecting the home project for an inbound chat message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RouteOutcome {
    /// Use this project as the ask's home project.
    Routed {
        project_id: Uuid,
        reason: RouteReason,
    },
    /// An external (Slack Connect) channel is mapped to 1+ projects, none of which the speaker can
    /// read: refuse access instead of falling through to an unrelated internal project.
    ChannelAccessDenied,
    /// The speaker cannot read any active project in the organization.
    NoReadableProject,
    /// Ambient routing was unsure which project a burst belongs to. Asks never use this:
    /// an unclear Slack question falls back to the first readable project.
    AskProject(Vec<String>),
}

/// Returns every non-archived org project whose effective thread-list channel on `install_id` is
/// `conversation_id` (explicit per-project override to `conversation_id`, or no override row and
/// inherited `chat_installs.thread_list_channel = conversation_id`).
pub(crate) async fn mapped_projects_for_channel<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    install_id: Uuid,
    org_id: Uuid,
    conversation_id: &str,
) -> AppResult<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT p.id \
         FROM projects p \
         JOIN chat_installs i ON i.id = $1 AND i.org_id = p.org_id AND i.revoked_at IS NULL \
         LEFT JOIN slack_thread_list_project_channels pc \
           ON pc.install_id = i.id AND pc.project_id = p.id \
         WHERE p.org_id = $2 \
           AND p.archived_at IS NULL \
           AND ( \
             (pc.project_id IS NOT NULL AND pc.channel_id = $3) \
             OR (pc.project_id IS NULL AND i.thread_list_channel = $3) \
           ) \
         ORDER BY p.name, p.id",
    )
    .bind(install_id)
    .bind(org_id)
    .bind(conversation_id)
    .fetch_all(executor)
    .await?)
}

/// Loads non-archived projects in `org_id` (optionally restricted to `filter_ids`) that `actor_id`
/// can read, enriched with each project's short description and connected repository names.
/// Unreadable projects are filtered out before loading repositories so restricted metadata is
/// never fetched or passed to Jev.
pub(crate) async fn readable_candidates(
    state: &AppState,
    actor_id: Uuid,
    org_id: Uuid,
    filter_ids: Option<&[Uuid]>,
) -> AppResult<Vec<ProjectCandidate>> {
    let mut readable = readable_rows(state, actor_id, org_id, filter_ids).await?;
    attach_repositories(&state.pool, &mut readable).await?;
    attach_recent_threads(&state.pool, org_id, &mut readable).await?;
    Ok(readable)
}

/// The non-archived projects `actor_id` can read, without repositories or threads.
pub(super) async fn readable_rows(
    state: &AppState,
    actor_id: Uuid,
    org_id: Uuid,
    filter_ids: Option<&[Uuid]>,
) -> AppResult<Vec<ProjectCandidate>> {
    let rows = load_project_rows(&state.pool, org_id, filter_ids).await?;
    let mut readable = Vec::with_capacity(rows.len());
    for row in rows {
        if state
            .authz
            .check(actor_id, org_id, row.id, "read")
            .await
            .is_ok()
        {
            readable.push(row);
        }
    }
    Ok(readable)
}

/// Loads all non-archived projects in `org_id` (optionally restricted to `filter_ids`) with
/// descriptions and connected repository names. Used by org-wide ambient engagement.
pub(crate) async fn org_candidates(
    pool: &PgPool,
    org_id: Uuid,
    filter_ids: Option<&[Uuid]>,
) -> AppResult<Vec<ProjectCandidate>> {
    let mut candidates = load_project_rows(pool, org_id, filter_ids).await?;
    attach_repositories(pool, &mut candidates).await?;
    Ok(candidates)
}

async fn load_project_rows(
    pool: &PgPool,
    org_id: Uuid,
    filter_ids: Option<&[Uuid]>,
) -> AppResult<Vec<ProjectCandidate>> {
    if let Some(ids) = filter_ids
        && ids.is_empty()
    {
        return Ok(Vec::new());
    }
    let rows = match filter_ids {
        Some(ids) => {
            sqlx::query(
                "SELECT p.id, p.name, p.slug, \
                        COALESCE(NULLIF(trim(r.data->>'description'), ''), NULLIF(trim(r.data->>'brief'), '')) AS description \
                 FROM projects p \
                 LEFT JOIN resources r ON r.id = p.id AND r.org_id = p.org_id AND r.kind = 'project' \
                 WHERE p.org_id = $1 AND p.archived_at IS NULL AND p.id = ANY($2) \
                 ORDER BY p.name, p.id",
            )
            .bind(org_id)
            .bind(ids)
            .fetch_all(pool)
            .await?
        }
        None => {
            sqlx::query(
                "SELECT p.id, p.name, p.slug, \
                        COALESCE(NULLIF(trim(r.data->>'description'), ''), NULLIF(trim(r.data->>'brief'), '')) AS description \
                 FROM projects p \
                 LEFT JOIN resources r ON r.id = p.id AND r.org_id = p.org_id AND r.kind = 'project' \
                 WHERE p.org_id = $1 AND p.archived_at IS NULL \
                 ORDER BY p.name, p.id",
            )
            .bind(org_id)
            .fetch_all(pool)
            .await?
        }
    };
    Ok(rows
        .into_iter()
        .map(|row| ProjectCandidate {
            id: row.get("id"),
            name: row.get("name"),
            slug: row.get("slug"),
            description: row
                .get::<Option<String>, _>("description")
                .map(|d| truncate_chars(&d, DESCRIPTION_MAX_CHARS)),
            repositories: Vec::new(),
            recent_threads: Vec::new(),
        })
        .collect())
}

async fn attach_repositories(pool: &PgPool, candidates: &mut [ProjectCandidate]) -> AppResult<()> {
    if candidates.is_empty() {
        return Ok(());
    }
    let ids: Vec<Uuid> = candidates.iter().map(|c| c.id).collect();
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT project_id, full_name FROM ( \
             SELECT project_id, full_name FROM our_git_repositories WHERE project_id = ANY($1) \
             UNION \
             SELECT project_id, full_name FROM project_repositories WHERE project_id = ANY($1) \
         ) repos \
         ORDER BY project_id, full_name",
    )
    .bind(&ids)
    .fetch_all(pool)
    .await?;
    let mut by_project: HashMap<Uuid, Vec<String>> = HashMap::new();
    for (project_id, full_name) in rows {
        by_project.entry(project_id).or_default().push(full_name);
    }
    for candidate in candidates {
        if let Some(repos) = by_project.remove(&candidate.id) {
            candidate.repositories = repos;
        }
    }
    Ok(())
}

/// Attaches up to [`RECENT_THREADS_MAX`] titles of each candidate's most recently updated shared
/// (not private) threads. Repository lists overlap across projects, so these titles are what tells
/// the routing model which project already works on the ask's area. Callers pass only projects
/// the speaker can read.
async fn attach_recent_threads(
    pool: &PgPool,
    org_id: Uuid,
    candidates: &mut [ProjectCandidate],
) -> AppResult<()> {
    if candidates.is_empty() {
        return Ok(());
    }
    let ids: Vec<Uuid> = candidates.iter().map(|c| c.id).collect();
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT project_id, title FROM ( \
             SELECT r.project_id, t.title, \
                    row_number() OVER (PARTITION BY r.project_id ORDER BY r.updated_at DESC, r.id) AS n \
             FROM resources r JOIN workspace_threads t ON t.id = r.id \
             WHERE r.org_id = $1 AND r.kind = 'thread' AND NOT r.private \
               AND r.project_id = ANY($2) AND trim(t.title) <> '' \
         ) recent \
         WHERE n <= $3 \
         ORDER BY project_id, n",
    )
    .bind(org_id)
    .bind(&ids)
    .bind(RECENT_THREADS_MAX)
    .fetch_all(pool)
    .await?;
    let mut by_project: HashMap<Uuid, Vec<String>> = HashMap::new();
    for (project_id, title) in rows {
        by_project
            .entry(project_id)
            .or_default()
            .push(truncate_chars(title.trim(), THREAD_TITLE_MAX_CHARS));
    }
    for candidate in candidates {
        if let Some(titles) = by_project.remove(&candidate.id) {
            candidate.recent_threads = titles;
        }
    }
    Ok(())
}

/// Checks if the user explicitly names a candidate project via unambiguous phrasing such as
/// `"in Platform, ..."`, `"for System: ..."`, `"[Platform] ..."`, or `"... in Platform"`.
/// Matches ONLY against `candidates` (the speaker's readable projects) and returns `None` if
/// ambiguous or unmatched.
pub(crate) fn explicit_project_override(
    text: &str,
    candidates: &[ProjectCandidate],
) -> Option<usize> {
    let trimmed = text.trim();
    if trimmed.is_empty() || candidates.is_empty() {
        return None;
    }
    let lower = trimmed.to_lowercase();
    let mut best: Option<(usize, usize)> = None; // (candidate_idx, matched_len)
    let mut tied = false;

    for (idx, candidate) in candidates.iter().enumerate() {
        let mut names = vec![candidate.name.trim().to_lowercase()];
        let slug = candidate.slug.trim().to_lowercase();
        if !slug.is_empty() && slug != names[0] {
            names.push(slug);
        }
        let mut matched_len: Option<usize> = None;
        for name in names {
            if name.len() < 2 {
                continue;
            }
            if matches_explicit_phrase(&lower, &name) {
                matched_len = Some(matched_len.map_or(name.len(), |prev| prev.max(name.len())));
            }
        }
        if let Some(len) = matched_len {
            match best {
                None => {
                    best = Some((idx, len));
                    tied = false;
                }
                Some((_, prev_len)) if len > prev_len => {
                    best = Some((idx, len));
                    tied = false;
                }
                Some((_, prev_len)) if len == prev_len => {
                    tied = true;
                }
                _ => {}
            }
        }
    }

    if tied { None } else { best.map(|(idx, _)| idx) }
}

fn matches_explicit_phrase(lower: &str, name: &str) -> bool {
    // 1. Bracketed prefix: "[platform] ..."
    if let Some(rest) = lower.strip_prefix('[')
        && let Some(after) = rest.strip_prefix(name)
        && after.starts_with(']')
    {
        return true;
    }
    // 2. Leading "in/for/under [the] [project] <name>[, : -]"
    const LEAD_PREPOSITIONS: &[&str] = &["in ", "for ", "under "];
    for prep in LEAD_PREPOSITIONS {
        if let Some(rest) = lower.strip_prefix(prep) {
            let rest = rest.trim_start();
            for candidate_rest in strip_optional_project_qualifiers(rest) {
                if let Some(after) = candidate_rest.strip_prefix(name) {
                    let after_trimmed = after.trim_start();
                    let after_project = after_trimmed
                        .strip_prefix("project")
                        .filter(|s| s.is_empty() || !s.starts_with(char::is_alphanumeric))
                        .unwrap_or(after);
                    if after_project.is_empty()
                        || after_project.starts_with([',', ':', ';', '\n'])
                        || after_project.starts_with("- ")
                        || after_project.starts_with("— ")
                        || after_project.starts_with(" —")
                        || after_project.starts_with(" -")
                    {
                        return true;
                    }
                }
            }
        }
    }
    // 3. Leading "<name>: ..."
    if let Some(after) = lower.strip_prefix(name)
        && after.starts_with(':')
    {
        return true;
    }
    // 4. Trailing "... in/for/under [the] [project] <name>[ project][?.!]"
    let no_punct = lower.trim_end_matches(['?', '.', '!', ' ']);
    let suffixes = [
        format!(" in {name}"),
        format!(" in project {name}"),
        format!(" in the {name} project"),
        format!(" for {name}"),
        format!(" for project {name}"),
        format!(" for the {name} project"),
        format!(" under {name}"),
        format!(" under project {name}"),
        format!(" under the {name} project"),
    ];
    suffixes.iter().any(|suffix| no_punct.ends_with(suffix))
}

/// Lowercase with single spaces, for the whole-word matching below.
fn normalized(text: &str) -> String {
    let text = text.to_lowercase().replace('’', "'");
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Where `phrase` stands in `text` on word boundaries. A hyphen or underscore joins a word.
fn whole_word_spans(text: &str, phrase: &str) -> Vec<std::ops::Range<usize>> {
    let inside_word = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_');
    text.match_indices(phrase)
        .map(|(start, _)| start..start + phrase.len())
        .filter(|at| {
            !text[..at.start].ends_with(inside_word) && !text[at.end..].starts_with(inside_word)
        })
        .collect()
}

fn project_names(candidate: &ProjectCandidate) -> impl Iterator<Item = String> {
    [&candidate.name, &candidate.slug]
        .map(|name| normalized(name))
        .into_iter()
        .filter(|name| name.len() > 1)
}

/// Words that can turn a named project into the wrong one: "not in the control project", "like
/// the control project has".
const DOUBT: [&str; 12] = [
    "not", "unlike", "like", "as", "than", "except", "without", "instead", "same", "similar",
    "compared", "copy",
];

/// Words that refuse or complain, so the project a message names is not certain.
const REFUSAL: [&str; 6] = ["no", "never", "cannot", "stop", "wrong", "remove"];

/// Whether `chosen` is the only project the text names, with no word that negates or compares.
/// Narrow on purpose: a missed name costs one reply, a wrong one sets up the wrong project.
fn names_only(text: &str, chosen: &ProjectCandidate, candidates: &[ProjectCandidate]) -> bool {
    let text = normalized(text);
    // "I'd like telemetry for control" asks; it compares nothing.
    if text
        .replace("would like", "")
        .replace("'d like", "")
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .any(|word| DOUBT.contains(&word) || word.ends_with("n't"))
    {
        return false;
    }
    let spans = |candidate: &ProjectCandidate| -> Vec<_> {
        project_names(candidate)
            .flat_map(|name| whole_word_spans(&text, &name))
            .collect()
    };
    let own = spans(chosen);
    // A shorter name inside the chosen one is not another project.
    candidates
        .iter()
        .filter(|c| c.id != chosen.id)
        .all(|other| {
            spans(other)
                .iter()
                .all(|at| own.iter().any(|o| o.start <= at.start && at.end <= o.end))
        })
}

/// Openings of a clause that only says which project this is: "It is the knowledge project."
const THIS_IS: [&str; 10] = [
    "it is",
    "it's",
    "its",
    "this is",
    "that is",
    "that's",
    "my app is",
    "the app is",
    "i mean",
    "i meant",
];

/// Words that go on after a project's name, so "control flow" or "control's" is not that name.
const AFTER_NAME: [&str; 6] = ["called", "named", "so", "for", "in", "please"];

/// Words that ask for something, before the project's name in the same clause.
const REQUEST: [&str; 7] = [
    "setup", "create", "add", "connect", "enable", "want", "need",
];

/// Whether the clause up to a project's name asks for something. "We set up telemetry for
/// control" says what they have.
fn requests(clause: &str) -> bool {
    let clause = clause.trim_start();
    let told = clause.starts_with("we set up")
        || clause.starts_with("i set up")
        || clause.contains("ve set up");
    !told
        && (["set up", "would like", "'d like"]
            .iter()
            .any(|phrase| clause.contains(phrase))
            || clause
                .split(|c: char| !c.is_alphanumeric())
                .any(|word| REQUEST.contains(&word)))
}

/// Whether a message about telemetry asks for it in the project without the word "project":
/// "create a telemetry application for noodler called noodler-cloudflare". A statement about
/// the project, or a line the person quoted, asks for nothing.
fn telemetry_for(text: &str, name: &str) -> bool {
    let own: Vec<_> = text
        .lines()
        .filter(|line| {
            !line.trim_start().starts_with(['>']) && !line.trim_start().starts_with("&gt;")
        })
        .map(normalized)
        .collect();
    let all = own.join(" ");
    super::telemetry_guess::mentions_telemetry(&all)
        // "We already have telemetry for control" says where it is, not where to add it.
        && !all.split(' ').any(|word| word == "already")
        && !is_environment(name)
        && own.iter().any(|line| {
            whole_word_spans(line, name).iter().any(|at| {
                let (before, after) = (line[..at.start].trim_end(), &line[at.end..]);
                // "node.js" and "control.example.com" go on after the dot.
                let ends = after.is_empty()
                    || after.starts_with([',', '!', '?', ';'])
                    || (after.starts_with(['.', ':'])
                        && after[1..].chars().next().is_none_or(|c| c == ' '));
                let clause = [". ", "! ", "? ", ", ", "; ", ": "]
                    .iter()
                    .filter_map(|mark| before.rfind(mark))
                    .max()
                    .map_or(before, |start| &before[start + 1..]);
                matches!(
                    before.rsplit(' ').next(),
                    Some("for" | "in" | "under")
                ) && requests(clause)
                    && (ends
                        || after
                            .split_whitespace()
                            .next()
                            .is_some_and(|word| AFTER_NAME.contains(&word)))
            })
        })
}

/// Whether a project's name is also an environment's: "in production" then names no project.
fn is_environment(name: &str) -> bool {
    use crate::telemetry::application::{ENVIRONMENTS, environment};
    ENVIRONMENTS.contains(&environment(name).as_str())
}

/// Whether a reply in a thread that is on `project` asks for something in that project by name,
/// so it is no longer a guess. A name that only ends the reply can be a complaint: "why would
/// you look in control?".
pub(crate) fn names_home(text: &str, project: Uuid, readable: &[ProjectCandidate]) -> bool {
    project_in_sentence(text, readable).is_some_and(|idx| readable[idx].id == project)
        && names_clearly(text, project, readable)
}

/// The one project a message names mid-sentence, as "the/our/my NAME project" or "project NAME"
/// at the start of a clause or after "for", "so", "in", "on" or "to", when [`names_only`] holds.
/// After [`THIS_IS`] the clause must also end at "NAME project", with the line or a mark other
/// than "?": "it is the knowledge project's bug" chooses nothing.
/// A message about telemetry can leave out "project" ([`telemetry_for`]).
/// Used only where routing would otherwise guess, so it never overrides a channel mapped to one
/// project, or a thread: there, "does the control project do this too?" is not a move.
fn project_in_sentence(text: &str, candidates: &[ProjectCandidate]) -> Option<usize> {
    let normal = normalized(text);
    let lines: Vec<_> = text.lines().map(normalized).collect();
    let starts_clause =
        |before: &str| before.is_empty() || before.ends_with(['.', '!', '?', ':', ',', ';']);
    let opens_clause = |start: usize| {
        let before = normal[..start].trim_end();
        starts_clause(before)
            || matches!(
                before.rsplit(' ').next(),
                Some("for" | "so" | "in" | "on" | "to")
            )
    };
    let is_whole_clause = |line: &str, clause: &str| {
        whole_word_spans(line, clause).iter().any(|at| {
            let after = line[at.end..].trim_start();
            starts_clause(line[..at.start].trim_end())
                && (after.is_empty() || after.starts_with(['.', ',', '!', ';', ':']))
        })
    };
    let says_this_is = |phrase: &str| {
        phrase.ends_with(" project")
            && THIS_IS.iter().any(|this_is| {
                let clause = format!("{this_is} {phrase}");
                lines.iter().any(|line| is_whole_clause(line, &clause))
            })
    };
    let mut named = candidates.iter().enumerate().filter(|(_, candidate)| {
        project_names(candidate).any(|name| {
            telemetry_for(text, &name)
                || ["the ", "our ", "my "]
                    .iter()
                    .flat_map(|lead| {
                        [
                            format!("{lead}{name} project"),
                            format!("{lead}project {name}"),
                        ]
                    })
                    .chain([format!("project {name}")])
                    .any(|phrase| {
                        says_this_is(&phrase)
                            || whole_word_spans(&normal, &phrase)
                                .iter()
                                .any(|at| opens_clause(at.start))
                    })
        }) && names_only(text, candidate, candidates)
    });
    let (idx, _) = named.next()?;
    named.next().is_none().then_some(idx)
}

/// Whether the text makes `project` certain: the whole message is its name, or it is the only
/// project the message names, with no [`REFUSAL`], and not only as an environment. A name can
/// route a message without making the project certain.
pub(crate) fn names_clearly(text: &str, project: Uuid, readable: &[ProjectCandidate]) -> bool {
    bare_project_reply(text, readable).is_some_and(|idx| readable[idx].id == project)
        || readable
            .iter()
            .find(|c| c.id == project)
            .is_some_and(|chosen| {
                let normal = normalized(text);
                let refuses = normal
                    .split(|c: char| !c.is_alphanumeric())
                    .any(|word| REFUSAL.contains(&word));
                let environment = super::telemetry_guess::mentions_telemetry(&normal)
                    && project_names(chosen).any(|name| is_environment(&name))
                    && !project_names(chosen).any(|name| {
                        [format!("{name} project"), format!("project {name}")]
                            .iter()
                            .any(|phrase| !whole_word_spans(&normal, phrase).is_empty())
                    });
                !refuses && !environment && names_only(text, chosen, readable)
            })
}

fn strip_optional_project_qualifiers(rest: &str) -> Vec<&str> {
    let mut out = vec![rest];
    if let Some(s) = rest.strip_prefix("the ") {
        let s = s.trim_start();
        out.push(s);
        if let Some(s2) = s.strip_prefix("project ") {
            out.push(s2.trim_start());
        }
    }
    if let Some(s) = rest.strip_prefix("project ") {
        out.push(s.trim_start());
    }
    out
}

/// Builds the state text passed to Jev for ambient channel project routing.
pub(crate) fn routing_state(
    message_text: &str,
    direct: bool,
    candidates: &[ProjectCandidate],
) -> String {
    let mut sections = Vec::new();
    let surface = if direct {
        "a Slack direct message"
    } else {
        "a Slack channel"
    };
    sections.push(format!(
        "A team member sent a message in {surface} and we need to route it to the right project."
    ));
    sections.push(format!(
        "New message to route:\n{}",
        truncate_chars(message_text.trim(), MESSAGE_MAX_CHARS)
    ));
    let listed: Vec<String> = candidates
        .iter()
        .enumerate()
        .map(|(idx, c)| format_candidate_line(idx, c))
        .collect();
    sections.push(format!("Candidate projects:\n{}", listed.join("\n")));
    sections.join("\n\n")
}

fn format_candidate_line(idx: usize, candidate: &ProjectCandidate) -> String {
    let mut parts = vec![format!("[p{idx}] {}", candidate.name)];
    if let Some(desc) = candidate.description.as_deref().filter(|d| !d.is_empty()) {
        parts.push(format!("Description: {desc}"));
    }
    if !candidate.repositories.is_empty() {
        parts.push(format!(
            "Repositories: {}",
            candidate.repositories.join(", ")
        ));
    }
    if !candidate.recent_threads.is_empty() {
        parts.push(format!(
            "Recent threads: {}",
            candidate.recent_threads.join("; ")
        ));
    }
    parts.join(" — ")
}

/// Builds the Jev questions for project routing (1 choice question over candidates + 1 yes/no
/// write-intent question, answered in a single model-broker call).
pub(crate) fn routing_questions(candidates: &[ProjectCandidate]) -> Vec<Question> {
    let options: Vec<(String, String)> = candidates
        .iter()
        .enumerate()
        .map(|(idx, c)| (format!("p{idx}"), format_candidate_line(idx, c)))
        .collect();
    vec![
        Question::Choice {
            key: PROJECT_QUESTION.into(),
            instructions: "Which candidate project does the new message belong to? If the user explicitly names a project, always choose that project. Repositories are shared between projects, so judge mainly by which project's recent threads already work on the same product area or screen. If the message is a short follow-up to a recent DM turn on the same topic, stay with that turn's project; if it starts a new topic, route to the project for the new topic.".into(),
            options,
        },
        Question::YesNo {
            key: WRITE_QUESTION.into(),
            instructions: "Does the new message ask to create, open, start, update, or change work (such as a thread, decision, proposal, change, or delivery), rather than only asking a question or checking status?".into(),
            criteria: Some((
                "It asks to create, open, start, modify, or record work in a project.".into(),
                "It only asks a question, checks status, summarizes, or reads existing information.".into(),
            )),
        },
    ]
}

/// Pure decision combiner for Jev's ambient project routing answers.
pub(crate) fn decide_from_answers(
    answers: &Answers,
    candidates: &[ProjectCandidate],
) -> RouteOutcome {
    if candidates.is_empty() {
        return RouteOutcome::NoReadableProject;
    }
    if candidates.len() == 1 {
        return RouteOutcome::Routed {
            project_id: candidates[0].id,
            reason: RouteReason::SingleProject,
        };
    }

    let probs: &BTreeMap<String, f64> = match answers.get(PROJECT_QUESTION) {
        Some(Answer::Choice(map)) => map,
        _ => {
            return RouteOutcome::AskProject(candidates.iter().map(|c| c.name.clone()).collect());
        }
    };

    let mut ranked: Vec<(usize, f64)> = candidates
        .iter()
        .enumerate()
        .map(|(idx, _)| {
            let key = format!("p{idx}");
            let p = probs
                .get(&key)
                .copied()
                .filter(|v| v.is_finite())
                .unwrap_or(0.0);
            (idx, p)
        })
        .collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let (top_idx, p1) = ranked[0];
    let (_, p2) = ranked[1];
    let margin = p1 - p2;

    if p1 >= CONFIDENCE_MIN && margin >= MARGIN_MIN {
        return RouteOutcome::Routed {
            project_id: candidates[top_idx].id,
            reason: RouteReason::JevConfident,
        };
    }

    if p1 >= READ_GUESS_MIN && margin >= READ_GUESS_MARGIN {
        return RouteOutcome::Routed {
            project_id: candidates[top_idx].id,
            reason: RouteReason::JevBestGuess,
        };
    }

    RouteOutcome::AskProject(candidates.iter().map(|c| c.name.clone()).collect())
}

/// Deterministic home-project rule for an inbound Slack `@mention` or DM that is not pinned to an
/// existing `chat_asks` thread (no model call, no clarification prompt). A Slack install has no
/// project of its own; when the message does not make the project clear, the first readable
/// active project by name is home:
/// 0. In an external (Slack Connect) channel (`external && !direct`) with mapped projects: the
///    channel mapping is an allow-list, not a default. If none of the mapped projects are readable
///    by the speaker, return [`RouteOutcome::ChannelAccessDenied`]; otherwise resolve strictly
///    within the readable mapped set (one -> that one; a name in the message; several -> first
///    by name).
/// 1. Explicit project named in `message_text` (matched only against `all_readable`).
/// 2. In an internal channel (`!direct`): mapped projects in `all_readable` (one -> that one;
///    several -> the one named mid-sentence, else first by name; none -> fall through, since an
///    internal channel mapping is a default rather than a fence).
/// 3. The project named mid-sentence ([`project_in_sentence`]): every later step is a guess.
/// 4. `conversation_project_id`, the project of the ongoing direct-message conversation, if
///    readable.
/// 5. In a direct message, `dm_default_project_id` (the speaker's own `/hamster project` choice)
///    if readable.
/// 6. First readable active project by name; none -> [`RouteOutcome::NoReadableProject`].
pub(crate) fn resolve_home_project(
    message_text: &str,
    direct: bool,
    external: bool,
    mapped_channel_projects: &[Uuid],
    conversation_project_id: Option<Uuid>,
    dm_default_project_id: Option<Uuid>,
    all_readable: &[ProjectCandidate],
) -> RouteOutcome {
    if all_readable.is_empty() {
        return RouteOutcome::NoReadableProject;
    }
    let readable = |id: Option<Uuid>| id.filter(|id| all_readable.iter().any(|c| c.id == *id));
    let mapped_readable: Vec<&ProjectCandidate> = if direct {
        Vec::new()
    } else {
        all_readable
            .iter()
            .filter(|c| mapped_channel_projects.contains(&c.id))
            .collect()
    };

    // 0. External (Slack Connect) channel with mapped projects: enforce mapped allow-list.
    if external && !direct && !mapped_channel_projects.is_empty() {
        if mapped_readable.is_empty() {
            return RouteOutcome::ChannelAccessDenied;
        }
        let owned: Vec<ProjectCandidate> = mapped_readable.iter().map(|c| (*c).clone()).collect();
        if let Some(idx) = explicit_project_override(message_text, &owned) {
            return routed(owned[idx].id, RouteReason::ExplicitOverride);
        }
        return mapped_home(message_text, &mapped_readable);
    }

    // 1. Explicit project name in the message.
    if let Some(idx) = explicit_project_override(message_text, all_readable) {
        return routed(all_readable[idx].id, RouteReason::ExplicitOverride);
    }

    // 2. Channel-mapped readable projects (internal non-DM channels).
    if !mapped_readable.is_empty() {
        return mapped_home(message_text, &mapped_readable);
    }

    // 3. A project named mid-sentence, before the guesses below.
    if let Some(idx) = project_in_sentence(message_text, all_readable) {
        return routed(all_readable[idx].id, RouteReason::ExplicitOverride);
    }

    // 4. The ongoing direct-message conversation's project.
    if let Some(project_id) = readable(conversation_project_id) {
        return routed(project_id, RouteReason::Conversation);
    }

    // 5. The speaker's own direct-message default.
    if direct && let Some(project_id) = readable(dm_default_project_id) {
        return routed(project_id, RouteReason::DmDefault);
    }

    // 6. First readable active project by name. Candidates are loaded `ORDER BY name, id`.
    let reason = if all_readable.len() == 1 {
        RouteReason::SingleProject
    } else {
        RouteReason::Fallback
    };
    routed(all_readable[0].id, reason)
}

fn routed(project_id: Uuid, reason: RouteReason) -> RouteOutcome {
    RouteOutcome::Routed { project_id, reason }
}

/// The one mapped project. Of several, the one named mid-sentence, else the first by name.
fn mapped_home(text: &str, mapped: &[&ProjectCandidate]) -> RouteOutcome {
    match mapped {
        [] => RouteOutcome::NoReadableProject,
        [only] => routed(only.id, RouteReason::ChannelDirect),
        [first, ..] => {
            let owned: Vec<ProjectCandidate> = mapped.iter().map(|c| (*c).clone()).collect();
            match project_in_sentence(text, &owned) {
                Some(idx) => routed(owned[idx].id, RouteReason::ExplicitOverride),
                None => routed(first.id, RouteReason::ChannelDirect),
            }
        }
    }
}

/// Whether the home project was only a guess: the message does not clearly name it and the person
/// can use others. A channel mapped to one readable project is a choice; one mapped to several is
/// not. An earlier conversation or a direct message's default is not a choice for this message.
fn is_guess(
    text: &str,
    route: &RouteOutcome,
    mapped: &[Uuid],
    readable: &[ProjectCandidate],
) -> bool {
    let RouteOutcome::Routed { project_id, reason } = route else {
        return false;
    };
    match reason {
        RouteReason::SingleProject => false,
        RouteReason::ExplicitOverride => {
            readable.len() > 1 && !names_clearly(text, *project_id, readable)
        }
        RouteReason::ChannelDirect => {
            readable.iter().filter(|c| mapped.contains(&c.id)).count() > 1
        }
        _ => readable.len() > 1,
    }
}

/// Resolves the home project for an inbound Slack `@mention` or DM that is NOT already pinned to an
/// existing `chat_asks` thread, using the deterministic fixed home-project rule (zero model calls).
/// Also returns the readable choices and whether the home was only a guess ([`is_guess`]).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn resolve_for_message(
    state: &AppState,
    install: &Install,
    actor_id: Uuid,
    org_id: Uuid,
    link: Uuid,
    conversation_project_id: Option<Uuid>,
    external: bool,
    message: &Message,
) -> AppResult<(RouteOutcome, Vec<ProjectCandidate>, bool)> {
    let all_readable = readable_rows(state, actor_id, org_id, None).await?;
    let (mapped, dm_default) = if message.direct {
        let dm_default: Option<Uuid> =
            sqlx::query_scalar("SELECT dm_project_id FROM chat_links WHERE id=$1")
                .bind(link)
                .fetch_optional(&state.pool)
                .await?
                .flatten();
        (Vec::new(), dm_default)
    } else {
        let mapped =
            mapped_projects_for_channel(&state.pool, install.id, org_id, &message.conversation)
                .await?;
        (mapped, None)
    };
    let route = resolve_home_project(
        &message.text,
        message.direct,
        external,
        &mapped,
        conversation_project_id,
        dm_default,
        &all_readable,
    );
    let guess = is_guess(&message.text, &route, &mapped, &all_readable);
    let mut choices = all_readable;
    if external && !mapped.is_empty() {
        choices.retain(|candidate| mapped.contains(&candidate.id));
    }
    Ok((route, choices, guess))
}

/// The project a thread reply names by itself ("Platform Operations", "use platform", "it's
/// in System."): the whole reply is a readable project's name or slug, after an optional lead-in.
/// "control, not Atlas" and "no, control" count too: each other part must be "no" or "not NAME".
/// This is how a person corrects a wrong pick without a prompt.
pub(crate) fn bare_project_reply(text: &str, candidates: &[ProjectCandidate]) -> Option<usize> {
    // "Platform please" is the name too.
    let polite = text.trim().trim_end_matches(['.', '!']).to_lowercase();
    let text = polite
        .strip_suffix("please")
        .filter(|rest| rest.ends_with([' ', ',']))
        .map_or(text, |rest| rest.trim_end_matches([' ', ',']));
    if let Some(idx) = bare_project_name(text, candidates) {
        return Some(idx);
    }
    let text = normalized(text).replace(" but ", ",").replace(". ", ",");
    let mut chosen = None;
    let mut rejected = Vec::new();
    for (n, part) in text.split([',', ';']).map(str::trim).enumerate() {
        if part.is_empty() || (n == 0 && part == "no") {
            continue;
        }
        if let Some(name) = part.strip_prefix("not ") {
            rejected.push(bare_project_name(name, candidates)?);
        } else if chosen
            .replace(bare_project_name(part, candidates)?)
            .is_some()
        {
            return None;
        }
    }
    chosen.filter(|idx| !rejected.contains(idx))
}

fn bare_project_name(text: &str, candidates: &[ProjectCandidate]) -> Option<usize> {
    let lower = text.trim().to_lowercase();
    let mut rest = lower
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_string();
    for lead in [
        "i meant ",
        "i mean ",
        "it's in ",
        "its in ",
        "it is in ",
        "it's ",
        "use ",
        "try ",
        "redo in ",
        "in ",
        "for ",
        "the ",
        "project ",
    ] {
        while let Some(after) = rest.strip_prefix(lead) {
            rest = after.trim_start().to_string();
        }
    }
    let rest = rest.trim_end_matches(" project").trim();
    if rest.is_empty() {
        return None;
    }
    candidates
        .iter()
        .position(|c| c.name.trim().to_lowercase() == rest || c.slug.trim().to_lowercase() == rest)
}

/// Formats the subtle Slack reply footer from the projects cited during a turn (home project first,
/// then alphabetically by name, at most [`FOOTER_MAX_PROJECTS`] names then `+N`). No cited project
/// means the reply used no project data (small talk, a greeting), so it gets no footer.
pub(crate) fn format_project_cue(
    home_project_id: Uuid,
    cited: &[(Uuid, String)],
) -> Option<String> {
    let mut unique: Vec<(Uuid, String)> = Vec::new();
    for (id, name) in cited {
        let trimmed = name.trim();
        if trimmed.is_empty() || unique.iter().any(|(seen, _)| seen == id) {
            continue;
        }
        unique.push((*id, trimmed.to_owned()));
    }
    if unique.is_empty() {
        return None;
    }
    unique.sort_by(|a, b| {
        let a_home = a.0 == home_project_id;
        let b_home = b.0 == home_project_id;
        b_home
            .cmp(&a_home)
            .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.0.cmp(&b.0))
    });
    if unique.len() == 1 {
        return Some(format!("Project: {}", unique[0].1));
    }
    let shown: Vec<&str> = unique
        .iter()
        .take(FOOTER_MAX_PROJECTS)
        .map(|(_, name)| name.as_str())
        .collect();
    if unique.len() > FOOTER_MAX_PROJECTS {
        let extra = unique.len() - FOOTER_MAX_PROJECTS;
        Some(format!("Projects: {} +{extra}", shown.join(", ")))
    } else {
        Some(format!("Projects: {}", shown.join(", ")))
    }
}

/// Computed Slack reply footer cue alongside whether the turn spanned multiple projects.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct ProjectCue {
    pub(crate) label: Option<String>,
    pub(crate) multi_project: bool,
}

/// Studio resource and project UUIDs referenced by a Chief reply.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct ReplyLinkIds {
    pub(crate) resources: Vec<Uuid>,
    pub(crate) projects: Vec<Uuid>,
}

fn push_unique_uuid(target: &mut Vec<Uuid>, id: Uuid) {
    if !target.contains(&id) {
        target.push(id);
    }
}

fn extract_uuids_after_marker(text: &str, marker: &str, out: &mut Vec<Uuid>) {
    for (at, _) in text.match_indices(marker) {
        let rest = &text[at + marker.len()..];
        if let Some(id) = rest.get(..36).and_then(|s| Uuid::parse_str(s).ok()) {
            push_unique_uuid(out, id);
        }
    }
}

/// Extracts Studio thread, knowledge document, and project UUIDs referenced by `result`
/// (`startedThreads` and Studio URLs in `result["result"]["text"]`).
pub(crate) fn extract_reply_link_ids(result: &Value, origin: &str) -> ReplyLinkIds {
    let mut ids = ReplyLinkIds::default();
    for id in result["startedThreads"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|thread| thread["threadId"].as_str()?.parse().ok())
    {
        push_unique_uuid(&mut ids.resources, id);
    }
    let base = origin.trim().trim_end_matches('/');
    let Some(text) = result["result"]["text"].as_str() else {
        return ids;
    };
    if base.is_empty() {
        return ids;
    }
    for suffix in ["/threads/", "/#thread=", "/knowledge/", "/#knowledge&doc="] {
        let marker = format!("{base}{suffix}");
        extract_uuids_after_marker(text, &marker, &mut ids.resources);
    }
    for suffix in ["/projects/", "/#settings/projects/"] {
        let marker = format!("{base}{suffix}");
        extract_uuids_after_marker(text, &marker, &mut ids.projects);
    }
    ids
}

/// Chief tools that read project data. A result of one of them that names no recorded source
/// (an empty thread list, knowledge files that are not Studio records) read the project its
/// input or output names, else the turn's project.
const PROJECT_READ_TOOLS: &[&str] = &[
    "context",
    "knowledge_files",
    "knowledge_context",
    "knowledge_neighbors",
    "team_status",
    "decisions_list",
    "feature_context",
    "search",
    "recent_work",
    "read_hit",
    "research_list",
    "research_read",
    "research_search",
    "goals_list",
    "goals_get",
    "source_changes_list",
    "source_change_get",
    "team_progress",
    "orient",
    "signals_inspect",
    "signals_investigate",
    "signals_lookup_error",
    "incidents_list",
    "incident_get",
];

/// Searches every project the conversation can search: with no hits it read no project.
/// `decisions_list` likewise spans every project the asker can read.
const CROSS_PROJECT_TOOLS: &[&str] = &["search", "recent_work", "decisions_list"];

/// One successful tool result of this turn.
#[derive(Debug, Default)]
struct ToolRead {
    /// The tool reads project data ([`PROJECT_READ_TOOLS`]).
    project_read: bool,
    /// The tool spans every project ([`CROSS_PROJECT_TOOLS`]).
    cross_project: bool,
    /// Record IDs the result names.
    ids: Vec<Uuid>,
    /// Project IDs the call's input or its result names.
    projects: Vec<Uuid>,
}

/// Collect every `projectId` and `projectIds` value in `value`.
fn project_refs(value: &Value, out: &mut std::collections::BTreeSet<Uuid>) {
    match value {
        Value::Array(items) => items.iter().for_each(|item| project_refs(item, out)),
        Value::Object(object) => {
            for (key, value) in object {
                match (key.as_str(), value) {
                    ("projectId", Value::String(id)) => {
                        out.extend(id.parse::<Uuid>().ok());
                    }
                    ("projectIds", Value::Array(ids)) => out.extend(
                        ids.iter()
                            .filter_map(|id| id.as_str()?.parse::<Uuid>().ok()),
                    ),
                    _ => project_refs(value, out),
                }
            }
        }
        _ => {}
    }
}

/// Whether a stored `action.result` is a failure, the way the Slack progress card reads it.
fn tool_result_failed(data: &Value) -> bool {
    let result = &data["result"];
    result["isError"] == true
        || !data["error"].is_null()
        || data["status"] == "failed"
        || result["output"].get("error").is_some()
}

/// The successful results of the tool calls Chief made in this turn. Studio also records a
/// source for each record its recall reads before the model call (memory, knowledge search,
/// vocabulary, guidance), so a recorded source alone does not mean the reply used it. A failed
/// read ("I could not read that") read nothing.
async fn turn_tool_reads(
    pool: &PgPool,
    conversation_id: Uuid,
    turn_started_at: DateTime<Utc>,
) -> AppResult<Vec<ToolRead>> {
    let events: Vec<(String, Value)> = sqlx::query_as(
        "SELECT event->>'type', event->'data' \
         FROM conversation_events \
         WHERE conversation_id = $1 \
           AND recorded_at >= $2 \
           AND event->>'type' IN ('action.result', 'actions.requested')",
    )
    .bind(conversation_id)
    .bind(turn_started_at)
    .fetch_all(pool)
    .await?;
    let inputs: HashMap<&str, &Value> = events
        .iter()
        .filter(|(kind, _)| kind == "actions.requested")
        .filter_map(|(_, data)| data["actions"].as_array())
        .flatten()
        .filter_map(|action| Some((action["callId"].as_str()?, &action["input"])))
        .collect();
    Ok(events
        .iter()
        .filter(|(kind, data)| {
            kind == "action.result"
                && data["result"].get("output").is_some()
                && !tool_result_failed(data)
        })
        .map(|(_, data)| {
            let result = &data["result"];
            let tool = result["toolName"].as_str().unwrap_or_default();
            let mut ids = std::collections::BTreeSet::new();
            crate::intelligence::sources::references(&result["output"], &mut ids);
            let mut projects = std::collections::BTreeSet::new();
            project_refs(&result["output"], &mut projects);
            let input = result["callId"]
                .as_str()
                .and_then(|call| inputs.get(call))
                .copied();
            if let Some(input) = input {
                project_refs(input, &mut projects);
            }
            // Listing the projects themselves reads no project's data.
            let lists_projects =
                tool == "context" && input.is_some_and(|input| input["kind"] == "projects");
            ToolRead {
                project_read: PROJECT_READ_TOOLS.contains(&tool) && !lists_projects,
                cross_project: CROSS_PROJECT_TOOLS.contains(&tool),
                ids: ids.into_iter().collect(),
                projects: projects.into_iter().collect(),
            }
        })
        .collect())
}

/// Computes the Slack reply footer cue for a completed Chief reply in a multi-project organization,
/// enforcing zero existence leakage (`readable_rows` for `actor_id`):
/// 1. Unions current-turn `intelligence_context_sources` (`observed_at >= turn_started_at`) that a
///    tool call of this turn returned ([`turn_tool_reads`]) with projects of any Studio threads,
///    knowledge docs, or projects linked in `result`. A project read ([`PROJECT_READ_TOOLS`])
///    whose successful result names no recorded source counts the project its input or result
///    names, else `home_project_id`, the project the turn ran in; a cross-project search or
///    decisions list counts none. When the home project was only a fallback and nothing was
///    cited, the reply gets no footer.
/// A reply that only names a project, with no tool read or link in this turn (small talk,
/// "thanks!"), gets no footer.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn cited_project_cue_for_reply(
    state: &AppState,
    actor_id: Uuid,
    org_id: Uuid,
    conversation_id: Uuid,
    home_project_id: Uuid,
    turn_started_at: DateTime<Utc>,
    result: &Value,
    origin: &str,
) -> AppResult<ProjectCue> {
    // Read the conversation flag alongside the existing organization check.
    let (multi_project, home_was_fallback): (bool, bool) = sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE org_id=$1 AND archived_at IS NULL OFFSET 1),
                EXISTS(SELECT 1 FROM backend_operations
                       WHERE org_id=$1 AND resource_id=$2 AND action='agent_message'
                         AND request->'chat'->>'homeFallback'='true')",
    )
    .bind(org_id)
    .bind(conversation_id)
    .fetch_one(&state.pool)
    .await?;
    if !multi_project {
        return Ok(ProjectCue::default());
    }
    let readable = readable_rows(state, actor_id, org_id, None).await?;
    let readable_map: HashMap<Uuid, String> =
        readable.into_iter().map(|c| (c.id, c.name)).collect();

    let mut cited: Vec<(Uuid, String)> = Vec::new();
    let push_readable = |id: Uuid, out: &mut Vec<(Uuid, String)>| {
        if let Some(name) = readable_map.get(&id)
            && !out.iter().any(|(seen, _)| *seen == id)
        {
            out.push((id, name.clone()));
        }
    };

    let tool_reads = turn_tool_reads(&state.pool, conversation_id, turn_started_at).await?;
    let read_ids: Vec<Uuid> = tool_reads
        .iter()
        .filter(|read| read.project_read)
        .flat_map(|read| read.ids.iter().copied())
        .collect();
    let current: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT DISTINCT s.source_id, r.project_id \
         FROM intelligence_context_sources s \
         JOIN resources r ON r.id = s.source_id \
         WHERE s.org_id = $1 \
           AND r.org_id = $1 \
           AND r.project_id IS NOT NULL \
           AND s.conversation_id = $2 \
           AND s.observed_at >= $3 \
           AND s.source_id = ANY($4)",
    )
    .bind(org_id)
    .bind(conversation_id)
    .bind(turn_started_at)
    .bind(&read_ids)
    .fetch_all(&state.pool)
    .await?;
    for (_, project_id) in &current {
        push_readable(*project_id, &mut cited);
    }
    // A project read that names no recorded source read the project it names, else the
    // turn's project; a cross-project search with no recorded hit read none.
    for read in tool_reads.iter().filter(|read| read.project_read) {
        if !read.cross_project
            && read
                .ids
                .iter()
                .any(|id| current.iter().any(|(source, _)| source == id))
        {
            continue;
        }
        if !read.projects.is_empty() {
            for id in &read.projects {
                push_readable(*id, &mut cited);
            }
        } else if !read.cross_project && !home_was_fallback {
            push_readable(home_project_id, &mut cited);
        }
    }

    let link_ids = extract_reply_link_ids(result, origin);
    for id in link_ids.projects {
        push_readable(id, &mut cited);
    }
    if !link_ids.resources.is_empty() {
        let linked_project_ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT DISTINCT r.project_id \
             FROM resources r \
             WHERE r.org_id = $1 \
               AND r.project_id IS NOT NULL \
               AND r.id = ANY($2)",
        )
        .bind(org_id)
        .bind(&link_ids.resources)
        .fetch_all(&state.pool)
        .await?;
        for id in linked_project_ids {
            push_readable(id, &mut cited);
        }
    }

    let multi_project = cited.len() > 1;
    let label = format_project_cue(home_project_id, &cited);
    Ok(ProjectCue {
        label,
        multi_project,
    })
}

/// Resolves the target project for an ambient channel burst:
/// 1. Channel-first mapping (1 mapped project -> direct, 0 Jev calls).
/// 2. 1 non-archived org project -> direct, 0 Jev calls.
/// 3. Explicit project mention in burst text -> direct, 0 Jev calls.
/// 4. Jev through the shared model broker. When it is unsure or unavailable, `None`: the burst
///    stays silent instead of guessing a project.
pub(crate) async fn resolve_for_ambient(
    state: &AppState,
    install_id: Uuid,
    org_id: Uuid,
    conversation_id: &str,
    burst_text: &str,
) -> AppResult<Option<Uuid>> {
    let mapped =
        mapped_projects_for_channel(&state.pool, install_id, org_id, conversation_id).await?;
    let candidates = if !mapped.is_empty() {
        org_candidates(&state.pool, org_id, Some(&mapped)).await?
    } else {
        org_candidates(&state.pool, org_id, None).await?
    };
    if candidates.is_empty() {
        return Ok(None);
    }
    if candidates.len() == 1 {
        return Ok(Some(candidates[0].id));
    }
    if let Some(idx) = explicit_project_override(burst_text, &candidates) {
        return Ok(Some(candidates[idx].id));
    }
    let prompt_state = routing_state(burst_text, false, &candidates);
    let questions = routing_questions(&candidates);
    let attribution = json!({
        "organization": org_id,
        "project": Value::Null,
        "channel": conversation_id,
        "tier": "ambient_project_routing",
    });
    match call_jev(state, org_id, prompt_state, questions, attribution).await {
        Ok(call) => {
            match decide_from_answers(&call.decision.answers, &candidates) {
                RouteOutcome::Routed { project_id, .. } => Ok(Some(project_id)),
                // Ambient bursts never ask: an unsure burst stays silent.
                _ => Ok(None),
            }
        }
        Err(err) => {
            tracing::debug!(
                %install_id,
                error = %err.message,
                "ambient project routing Jev call unavailable; staying silent"
            );
            Ok(None)
        }
    }
}

struct JevCallResult {
    decision: provider::Decision,
}

struct JevCallError {
    message: String,
}

async fn call_jev(
    state: &AppState,
    org_id: Uuid,
    prompt_state: String,
    questions: Vec<Question>,
    attribution: Value,
) -> Result<JevCallResult, JevCallError> {
    let resolved = settings::resolve(&state.pool, org_id, None)
        .await
        .map_err(|f| JevCallError { message: f.message })?;
    let decision = provider::decide(
        resolved.provider.as_ref(),
        resolved.key.as_ref().map(|k| k.as_str()),
        &prompt_state,
        &questions,
        attribution,
    )
    .await
    .map_err(|message| JevCallError { message })?;
    Ok(JevCallResult { decision })
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_owned()
    } else {
        let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(name: &str, slug: &str, desc: Option<&str>, repos: &[&str]) -> ProjectCandidate {
        ProjectCandidate {
            id: Uuid::new_v4(),
            name: name.into(),
            slug: slug.into(),
            description: desc.map(str::to_owned),
            repositories: repos.iter().map(|r| (*r).to_owned()).collect(),
            recent_threads: Vec::new(),
        }
    }

    fn choice_answers(probs: &[(&str, f64)], is_write: f64) -> Answers {
        let mut map = BTreeMap::new();
        let choice: BTreeMap<String, f64> = probs.iter().map(|(k, v)| ((*k).into(), *v)).collect();
        map.insert(PROJECT_QUESTION.into(), Answer::Choice(choice));
        map.insert(WRITE_QUESTION.into(), Answer::YesNo(is_write));
        map
    }

    #[test]
    fn named_moves_from_slack_replies_match_the_readable_project() {
        let candidates = vec![
            candidate("Platform", "platform", None, &[]),
            candidate("System", "system", None, &[]),
        ];
        for text in [
            "this lives in the system project",
            "can you just start a new deliveyr thread in system?",
        ] {
            assert_eq!(
                explicit_project_override(text, &candidates),
                Some(1),
                "{text}"
            );
        }
        assert_eq!(
            explicit_project_override("the personal provider screen is empty", &candidates),
            None
        );
    }

    #[test]
    fn candidate_line_lists_recent_threads() {
        let mut system = candidate("System", "system", None, &["gethamster/oss-system"]);
        system.recent_threads = vec![
            "Personal providers empty state".into(),
            "Chief history icon".into(),
        ];
        assert_eq!(
            format_candidate_line(1, &system),
            "[p1] System — Repositories: gethamster/oss-system — Recent threads: Personal providers empty state; Chief history icon"
        );
    }

    #[test]
    fn explicit_override_matches_leading_and_trailing_directives() {
        let candidates = vec![
            candidate("System", "system", None, &["gethamster/oss-system"]),
            candidate("Platform", "platform", None, &["gethamster/platform"]),
        ];
        assert_eq!(
            explicit_project_override("in Platform, what is broken?", &candidates),
            Some(1)
        );
        assert_eq!(
            explicit_project_override("In the System project: check deploys", &candidates),
            Some(0)
        );
        assert_eq!(
            explicit_project_override("Please check recent releases in Platform?", &candidates),
            Some(1)
        );
        assert_eq!(
            explicit_project_override("[System] open a thread for this", &candidates),
            Some(0)
        );
        assert_eq!(
            explicit_project_override("what is the latest release status?", &candidates),
            None
        );
        // Hyphenated English words must NOT falsely trigger explicit override.
        assert_eq!(
            explicit_project_override(
                "for platform-specific billing rules, why did the invoice fail?",
                &candidates
            ),
            None
        );
        assert_eq!(
            explicit_project_override("in system-wide billing settings, update tax", &candidates),
            None
        );
        // Spaced dash separator still works.
        assert_eq!(
            explicit_project_override("in Platform - check staging deploys", &candidates),
            Some(1)
        );
    }

    #[test]
    fn resolve_home_project_follows_fixed_rule_table() {
        let alpha = candidate("Alpha", "alpha", None, &[]);
        let beta = candidate("Beta", "beta", None, &[]);
        let gamma = candidate("Gamma", "gamma", None, &[]);
        let all = vec![alpha.clone(), beta.clone(), gamma.clone()];
        let routed = |project_id: Uuid, reason| RouteOutcome::Routed { project_id, reason };
        let secret = Uuid::new_v4();

        // 0. No readable projects.
        assert_eq!(
            resolve_home_project("hi", true, false, &[], Some(alpha.id), Some(beta.id), &[]),
            RouteOutcome::NoReadableProject
        );

        // 1. Explicit named project wins over channel mapping and conversation.
        assert_eq!(
            resolve_home_project(
                "in Gamma, check deploys",
                false,
                false,
                &[alpha.id],
                Some(beta.id),
                None,
                &all
            ),
            routed(gamma.id, RouteReason::ExplicitOverride)
        );

        // 2a. Channel mapped to one readable project -> that project.
        assert_eq!(
            resolve_home_project(
                "what changed?",
                false,
                false,
                &[beta.id, secret],
                Some(gamma.id),
                None,
                &all
            ),
            routed(beta.id, RouteReason::ChannelDirect)
        );

        // 2b. Channel mapped to several readable projects (the default sync channel maps every
        // project without an override) -> first mapped readable by name.
        assert_eq!(
            resolve_home_project(
                "what changed?",
                false,
                false,
                &[gamma.id, beta.id],
                None,
                None,
                &all
            ),
            routed(beta.id, RouteReason::ChannelDirect)
        );

        // 2c. Internal channel mapped only to an unreadable project -> falls through (default, not
        // fence) to the first readable project, and the unreadable project is never named.
        assert_eq!(
            resolve_home_project("what changed?", false, false, &[secret], None, None, &all),
            routed(alpha.id, RouteReason::Fallback)
        );

        // 2d. External (Slack Connect) channel mapped only to an unreadable project ->
        // ChannelAccessDenied, even when the speaker names an unmapped internal project.
        for text in ["what changed?", "in Gamma, what changed?"] {
            assert_eq!(
                resolve_home_project(text, false, true, &[secret], None, None, &all),
                RouteOutcome::ChannelAccessDenied
            );
        }

        // 2e. External channel stays fenced to its mapped projects: a named unmapped project is
        // ignored, a named mapped one is used, several mapped ones use the first by name.
        assert_eq!(
            resolve_home_project(
                "in Gamma, what changed?",
                false,
                true,
                &[beta.id],
                None,
                None,
                &all
            ),
            routed(beta.id, RouteReason::ChannelDirect)
        );
        assert_eq!(
            resolve_home_project(
                "in Beta, what changed?",
                false,
                true,
                &[alpha.id, beta.id],
                None,
                None,
                &all
            ),
            routed(beta.id, RouteReason::ExplicitOverride)
        );
        assert_eq!(
            resolve_home_project(
                "what changed?",
                false,
                true,
                &[alpha.id, beta.id, secret],
                None,
                None,
                &all
            ),
            routed(alpha.id, RouteReason::ChannelDirect)
        );

        // 3. The ongoing DM conversation's project, while readable.
        assert_eq!(
            resolve_home_project(
                "and now?",
                true,
                false,
                &[],
                Some(gamma.id),
                Some(beta.id),
                &all
            ),
            routed(gamma.id, RouteReason::Conversation)
        );

        // 4. In a DM, the member's own /hamster project choice, while readable.
        assert_eq!(
            resolve_home_project("hi", true, false, &[], Some(secret), Some(beta.id), &all),
            routed(beta.id, RouteReason::DmDefault)
        );
        // A DM default is not used in a channel.
        assert_eq!(
            resolve_home_project("hi", false, false, &[], None, Some(beta.id), &all),
            routed(alpha.id, RouteReason::Fallback)
        );

        // 5. The only readable project.
        assert_eq!(
            resolve_home_project(
                "hi",
                true,
                false,
                &[],
                None,
                None,
                std::slice::from_ref(&beta)
            ),
            routed(beta.id, RouteReason::SingleProject)
        );
        assert_eq!(
            resolve_home_project(
                "hi",
                false,
                false,
                &[secret],
                None,
                None,
                std::slice::from_ref(&beta)
            ),
            routed(beta.id, RouteReason::SingleProject)
        );

        // 6. Several readable, nothing clear, no default (or an unreadable one) -> first by name.
        assert_eq!(
            resolve_home_project("hi", true, false, &[], None, None, &all),
            routed(alpha.id, RouteReason::Fallback)
        );
        assert_eq!(
            resolve_home_project("hi", true, false, &[], Some(secret), Some(secret), &all),
            routed(alpha.id, RouteReason::Fallback)
        );
        // A plain question never asks which project.
        assert_eq!(
            resolve_home_project(
                "any decisions waiting on me?",
                false,
                false,
                &[],
                None,
                None,
                &all
            ),
            routed(alpha.id, RouteReason::Fallback)
        );
    }

    #[test]
    fn a_project_named_mid_sentence_is_the_home_project() {
        let atlas = candidate("Atlas", "atlas", None, &[]);
        let control = candidate("control", "control", None, &[]);
        let all = [atlas.clone(), control.clone()];
        let home = |text: &str| {
            resolve_home_project(text, true, false, &[], Some(atlas.id), Some(atlas.id), &all)
        };
        for text in [
            "How do I connect OpenTelemetry so the control project sends its errors?",
            "The control project needs error telemetry",
            "Set up telemetry for the project control. I want to be alerted when there are errors",
            "How do I connect OpenTelemetry to send errors for the control project?",
            // About telemetry, the word "project" can be missing.
            "i want to create a telemetry application for control called control-cloudflare for the env production",
            "I'd like another telemetry application in control, called jobs",
            "Set up telemetry for control so we see errors",
        ] {
            // Named beats the direct message's conversation and default.
            let route = home(text);
            assert_eq!(
                route,
                routed(control.id, RouteReason::ExplicitOverride),
                "{text}"
            );
            assert!(!is_guess(text, &route, &[], &all), "{text}");
        }
        for text in [
            "Set up telemetry for control flow errors",
            "Set up telemetry for control and Atlas please",
            "We already have telemetry for control, how do I set it up here?",
            "Is the fix for control in the release?",
            "how do I control project access?",
            "does the quality-control project do this?",
            "copy the Atlas project setup to the control project and tell me",
            // A name used to compare or rule out is not a choice.
            "Set up telemetry for Atlas like the control project has",
            "Unlike the control project, Atlas has no telemetry. Set it up",
            "Set it up the way the control project does",
        ] {
            let route = home(text);
            assert_eq!(route, routed(atlas.id, RouteReason::Conversation), "{text}");
            assert!(is_guess(text, &route, &[], &all), "{text}");
        }
        // The older rule for a name that ends the message still routes these, but not for certain.
        for text in [
            "Set up telemetry, but not in the control project",
            "Set up telemetry for Atlas as we did for the control project",
            "Is Atlas connected? Set up telemetry for the control project",
        ] {
            assert!(is_guess(text, &home(text), &[], &all), "{text}");
        }
        // A name that is a common word, a domain or an environment, a statement about the
        // project, or a line someone else wrote does not ask for telemetry there.
        for (name, text) in [
            ("Node", "Set up telemetry in node.js for my app"),
            ("Go", "add telemetry in go using the otel sdk"),
            (
                "Production",
                "Create a telemetry application in production called jobs",
            ),
            (
                "Production",
                "Create a telemetry application called jobs in production",
            ),
            (
                "control",
                "send telemetry for control.example.com to Hamster",
            ),
            (
                "control",
                "There is no telemetry for control, only for my app. Fix my app",
            ),
            (
                "control",
                "I never asked for telemetry in control. Set it up in my app",
            ),
            (
                "control",
                "I cannot use the telemetry for control, set up another one",
            ),
            (
                "control",
                "We have telemetry for control, how do I set it up here?",
            ),
            (
                "control",
                "We have telemetry for control. Open a thread that adds it to my app",
            ),
            (
                "control",
                "Set it up in my app, we have telemetry for control so that works",
            ),
            (
                "control",
                "We set up telemetry for control. How do I get it in my app?",
            ),
            (
                "control",
                "&gt; Set up telemetry for control so we see errors\nWhat did Max mean by this?",
            ),
            (
                "control",
                "> Set up telemetry for control so we see errors\nWhat did Max mean by this?",
            ),
        ] {
            let all = [
                atlas.clone(),
                candidate(name, &name.to_lowercase(), None, &[]),
            ];
            let route = resolve_home_project(text, true, false, &[], None, None, &all);
            assert!(is_guess(text, &route, &[], &all), "{text}: {route:?}");
        }
        // The environment's name with the word "project" is still the project.
        let staging = [atlas.clone(), candidate("Staging", "staging", None, &[])];
        let text = "Set up telemetry for the staging project";
        let route = resolve_home_project(text, true, false, &[], None, None, &staging);
        assert_eq!(route, routed(staging[1].id, RouteReason::ExplicitOverride));
        assert!(!is_guess(text, &route, &[], &staging));
        // The request this rule is for, next to a project of its own.
        let noodler = [atlas.clone(), candidate("Noodler", "noodler", None, &[])];
        let text = "i want to create a telemetry application for noodler called noodler-cloudflare for the env production";
        let route = resolve_home_project(text, true, false, &[], None, None, &noodler);
        assert_eq!(route, routed(noodler[1].id, RouteReason::ExplicitOverride));
        assert!(!is_guess(text, &route, &[], &noodler));
        // In a thread guessed on control, a complaint confirms nothing; a request does.
        for (reply, named) in [
            ("Wrong, I never asked for control", false),
            ("No, why would you look in control?", false),
            ("stop looking in control", false),
            ("why are you answering for control?", false),
            (
                "create a telemetry application for control called jobs",
                true,
            ),
            ("add a telemetry application called jobs for control", true),
        ] {
            assert_eq!(names_home(reply, control.id, &all), named, "{reply}");
        }
        // A longer name beats a shorter one inside it.
        let nested = [
            candidate("Platform", "platform", None, &[]),
            candidate("Platform Operations", "platform-operations", None, &[]),
        ];
        assert_eq!(
            project_in_sentence("add this to project Platform Operations today", &nested),
            Some(1)
        );
        // An Atlas thread stays there when a reply only mentions another project.
        let reply = "does the control project do this too?";
        assert_eq!(explicit_project_override(reply, &all), None);
        assert_eq!(bare_project_reply(reply, &all), None);
    }

    #[test]
    fn a_second_sentence_that_says_which_project_it_is_names_the_home_project() {
        let all = [
            candidate("Atlas", "atlas", None, &[]),
            candidate("Control desk", "control", None, &[]),
            candidate("knowledge", "knowledge", None, &[]),
        ];
        let (atlas, knowledge) = (all[0].id, all[2].id);
        let question = "What environment variables does my app need to send its errors to Hamster";
        let home = |text: &str, mapped: &[Uuid]| {
            let route =
                resolve_home_project(text, mapped.is_empty(), false, mapped, None, None, &all);
            let guess = is_guess(text, &route, mapped, &all);
            (route, guess)
        };
        for second in [
            "? It is the knowledge project.",
            "? It’s the knowledge project, on Node",
            "? This is our knowledge project.",
            "? My app is the knowledge project",
            "\nIt is the knowledge project\nThanks",
        ] {
            let text = format!("{question}{second}");
            assert_eq!(
                home(&text, &[]),
                (routed(knowledge, RouteReason::ExplicitOverride), false),
                "{text}"
            );
            // A channel linked to one project keeps it.
            assert_eq!(
                home(&text, &[atlas]),
                (routed(atlas, RouteReason::ChannelDirect), false),
                "{text}"
            );
        }
        // Two projects, a ruled-out one, a question, a mention, or no project name: a guess.
        for second in [
            "? It is the knowledge project. It is the control project.",
            "? It is the knowledge project or Atlas.",
            "? It is not the knowledge project.",
            "? Is it the knowledge project?",
            "? It is the project knowledge I need.",
            "? It is knowledge I need.",
            "? It is the knowledge projects need.",
            "? This is the knowledge project's bug.",
            "? This is the knowledge project’s bug, what do you think?",
            "? It is the knowledge project that keeps breaking.",
            "? It is the knowledge project?",
            "\nThe knowledge project broke yesterday",
        ] {
            let text = format!("{question}{second}");
            assert_eq!(
                home(&text, &[]),
                (routed(atlas, RouteReason::Fallback), true),
                "{text}"
            );
        }
    }

    #[test]
    fn a_name_mid_sentence_never_overrides_a_channel_mapped_to_one_project() {
        let all = [
            candidate("Atlas", "atlas", None, &[]),
            candidate("control", "control", None, &[]),
        ];
        let (atlas, control) = (all[0].id, all[1].id);
        let original = "How do I connect OpenTelemetry so the control project sends its errors?";
        for external in [false, true] {
            let home = |text: &str, mapped: &[Uuid]| {
                resolve_home_project(text, false, external, mapped, None, None, &all)
            };
            for text in [
                "We already did this for the control project, now set up telemetry here",
                "We have telemetry in the control project already. Set it up here too",
                original,
            ] {
                let route = home(text, &[atlas]);
                assert_eq!(route, routed(atlas, RouteReason::ChannelDirect), "{text}");
            }
            // Several mapped projects would be a guess, so a clear name settles it.
            assert_eq!(
                home(original, &[atlas, control]),
                routed(control, RouteReason::ExplicitOverride)
            );
        }
        // A direct message with no channel, conversation or default.
        assert_eq!(
            resolve_home_project(original, true, false, &[], None, None, &all),
            routed(control, RouteReason::ExplicitOverride)
        );
    }

    #[test]
    fn a_correction_moves_to_the_right_project_and_never_confirms_the_wrong_one() {
        let all = [
            candidate("Atlas", "atlas", None, &[]),
            candidate("control", "control", None, &[]),
        ];
        for text in [
            "control",
            "no, control",
            "not the Atlas project, control",
            "I meant control, not the Atlas project",
            "not Atlas but control",
        ] {
            assert_eq!(bare_project_reply(text, &all), Some(1), "{text}");
        }
        for text in [
            "this isn't the Atlas project",
            "not Atlas",
            "Atlas, control",
            "Atlas, not Atlas",
            "the Atlas project is wrong",
        ] {
            assert_eq!(bare_project_reply(text, &all), None, "{text}");
        }
    }

    #[test]
    fn an_unnamed_project_is_a_guess_only_when_there_are_others() {
        let all = [
            candidate("Atlas", "atlas", None, &[]),
            candidate("control", "control", None, &[]),
        ];
        let (atlas, control) = (all[0].id, all[1].id);
        let guess = |reason, mapped: &[Uuid], readable: &[ProjectCandidate]| {
            is_guess("Set up telemetry", &routed(atlas, reason), mapped, readable)
        };
        for reason in [
            RouteReason::Conversation,
            RouteReason::DmDefault,
            RouteReason::Fallback,
        ] {
            assert!(guess(reason.clone(), &[], &all), "{reason:?}");
            assert!(!guess(reason.clone(), &[], &all[..1]), "{reason:?}");
        }
        assert!(!guess(RouteReason::ExplicitOverride, &[], &all));
        assert!(!guess(RouteReason::SingleProject, &[], &all[..1]));
        assert!(!guess(RouteReason::ChannelDirect, &[atlas], &all));
        assert!(guess(RouteReason::ChannelDirect, &[atlas, control], &all));
    }

    #[test]
    fn a_reply_that_only_names_a_readable_project_is_a_redo() {
        let all = [
            candidate("System", "system", None, &[]),
            candidate("Platform Operations", "platform-operations", None, &[]),
        ];
        assert_eq!(bare_project_reply("Platform Operations", &all), Some(1));
        assert_eq!(bare_project_reply("  use system. ", &all), Some(0));
        assert_eq!(
            bare_project_reply("It's in platform-operations", &all),
            Some(1)
        );
        assert_eq!(bare_project_reply("the System project", &all), Some(0));
        assert_eq!(bare_project_reply("Secret", &all), None);
        assert_eq!(bare_project_reply("thanks, that works", &all), None);
        assert_eq!(bare_project_reply("", &all), None);
        // A plain follow-up mention in a thread is not a project reply, so it is never re-asked.
        assert_eq!(
            bare_project_reply("@Hamster Live Stack you back?", &all),
            None
        );
        assert_eq!(bare_project_reply("you back?", &all), None);
    }

    #[test]
    fn format_project_cue_handles_single_multiple_overflow_and_fallback() {
        let system = Uuid::new_v4();
        let platform = Uuid::new_v4();
        let billing = Uuid::new_v4();
        let docs = Uuid::new_v4();
        let infra = Uuid::new_v4();
        let mobile = Uuid::new_v4();

        // Nothing cited: the reply used no project data, so no footer.
        assert_eq!(format_project_cue(system, &[]), None);

        // Single cited project (even if not home).
        assert_eq!(
            format_project_cue(system, &[(platform, "Platform".into())]),
            Some("Project: Platform".into())
        );

        // Multiple cited projects: home first, then alphabetical, deduplicated.
        assert_eq!(
            format_project_cue(
                system,
                &[
                    (platform, "Platform".into()),
                    (billing, "Billing".into()),
                    (system, "System".into()),
                    (platform, "Platform".into()),
                ],
            ),
            Some("Projects: System, Billing, Platform".into())
        );

        // More than 4 cited projects: first 4 then +N.
        assert_eq!(
            format_project_cue(
                system,
                &[
                    (mobile, "Mobile".into()),
                    (infra, "Infra".into()),
                    (docs, "Docs".into()),
                    (platform, "Platform".into()),
                    (billing, "Billing".into()),
                    (system, "System".into()),
                ],
            ),
            Some("Projects: System, Billing, Docs, Infra +2".into())
        );
    }

    #[test]
    fn decide_from_answers_picks_confident_or_best_guess_and_never_guesses_a_tie() {
        let c0 = candidate(
            "System",
            "system",
            Some("Core studio"),
            &["gethamster/oss-system"],
        );
        let c1 = candidate(
            "Platform",
            "platform",
            Some("Infra"),
            &["gethamster/platform"],
        );
        let candidates = vec![c0.clone(), c1.clone()];

        let confident = choice_answers(&[("p0", 0.12), ("p1", 0.88)], 0.90);
        assert_eq!(
            decide_from_answers(&confident, &candidates),
            RouteOutcome::Routed {
                project_id: c1.id,
                reason: RouteReason::JevConfident,
            }
        );

        // Tied -> unsure: no project is guessed (an ambient burst then stays silent).
        let tied = choice_answers(&[("p0", 0.51), ("p1", 0.49)], 0.85);
        assert_eq!(
            decide_from_answers(&tied, &candidates),
            RouteOutcome::AskProject(vec!["System".into(), "Platform".into()])
        );

        // Ambiguous-but-leaning (0.55 vs 0.45) -> best guess.
        let leaning = choice_answers(&[("p0", 0.45), ("p1", 0.55)], 0.10);
        assert_eq!(
            decide_from_answers(&leaning, &candidates),
            RouteOutcome::Routed {
                project_id: c1.id,
                reason: RouteReason::JevBestGuess,
            }
        );
    }

    #[test]
    fn routing_state_includes_rich_context() {
        let c0 = candidate(
            "System",
            "system",
            Some("Studio and agent harness"),
            &["gethamster/oss-system"],
        );
        let c1 = candidate(
            "Platform",
            "platform",
            Some("Cloud infra"),
            &["gethamster/oss-sre"],
        );
        let state = routing_state("yes, check staging too", false, &[c0, c1]);
        assert!(state.contains("[p0] System — Description: Studio and agent harness — Repositories: gethamster/oss-system"));
        assert!(state.contains(
            "[p1] Platform — Description: Cloud infra — Repositories: gethamster/oss-sre"
        ));
    }

    #[test]
    fn small_talk_reply_has_no_project_footer() {
        // A turn that cited no project data ("what's up") gets no "Project: <home>" footer.
        let cue = format_project_cue(Uuid::new_v4(), &[]);
        let blocks = crate::chat::slack::ask_reply_blocks(
            "Not much! What can I help with?",
            &[],
            None,
            cue.as_deref(),
            None,
        )
        .expect("small-talk reply renders");
        assert!(blocks.iter().all(|block| block["type"] != "context"));
    }

    #[test]
    fn ask_reply_blocks_adds_subtle_project_cue_only_when_present() {
        let plain = crate::chat::slack::ask_reply_blocks("All green.", &[], None, None, None)
            .expect("single-project reply renders native markdown block");
        assert_eq!(plain.len(), 1);
        assert_eq!(plain[0]["type"], "markdown");
        assert_eq!(plain[0]["text"], "All green.");

        let blocks = crate::chat::slack::ask_reply_blocks(
            "All green.",
            &[],
            None,
            Some("Project: Platform"),
            None,
        )
        .expect("multi-project reply builds blocks");
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["type"], "markdown");
        assert_eq!(blocks[0]["text"], "All green.");
        assert_eq!(blocks[1]["type"], "context");
        assert_eq!(blocks[1]["elements"][0]["text"], "Project: Platform");

        let multi = crate::chat::slack::ask_reply_blocks(
            "All green.",
            &[],
            None,
            Some("Projects: System, Platform"),
            None,
        )
        .expect("multi-project cited cue builds blocks");
        assert_eq!(
            multi[1]["elements"][0]["text"],
            "Projects: System, Platform"
        );
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_multi_project_slack_home_rule_and_cited_footer() -> anyhow::Result<()> {
        studio_db::test_util::isolated("slack_home_rule_and_footer", |pool| async move {
            let state = crate::chat::thread_list::tests::test_state(pool.clone()).await;

            let admin = Uuid::new_v4();
            let member = Uuid::new_v4();
            let nobody = Uuid::new_v4();
            for (id, name) in [
                (admin, "Admin User"),
                (member, "Scoped Member"),
                (nobody, "No Access User"),
            ] {
                sqlx::query("INSERT INTO users(id,name,email) VALUES($1,$2,$3)")
                    .bind(id)
                    .bind(name)
                    .bind(format!("{id}@test.invalid"))
                    .execute(&pool)
                    .await?;
            }
            let org = state.authz.bootstrap_org(admin).await?;
            for id in [member, nobody] {
                sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
                    .bind(org)
                    .bind(id)
                    .execute(&pool)
                    .await?;
            }

            async fn create_project(
                pool: &PgPool,
                org: Uuid,
                creator: Uuid,
                name: &str,
                slug: &str,
            ) -> anyhow::Result<Uuid> {
                let id = Uuid::new_v4();
                sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$4)")
                    .bind(id)
                    .bind(org)
                    .bind(name)
                    .bind(slug)
                    .execute(pool)
                    .await?;
                sqlx::query(
                    "INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id)                      VALUES($1,$2,$1,$2,'project','{}'::jsonb,$3)",
                )
                .bind(id)
                .bind(org)
                .bind(creator)
                .execute(pool)
                .await?;
                Ok(id)
            }

            let platform = create_project(&pool, org, admin, "Platform", "platform").await?;
            let secret = create_project(&pool, org, admin, "Secret", "secret").await?;
            let system = create_project(&pool, org, admin, "System", "system").await?;

            // Grant member read on Platform and System only (NOT Secret).
            let reader_role: Uuid = sqlx::query_scalar(
                "SELECT id FROM authz_roles WHERE org_id=$1 AND name='Read only' LIMIT 1",
            )
            .bind(org)
            .fetch_one(&pool)
            .await?;
            for project_id in [platform, system] {
                sqlx::query(
                    "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) \
                     VALUES($1,$2,$3,'user',$4,$5,'allow')",
                )
                .bind(Uuid::new_v4())
                .bind(org)
                .bind(project_id)
                .bind(member)
                .bind(reader_role)
                .execute(&pool)
                .await?;
            }
            sqlx::query("UPDATE organizations SET auth_revision = auth_revision + 1 WHERE id = $1")
                .bind(org)
                .execute(&pool)
                .await?;

            let install_id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,thread_list_channel) \
                 VALUES($1,$2,'slack','T1','UAPP','token-ref',9,'C_DEFAULT')",
            )
            .bind(install_id)
            .bind(org)
            .execute(&pool)
            .await?;
            // The member's Slack link: its grant starts in Platform, which is not a default.
            let (connection, link) = (Uuid::new_v4(), Uuid::new_v4());
            sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,expires_at) VALUES($1,$2,$3,$4,'slack','Slack',now()+interval '1 day')")
                .bind(connection)
                .bind(member)
                .bind(org)
                .bind(platform)
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,'UMEMBER',$3,$4)")
                .bind(link)
                .bind(install_id)
                .bind(member)
                .bind(connection)
                .execute(&pool)
                .await?;

            // Map C_PLATFORM -> Platform, C_SECRET -> Secret, C_SHARED -> Platform + System.
            sqlx::query(
                "INSERT INTO slack_thread_list_project_channels(install_id,project_id,channel_id)                  VALUES($1,$2,'C_PLATFORM'),($1,$3,'C_SECRET')",
            )
            .bind(install_id)
            .bind(platform)
            .bind(secret)
            .execute(&pool)
            .await?;

            let install = Install {
                id: install_id,
                provider: crate::chat::Provider::Slack,
                app_user_id: "UAPP".into(),
                token: String::new(),
                app_version: 2,
                managed: true,
            };

            let msg = |conv: &str, direct: bool, text: &str| Message {
                conversation: conv.into(),
                thread: "1.1".into(),
                in_thread: false,
                user: "UMEMBER".into(),
                text: text.into(),
                direct,
                mention: !direct,
                mentions_other: false,
                files: vec![],
            };

            let route = |who: Uuid, conversation: Option<Uuid>, external: bool, m: Message| {
                let (state, install) = (state.clone(), install.clone());
                async move {
                    resolve_for_message(&state, &install, who, org, link, conversation, external, &m).await.map(|(route, ..)| route)
                }
            };
            // 1. Channel mapped to Platform -> Platform.
            assert_eq!(
                route(member, None, false, msg("C_PLATFORM", false, "status?")).await?,
                RouteOutcome::Routed { project_id: platform, reason: RouteReason::ChannelDirect }
            );

            // 2. Explicit named project overrides channel mapping on internal channel.
            assert_eq!(
                route(member, None, false, msg("C_PLATFORM", false, "in System, status?")).await?,
                RouteOutcome::Routed { project_id: system, reason: RouteReason::ExplicitOverride }
            );

            // 3a. Internal channel mapped to unreadable Secret -> falls through to the first
            // readable project (never Secret, never the grant's project as a default).
            assert_eq!(
                route(member, None, false, msg("C_SECRET", false, "status?")).await?,
                RouteOutcome::Routed { project_id: platform, reason: RouteReason::Fallback }
            );
            // The default sync channel maps only projects without their own channel: here that is
            // System alone, so it answers there.
            assert_eq!(
                route(member, None, false, msg("C_DEFAULT", false, "status?")).await?,
                RouteOutcome::Routed { project_id: system, reason: RouteReason::ChannelDirect }
            );

            // 3b. External (Slack Connect) channel mapped to unreadable Secret -> ChannelAccessDenied
            // (never falls through to an unrelated internal project).
            assert_eq!(route(member, None, true, msg("C_SECRET", false, "status?")).await?, RouteOutcome::ChannelAccessDenied);
            assert_eq!(
                route(member, None, true, msg("C_SECRET", false, "in System, status?")).await?,
                RouteOutcome::ChannelAccessDenied
            );

            // 4. A DM with no default and two readable projects uses the first readable by name;
            // the ongoing conversation's project and then the member's own /hamster project choice
            // still win when they apply.
            assert_eq!(
                route(member, None, false, msg("D1", true, "any decisions waiting on me?")).await?,
                RouteOutcome::Routed { project_id: platform, reason: RouteReason::Fallback }
            );
            assert_eq!(
                route(member, Some(system), false, msg("D1", true, "and now?")).await?,
                RouteOutcome::Routed { project_id: system, reason: RouteReason::Conversation }
            );
            sqlx::query("UPDATE chat_links SET dm_project_id=$2 WHERE id=$1").bind(link).bind(system).execute(&pool).await?;
            assert_eq!(
                route(member, None, false, msg("D1", true, "open a thread")).await?,
                RouteOutcome::Routed { project_id: system, reason: RouteReason::DmDefault }
            );
            // A DM default the member can no longer read is not used.
            sqlx::query("UPDATE chat_links SET dm_project_id=$2 WHERE id=$1").bind(link).bind(secret).execute(&pool).await?;
            assert_eq!(
                route(member, None, false, msg("D1", true, "hi")).await?,
                RouteOutcome::Routed { project_id: platform, reason: RouteReason::Fallback }
            );

            // 5. User with no readable projects -> NoReadableProject.
            assert_eq!(route(nobody, None, false, msg("D2", true, "hi")).await?, RouteOutcome::NoReadableProject);

            // 5b. A project made after the install is reachable at once, with no setting changed:
            // named in a message, and in the ask once the member can read it.
            let atlas = create_project(&pool, org, admin, "Atlas", "atlas").await?;
            sqlx::query(
                "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) \
                 VALUES($1,$2,$3,'user',$4,$5,'allow')",
            )
            .bind(Uuid::new_v4())
            .bind(org)
            .bind(atlas)
            .bind(member)
            .bind(reader_role)
            .execute(&pool)
            .await?;
            sqlx::query("UPDATE organizations SET auth_revision = auth_revision + 1 WHERE id = $1")
                .bind(org)
                .execute(&pool)
                .await?;
            assert_eq!(
                route(member, None, false, msg("C_DEFAULT", false, "in Atlas, status?")).await?,
                RouteOutcome::Routed { project_id: atlas, reason: RouteReason::ExplicitOverride }
            );
            assert_eq!(
                route(member, None, false, msg("D1", true, "hi")).await?,
                RouteOutcome::Routed { project_id: atlas, reason: RouteReason::Fallback }
            );

            // 6. Zero chat_decisions rows of kind 'project_routing' were written.
            let decision_rows: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM chat_decisions WHERE install_id=$1 AND kind='project_routing'",
            )
            .bind(install_id)
            .fetch_one(&pool)
            .await?;
            assert_eq!(decision_rows, 0, "no project_routing decision rows written");

            // 7. Cited-projects footer from intelligence_context_sources.
            let conv_id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) \
                 VALUES($1,$2,$3,$3,'conversation','{}'::jsonb,$4)",
            )
            .bind(conv_id)
            .bind(org)
            .bind(system)
            .bind(member)
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation) \
                 VALUES($1,$2,$3,$4,'test:cited-footer')",
            )
            .bind(conv_id)
            .bind(org)
            .bind(system)
            .bind(member)
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO conversation_sessions(conversation_id,generation,harness_session_id) VALUES($1,1,'footer-session')",
            )
            .bind(conv_id)
            .execute(&pool)
            .await?;
            let origin = "https://foundry.tryhamster.com";
            let turn_start = Utc::now();
            let reply = |text: &str| json!({"result": {"text": text}});
            // No sources yet: no project data used, so no footer.
            assert_eq!(
                cited_project_cue_for_reply(&state, member, org, conv_id, system, turn_start, &reply("Hi!"), origin).await?,
                ProjectCue::default()
            );

            // One older source (before turn_start) in Secret; Platform and System resources.
            let old_res = Uuid::new_v4();
            let plat_res = Uuid::new_v4();
            let sys_res = Uuid::new_v4();
            for (rid, pid) in [(old_res, secret), (plat_res, platform), (sys_res, system)] {
                sqlx::query(
                    "INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id)                      VALUES($1,$2,$3,$3,'thread','{}'::jsonb,$4)",
                )
                .bind(rid)
                .bind(org)
                .bind(pid)
                .bind(admin)
                .execute(&pool)
                .await?;
            }
            // Studio records a source for every Studio read, including the recall Chief runs
            // before the model call (memory, knowledge search, vocabulary, guidance).
            let observe = |source: Uuid, at: chrono::DateTime<Utc>| {
                sqlx::query(
                    "INSERT INTO intelligence_context_sources(org_id,conversation_id,source_id,source_version,actor_id,policy_revision,observed_at) \
                     VALUES($1,$2,$3,1,$4,1,$5) \
                     ON CONFLICT(conversation_id,source_id) DO UPDATE SET observed_at=excluded.observed_at",
                )
                .bind(org)
                .bind(conv_id)
                .bind(source)
                .bind(member)
                .bind(at)
                .execute(&pool)
            };
            // A model tool call in the turn, as the transcript stores its result.
            let harness_index = std::sync::atomic::AtomicI64::new(0);
            let tool_read = |ids: Vec<Uuid>, at: chrono::DateTime<Utc>| {
                let index = harness_index.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let results: Vec<Value> = ids.iter().map(|id| json!({"threadId": id})).collect();
                sqlx::query(
                    "INSERT INTO conversation_events(conversation_id,generation,harness_index,event,recorded_at) VALUES($1,1,$2,$3,$4)",
                )
                .bind(conv_id)
                .bind(index)
                .bind(json!({"type":"action.result","data":{"result":{"toolName":"context","output":{"results":results}}}}))
                .bind(at)
                .execute(&pool)
            };
            // A tool result exactly as the transcript stores it.
            let tool_result = |tool: &str, output: Value, at: chrono::DateTime<Utc>| {
                let index = harness_index.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                sqlx::query(
                    "INSERT INTO conversation_events(conversation_id,generation,harness_index,event,recorded_at) VALUES($1,1,$2,$3,$4)",
                )
                .bind(conv_id)
                .bind(index)
                .bind(json!({"type":"action.result","data":{"result":{"kind":"tool-result","toolName":tool,"output":output}}}))
                .bind(at)
                .execute(&pool)
            };
            observe(old_res, turn_start - chrono::Duration::minutes(5)).await?;

            // Live Slack: "what threads or knowledge does Control have?" Chief listed the home
            // project's threads (none) and its knowledge files, whose IDs are not Studio
            // resources. The answer used home project data, so the footer names it.
            let home_read_start = turn_start - chrono::Duration::minutes(2);
            observe(sys_res, home_read_start + chrono::Duration::seconds(1)).await?;
            tool_result("context", json!([]), home_read_start + chrono::Duration::seconds(2)).await?;
            tool_result(
                "knowledge_files",
                json!({"next": null, "files": [{"id": Uuid::new_v4(), "path": "vocabulary/brief.md", "bytes": 713}]}),
                home_read_start + chrono::Duration::seconds(3),
            )
            .await?;
            assert_eq!(
                cited_project_cue_for_reply(&state, member, org, conv_id, system, home_read_start, &reply("System has no threads and one vocabulary term."), origin).await?,
                ProjectCue { label: Some("Project: System".into()), multi_project: false },
                "a tool read of the turn's own project data shows its footer"
            );
            // A web search is not project data.
            let web_start = turn_start - chrono::Duration::minutes(1);
            tool_result("search_web", json!({"results": [{"url": "https://example.com"}]}), web_start + chrono::Duration::seconds(2)).await?;
            assert_eq!(
                cited_project_cue_for_reply(&state, member, org, conv_id, system, web_start, &reply("Example says hi."), origin).await?,
                ProjectCue::default(),
                "a web search must not show the project footer"
            );
            // Any stored event, for tool calls with inputs and failed results.
            let event = |event: Value, at: chrono::DateTime<Utc>| {
                let index = harness_index.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                sqlx::query(
                    "INSERT INTO conversation_events(conversation_id,generation,harness_index,event,recorded_at) VALUES($1,1,$2,$3,$4)",
                )
                .bind(conv_id)
                .bind(index)
                .bind(event)
                .bind(at)
                .execute(&pool)
            };
            // A failed read ("I could not read that") read nothing, in each stored failure shape.
            let failed_start = turn_start - chrono::Duration::seconds(50);
            for (n, failure) in [
                json!({"result": {"toolName": "context", "output": [], "isError": true}}),
                json!({"result": {"toolName": "knowledge_files", "output": {"error": "forbidden"}}}),
                json!({"result": {"toolName": "context", "output": []}, "status": "failed"}),
                json!({"result": {"toolName": "context", "output": []}, "error": {"message": "timed out"}}),
            ]
            .into_iter()
            .enumerate()
            {
                event(json!({"type": "action.result", "data": failure}), failed_start + chrono::Duration::seconds(n as i64 + 1)).await?;
            }
            assert_eq!(
                cited_project_cue_for_reply(&state, member, org, conv_id, system, failed_start, &reply("I could not read that."), origin).await?,
                ProjectCue::default(),
                "a failed read must not show the project footer"
            );
            // "What repos does Platform have?": research_list names Platform in its input and
            // returns no Studio record. The footer names Platform, not the turn's project.
            let other_start = turn_start - chrono::Duration::seconds(40);
            event(
                json!({"type": "actions.requested", "data": {"actions": [{"kind": "tool-call", "callId": "call-platform", "toolName": "research_list", "input": {"projectId": platform}}]}}),
                other_start + chrono::Duration::seconds(1),
            )
            .await?;
            event(
                json!({"type": "action.result", "data": {"result": {"kind": "tool-result", "callId": "call-platform", "toolName": "research_list", "output": {"sources": []}}}}),
                other_start + chrono::Duration::seconds(2),
            )
            .await?;
            assert_eq!(
                cited_project_cue_for_reply(&state, member, org, conv_id, system, other_start, &reply("Platform has no repositories."), origin).await?,
                ProjectCue { label: Some("Project: Platform".into()), multi_project: false },
                "a read of another project names that project"
            );
            // A search across every project that found nothing read no project.
            let search_start = turn_start - chrono::Duration::seconds(30);
            tool_result("search", json!({"hits": []}), search_start + chrono::Duration::seconds(1)).await?;
            assert_eq!(
                cited_project_cue_for_reply(&state, member, org, conv_id, system, search_start, &reply("Nothing matches."), origin).await?,
                ProjectCue::default(),
                "a cross-project search with no hits must not show the project footer"
            );
            // Live Slack: "what repositories does Knowledge have?" Chief listed the organization's
            // projects (naming Control, which recall recorded) and then read Knowledge. Listing
            // projects reads no project's data: only Knowledge is labelled.
            let list_start = turn_start - chrono::Duration::seconds(20);
            observe(system, list_start + chrono::Duration::seconds(1)).await?;
            tool_result(
                "organization_list",
                json!({"items": [{"id": system, "kind": "project", "projectId": system}, {"id": platform, "kind": "project", "projectId": platform}]}),
                list_start + chrono::Duration::seconds(2),
            )
            .await?;
            event(
                json!({"type": "actions.requested", "data": {"actions": [{"kind": "tool-call", "callId": "call-projects", "toolName": "context", "input": {"kind": "projects"}}]}}),
                list_start + chrono::Duration::seconds(3),
            )
            .await?;
            event(
                json!({"type": "action.result", "data": {"result": {"kind": "tool-result", "callId": "call-projects", "toolName": "context", "output": [{"projectId": system}, {"projectId": platform}]}}}),
                list_start + chrono::Duration::seconds(4),
            )
            .await?;
            assert_eq!(
                cited_project_cue_for_reply(&state, member, org, conv_id, system, list_start, &reply("You have System and Platform."), origin).await?,
                ProjectCue::default(),
                "listing projects must not show a project footer"
            );
            // Code changes, progress, orientation and telemetry are project data too.
            for (n, tool) in ["source_changes_list", "source_change_get", "team_progress", "orient", "signals_inspect", "signals_investigate", "signals_lookup_error", "incidents_list", "incident_get"].into_iter().enumerate() {
                let start = turn_start - chrono::Duration::seconds(10 - n as i64);
                tool_result(tool, json!({"items": []}), start + chrono::Duration::milliseconds(500)).await?;
                assert_eq!(
                    cited_project_cue_for_reply(&state, member, org, conv_id, system, start, &reply("Nothing new."), origin).await?,
                    ProjectCue { label: Some("Project: System".into()), multi_project: false },
                    "{tool} reads the turn's project"
                );
            }

            // Small talk: the recall before the model call recorded a home-project source in
            // this turn, but no tool call read it. No footer.
            observe(sys_res, turn_start + chrono::Duration::seconds(1)).await?;
            assert_eq!(
                cited_project_cue_for_reply(&state, member, org, conv_id, system, turn_start, &reply("Not much! What can I help with?"), origin).await?,
                ProjectCue::default(),
                "small talk must not show the home project footer"
            );

            // A real project answer: a tool call read Platform and System data in this turn.
            let answer_start = turn_start + chrono::Duration::seconds(10);
            observe(plat_res, answer_start + chrono::Duration::seconds(2)).await?;
            observe(sys_res, answer_start + chrono::Duration::seconds(2)).await?;
            tool_read(vec![plat_res], answer_start + chrono::Duration::seconds(3)).await?;
            assert_eq!(
                cited_project_cue_for_reply(&state, member, org, conv_id, system, answer_start, &reply("Platform has one open thread."), origin).await?,
                ProjectCue { label: Some("Project: Platform".into()), multi_project: false },
                "only the project a tool call read is labelled, not the recalled home project"
            );
            tool_read(vec![sys_res, old_res], answer_start + chrono::Duration::seconds(4)).await?;
            assert_eq!(
                cited_project_cue_for_reply(&state, member, org, conv_id, system, answer_start, &reply("Two threads are open."), origin).await?,
                ProjectCue { label: Some("Projects: System, Platform".into()), multi_project: true },
                "a multi-project answer lists the projects read, home first, unreadable Secret omitted"
            );

            // "thanks!" after the answer: the recall records the same sources again in the new
            // turn, and no tool call reads them. No footer.
            let thanks_start = answer_start + chrono::Duration::seconds(20);
            observe(plat_res, thanks_start + chrono::Duration::seconds(1)).await?;
            observe(sys_res, thanks_start + chrono::Duration::seconds(1)).await?;
            assert_eq!(
                cited_project_cue_for_reply(&state, member, org, conv_id, system, thanks_start, &reply("You're welcome!"), origin).await?,
                ProjectCue::default(),
                "thanks must not show a footer"
            );
            // Live Slack: Chief's "thanks!" reply named the project ("...in the System project")
            // with no tool call. Naming a project is not using its data. No footer.
            assert_eq!(
                cited_project_cue_for_reply(&state, member, org, conv_id, system, thanks_start, &reply("You're welcome! Let me know when you want to add threads in the System project."), origin).await?,
                ProjectCue::default(),
                "a thanks reply that names the project must not show a footer"
            );

            let followup_start = thanks_start + chrono::Duration::seconds(30);

            // Follow-up linking resources in both Platform and System resolves both projects
            // directly from the reply links even with zero new tool calls.
            let linked_reply = json!({
                "result": {
                    "text": format!(
                        "Top 2: https://foundry.tryhamster.com/threads/{plat_res} and https://foundry.tryhamster.com/threads/{sys_res}"
                    )
                }
            });
            let linked_cue = cited_project_cue_for_reply(
                &state,
                member,
                org,
                conv_id,
                system,
                followup_start,
                &linked_reply,
                "https://foundry.tryhamster.com",
            )
            .await?;
            assert_eq!(
                linked_cue,
                ProjectCue {
                    label: Some("Projects: System, Platform".into()),
                    multi_project: true,
                }
            );

            // Zero existence leakage: an unreadable Secret resource linked in the reply is ignored.
            let secret_linked = json!({
                "result": {
                    "text": format!(
                        "See https://foundry.tryhamster.com/threads/{old_res} and https://foundry.tryhamster.com/threads/{plat_res}"
                    )
                }
            });
            let secret_cue = cited_project_cue_for_reply(
                &state,
                member,
                org,
                conv_id,
                system,
                followup_start,
                &secret_linked,
                "https://foundry.tryhamster.com",
            )
            .await?;
            assert_eq!(
                secret_cue,
                ProjectCue {
                    label: Some("Project: Platform".into()),
                    multi_project: false,
                }
            );

            Ok(())
        })
        .await
    }

    #[test]
    fn reply_link_extraction_is_precise() {
        let (t1, doc1, proj1, other) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
        let res = json!({
            "startedThreads": [{"threadId": t1.to_string()}],
            "result": {
                "text": format!(
                    "Check https://s.example/threads/{t1}, https://s.example/knowledge/{doc1}, \
                     https://s.example/#settings/projects/{proj1}, and https://other.example/threads/{other}."
                )
            }
        });
        let ids = extract_reply_link_ids(&res, "https://s.example/");
        assert_eq!(ids.resources, vec![t1, doc1]);
        assert_eq!(ids.projects, vec![proj1]);
    }
}
