//! Automatic multi-project Slack routing: deterministic channel-first resolution + Jev
//! decision-model routing through the shared model broker.
//!
//! Routing order for a new ask (a Slack thread already bound in `chat_asks` stays pinned to its
//! conversation's `project_id`, unless the speaker explicitly names another project they can
//! read there ([`named_project`]), which starts a new ask in that project):
//! 1. **Channel-first (0 latency, 0 Jev calls):** For a channel message (`!direct`), find every
//!    non-archived org project whose effective thread-list channel (`slack_thread_list_project_channels`
//!    override or inherited `chat_installs.thread_list_channel`) is this channel.
//!    - If the speaker explicitly names a project they can read, route there: the channel's link
//!      is a default, not a fence.
//!    - If the channel maps to 1+ projects and the speaker can read NONE of them, refuse access
//!      (never route into an unreadable project or leak into another project).
//!    - If exactly 1 mapped project is readable by the speaker, route directly to it (0 Jev calls).
//!    - If 2+ mapped projects are readable by the speaker, narrow Jev to just those projects.
//! 2. **1-project fast path (0 latency, 0 Jev calls):** For DMs or unmapped channels, load all
//!    non-archived org projects the speaker can read. If there is only 1, route directly to it.
//! 3. **Explicit override (0 latency, 0 Jev calls):** If the speaker explicitly names one of the
//!    candidate projects (e.g. `"in Platform, ..."`), honor it unconditionally.
//! 4. **Jev through the shared model broker:** Send ONLY the speaker's readable candidate projects
//!    (name, short description, connected repo names, recent shared thread titles) plus short-window recent DM turns for flat
//!    top-level DMs. For low-confidence/tied write asks, return a 1-line clarification instead of
//!    silently creating work in the wrong project. On Jev failure/timeout or ambiguous read asks,
//!    fall back to `chat_installs.project_id` (if non-archived and readable) else the first
//!    readable candidate.
use super::{
    Install, Message,
    ambient::{
        decide::{Answer, Answers, Question},
        provider, settings,
    },
};
use crate::{AppState, error::AppResult};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    time::Instant,
};
use uuid::Uuid;

/// Jev question key for selecting the target project.
const PROJECT_QUESTION: &str = "project";
/// Jev question key for classifying whether the message requests a write/create action.
const WRITE_QUESTION: &str = "is_write";
/// Minimum top-project probability to consider Jev confident.
const CONFIDENCE_MIN: f64 = 0.60;
/// Minimum margin between top-1 and top-2 project probabilities to avoid a tie.
const MARGIN_MIN: f64 = 0.15;
/// Minimum `is_write` probability to treat the ask as a write/create operation.
const WRITE_THRESHOLD: f64 = 0.60;
/// Minimum probability / margin to use Jev's best guess on an ambiguous read ask instead of fallback.
const READ_GUESS_MIN: f64 = 0.45;
const READ_GUESS_MARGIN: f64 = 0.05;
/// Recency window (minutes) for flat top-level DM context turns.
const FLAT_DM_WINDOW_MINUTES: i32 = 10;
/// Maximum number of recent flat DM turns included in Jev context.
const FLAT_DM_MAX_TURNS: i64 = 2;
/// How long a pending project clarification stays live (minutes).
const CLARIFICATION_TTL_MINUTES: i32 = 15;
/// Maximum length of a project description snippet sent to Jev.
const DESCRIPTION_MAX_CHARS: usize = 240;
/// Most recent thread titles per candidate project sent to Jev.
const RECENT_THREADS_MAX: i64 = 12;
/// Maximum length of one recent thread title sent to Jev.
const THREAD_TITLE_MAX_CHARS: usize = 100;
/// Maximum length of a recent DM turn snippet sent to Jev.
const TURN_MAX_CHARS: usize = 400;
/// Maximum length of the user message sent to Jev.
const MESSAGE_MAX_CHARS: usize = 2_000;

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

/// One recent top-level DM turn within the short recency window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecentDmTurn {
    pub project_id: Uuid,
    pub project_name: String,
    pub text: String,
}

/// How a project was chosen (used for logging and testing).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RouteReason {
    ChannelDirect,
    SingleProject,
    ExplicitOverride,
    JevConfident,
    JevBestGuess,
    FallbackDefault,
    FallbackFirst,
}

impl RouteReason {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::ChannelDirect => "channel_direct",
            Self::SingleProject => "single_project",
            Self::ExplicitOverride => "explicit_override",
            Self::JevConfident => "jev_confident",
            Self::JevBestGuess => "jev_best_guess",
            Self::FallbackDefault => "fallback_default",
            Self::FallbackFirst => "fallback_first",
        }
    }
}

/// Outcome of routing an inbound chat message to a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RouteOutcome {
    /// Route to this project's Chief.
    Routed {
        project_id: Uuid,
        reason: RouteReason,
    },
    /// Low-confidence or tied write/create ask: reply with a 1-line clarification instead of
    /// silently creating work in the wrong project.
    Clarify {
        options: Vec<String>,
        candidate_ids: Vec<Uuid>,
        reply: String,
    },
    /// The channel is mapped to 1+ projects, none of which the speaker can read.
    ChannelAccessDenied,
    /// The speaker cannot read any active project in the organization.
    NoReadableProject,
}

/// Whether `org_id` has two or more non-archived projects.
pub(crate) async fn multi_project_org(pool: &PgPool, org_id: Uuid) -> AppResult<bool> {
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM projects WHERE org_id = $1 AND archived_at IS NULL",
    )
    .bind(org_id)
    .fetch_one(pool)
    .await?;
    Ok(count >= 2)
}

/// Name of `project_id` if it exists.
pub(crate) async fn project_name(pool: &PgPool, project_id: Uuid) -> AppResult<Option<String>> {
    Ok(
        sqlx::query_scalar("SELECT name FROM projects WHERE id = $1")
            .bind(project_id)
            .fetch_optional(pool)
            .await?,
    )
}

/// Returns every non-archived org project whose effective thread-list channel on `install_id` is
/// `conversation_id` (explicit per-project override to `conversation_id`, or no override row and
/// inherited `chat_installs.thread_list_channel = conversation_id`).
pub(crate) async fn mapped_projects_for_channel(
    pool: &PgPool,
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
    .fetch_all(pool)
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
async fn readable_rows(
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

/// The project the speaker explicitly names in `text` ("this lives in the System project",
/// "in Platform, ..."), matched only against projects they can read, so a name they cannot read
/// is never recognised. `None` in a single-project organization or when no project is named.
pub(crate) async fn named_project(
    state: &AppState,
    actor_id: Uuid,
    org_id: Uuid,
    text: &str,
) -> AppResult<Option<Uuid>> {
    if !multi_project_org(&state.pool, org_id).await? {
        return Ok(None);
    }
    let readable = readable_rows(state, actor_id, org_id, None).await?;
    Ok(explicit_project_override(text, &readable).map(|idx| readable[idx].id))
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

async fn attach_repositories(
    pool: &PgPool,
    candidates: &mut [ProjectCandidate],
) -> AppResult<()> {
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

/// Loads up to [`FLAT_DM_MAX_TURNS`] recent top-level DM turns for `external_user_id` within
/// [`FLAT_DM_WINDOW_MINUTES`], filtered to projects in `readable_ids` so restricted project names
/// are never leaked. Returned oldest-first.
pub(crate) async fn recent_flat_dm_turns(
    pool: &PgPool,
    install: &Install,
    conversation_id: &str,
    external_user_id: &str,
    readable_ids: &[Uuid],
) -> AppResult<Vec<RecentDmTurn>> {
    if readable_ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = sqlx::query(
        "SELECT c.project_id, p.name AS project_name, e.envelope \
         FROM chat_asks a \
         JOIN chat_links l ON l.id = a.link_id \
         JOIN agent_conversations c ON c.id = a.invocation_id \
         JOIN projects p ON p.id = c.project_id AND p.archived_at IS NULL \
         LEFT JOIN chat_events e ON e.install_id = a.install_id AND e.event_id = a.last_event_id \
         WHERE a.install_id = $1 \
           AND a.conversation_id = $2 \
           AND l.external_user_id = $3 \
           AND c.project_id = ANY($4) \
           AND a.updated_at >= now() - make_interval(mins => $5) \
         ORDER BY a.updated_at DESC \
         LIMIT $6",
    )
    .bind(install.id)
    .bind(conversation_id)
    .bind(external_user_id)
    .bind(readable_ids)
    .bind(FLAT_DM_WINDOW_MINUTES)
    .bind(FLAT_DM_MAX_TURNS)
    .fetch_all(pool)
    .await?;
    let mut turns: Vec<RecentDmTurn> = rows
        .into_iter()
        .filter_map(|row| {
            let envelope: Option<Value> = row.get("envelope");
            let text = envelope
                .as_ref()
                .and_then(|env| {
                    install
                        .provider
                        .message(env, &install.app_user_id)
                        .map(|m| m.text)
                        .or_else(|| env["event"]["text"].as_str().map(str::to_owned))
                })
                .unwrap_or_default();
            let text = truncate_chars(text.trim(), TURN_MAX_CHARS);
            if text.is_empty() {
                return None;
            }
            Some(RecentDmTurn {
                project_id: row.get("project_id"),
                project_name: row.get("project_name"),
                text,
            })
        })
        .collect();
    turns.reverse();
    Ok(turns)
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

    if tied {
        None
    } else {
        best.map(|(idx, _)| idx)
    }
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
    let no_punct = lower.trim_end_matches(|c: char| matches!(c, '?' | '.' | '!' | ' '));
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

/// Builds the state text passed to Jev for project routing.
pub(crate) fn routing_state(
    message_text: &str,
    direct: bool,
    recent_dm_turns: &[RecentDmTurn],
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
    if !recent_dm_turns.is_empty() {
        let turns: Vec<String> = recent_dm_turns
            .iter()
            .map(|t| format!("- Previous DM (project \"{}\"): {}", t.project_name, t.text))
            .collect();
        sections.push(format!(
            "Recent direct messages from this member (oldest first, within the last {FLAT_DM_WINDOW_MINUTES} minutes):\n{}",
            turns.join("\n")
        ));
    }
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
        parts.push(format!("Repositories: {}", candidate.repositories.join(", ")));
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

/// Selects the fallback project: `default_project_id` if it is present in `candidates` (which
/// guarantees it is non-archived and readable by the speaker), else `candidates[0]`.
pub(crate) fn fallback_project(
    default_project_id: Option<Uuid>,
    candidates: &[ProjectCandidate],
) -> Option<(Uuid, RouteReason)> {
    if let Some(default_id) = default_project_id
        && candidates.iter().any(|c| c.id == default_id)
    {
        return Some((default_id, RouteReason::FallbackDefault));
    }
    candidates
        .first()
        .map(|c| (c.id, RouteReason::FallbackFirst))
}

/// Formats the 1-line Slack clarification when a write/create ask is ambiguous or tied.
pub(crate) fn clarification_text(names: &[String]) -> String {
    match names {
        [] => "Which project should this go in? Reply with the project name.".into(),
        [only] => format!("Which project should this go in: **{only}**? Reply with the project name."),
        [first, second] => format!(
            "Which project should this go in: **{first}** or **{second}**? Reply with the project name."
        ),
        many => {
            let (last, head) = many.split_last().expect("non-empty slice");
            let joined = head
                .iter()
                .map(|n| format!("**{n}**"))
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "Which project should this go in: {joined}, or **{last}**? Reply with the project name."
            )
        }
    }
}

/// A persisted pending project clarification awaiting the speaker's project choice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingClarification {
    pub conversation_id: String,
    pub thread_id: String,
    pub external_user_id: String,
    pub original_text: String,
    pub candidate_project_ids: Vec<Uuid>,
}

/// Saves or refreshes a short-lived pending clarification for `(install_id, conversation_id, thread_id)`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn save_clarification(
    pool: &PgPool,
    install_id: Uuid,
    conversation_id: &str,
    thread_id: &str,
    external_user_id: &str,
    original_text: &str,
    candidate_project_ids: &[Uuid],
) -> AppResult<()> {
    let text = truncate_chars(original_text.trim(), 8000);
    sqlx::query(
        "INSERT INTO chat_project_clarifications(install_id,conversation_id,thread_id,external_user_id,original_text,candidate_project_ids,expires_at) \
         VALUES($1,$2,$3,$4,$5,$6,now()+make_interval(mins=>$7)) \
         ON CONFLICT (install_id,conversation_id,thread_id) DO UPDATE SET \
           external_user_id=excluded.external_user_id, \
           original_text=excluded.original_text, \
           candidate_project_ids=excluded.candidate_project_ids, \
           expires_at=excluded.expires_at, \
           created_at=now()",
    )
    .bind(install_id)
    .bind(conversation_id)
    .bind(thread_id)
    .bind(external_user_id)
    .bind(&text)
    .bind(candidate_project_ids)
    .bind(CLARIFICATION_TTL_MINUTES)
    .execute(pool)
    .await?;
    Ok(())
}

/// Looks up an unexpired pending clarification belonging to `external_user_id`.
/// For channel threads and threaded DMs (`!flat_dm`), matches exact `(conversation_id, thread_id)`.
/// For flat top-level DMs (`flat_dm`), matches the speaker's most recent unexpired clarification
/// in that DM conversation.
pub(crate) async fn find_pending_clarification(
    pool: &PgPool,
    install_id: Uuid,
    conversation_id: &str,
    thread_id: &str,
    external_user_id: &str,
    flat_dm: bool,
) -> AppResult<Option<PendingClarification>> {
    let row = if flat_dm {
        sqlx::query(
            "SELECT conversation_id, thread_id, external_user_id, original_text, candidate_project_ids \
             FROM chat_project_clarifications \
             WHERE install_id=$1 AND conversation_id=$2 AND external_user_id=$3 AND expires_at>now() \
             ORDER BY created_at DESC \
             LIMIT 1",
        )
        .bind(install_id)
        .bind(conversation_id)
        .bind(external_user_id)
        .fetch_optional(pool)
        .await?
    } else {
        sqlx::query(
            "SELECT conversation_id, thread_id, external_user_id, original_text, candidate_project_ids \
             FROM chat_project_clarifications \
             WHERE install_id=$1 AND conversation_id=$2 AND thread_id=$3 AND external_user_id=$4 AND expires_at>now()",
        )
        .bind(install_id)
        .bind(conversation_id)
        .bind(thread_id)
        .bind(external_user_id)
        .fetch_optional(pool)
        .await?
    };
    Ok(row.map(|r| PendingClarification {
        conversation_id: r.get("conversation_id"),
        thread_id: r.get("thread_id"),
        external_user_id: r.get("external_user_id"),
        original_text: r.get("original_text"),
        candidate_project_ids: r.get("candidate_project_ids"),
    }))
}

/// Removes a consumed or superseded pending clarification.
pub(crate) async fn clear_clarification(
    pool: &PgPool,
    install_id: Uuid,
    conversation_id: &str,
    thread_id: &str,
) -> AppResult<()> {
    sqlx::query(
        "DELETE FROM chat_project_clarifications WHERE install_id=$1 AND conversation_id=$2 AND thread_id=$3",
    )
    .bind(install_id)
    .bind(conversation_id)
    .bind(thread_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Deletes expired pending clarifications (called from `worker::prune_rows`).
pub(crate) async fn prune_clarifications(pool: &PgPool) -> AppResult<()> {
    sqlx::query("DELETE FROM chat_project_clarifications WHERE expires_at < now()")
        .execute(pool)
        .await?;
    Ok(())
}

/// Matches a user's reply to a pending clarification against ONLY `candidates` (which must
/// already be filtered to projects the speaker can read).
///
/// Returns `Some((candidate_idx, None))` when the reply only names a project (`"System"`,
/// `"in Platform"`, `"the System project."`), signaling that the saved `original_text` should run.
/// Returns `Some((candidate_idx, Some(updated_text)))` when the reply gives an explicit directive
/// with updated ask text (`"in System, open a thread for deploys"`).
pub(crate) fn match_clarification_reply(
    reply_text: &str,
    candidates: &[ProjectCandidate],
) -> Option<(usize, Option<String>)> {
    let trimmed = reply_text.trim();
    if trimmed.is_empty() || candidates.is_empty() {
        return None;
    }
    let normalized = trimmed
        .trim_end_matches(|c: char| matches!(c, '.' | '!' | '?' | ',' | ':' | ' '))
        .to_lowercase();

    // 1. Bare project name or short prepositional answer -> resume saved original_text.
    let mut bare_match: Option<(usize, usize)> = None;
    let mut bare_tied = false;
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
            let exact_forms = [
                name.clone(),
                format!("in {name}"),
                format!("for {name}"),
                format!("under {name}"),
                format!("project {name}"),
                format!("the {name} project"),
                format!("in project {name}"),
                format!("in the {name} project"),
                format!("for project {name}"),
                format!("for the {name} project"),
            ];
            if exact_forms.iter().any(|form| normalized == *form) {
                matched_len = Some(matched_len.map_or(name.len(), |prev| prev.max(name.len())));
            }
        }
        if let Some(len) = matched_len {
            match bare_match {
                None => {
                    bare_match = Some((idx, len));
                    bare_tied = false;
                }
                Some((_, prev_len)) if len > prev_len => {
                    bare_match = Some((idx, len));
                    bare_tied = false;
                }
                Some((_, prev_len)) if len == prev_len => {
                    bare_tied = true;
                }
                _ => {}
            }
        }
    }
    if !bare_tied
        && let Some((idx, _)) = bare_match
    {
        return Some((idx, None));
    }

    // 2. Explicit directive with updated ask text (e.g. "in System, open a thread for deploys").
    explicit_project_override(trimmed, candidates).map(|idx| (idx, Some(trimmed.to_owned())))
}

/// Pure decision combiner for Jev's project routing answers.
pub(crate) fn decide_from_answers(
    answers: &Answers,
    candidates: &[ProjectCandidate],
    default_project_id: Option<Uuid>,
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

    let is_write_p = match answers.get(WRITE_QUESTION) {
        Some(Answer::YesNo(p)) if p.is_finite() => *p,
        _ => 0.0,
    };
    let probs: &BTreeMap<String, f64> = match answers.get(PROJECT_QUESTION) {
        Some(Answer::Choice(map)) => map,
        _ => {
            return match fallback_project(default_project_id, candidates) {
                Some((project_id, reason)) => RouteOutcome::Routed { project_id, reason },
                None => RouteOutcome::NoReadableProject,
            };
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
    let (second_idx, p2) = ranked[1];
    let margin = p1 - p2;
    let confident = p1 >= CONFIDENCE_MIN && margin >= MARGIN_MIN;

    if confident {
        return RouteOutcome::Routed {
            project_id: candidates[top_idx].id,
            reason: RouteReason::JevConfident,
        };
    }

    if is_write_p >= WRITE_THRESHOLD {
        let options = vec![
            candidates[top_idx].name.clone(),
            candidates[second_idx].name.clone(),
        ];
        let candidate_ids: Vec<Uuid> = candidates.iter().map(|c| c.id).collect();
        let reply = clarification_text(&options);
        return RouteOutcome::Clarify {
            options,
            candidate_ids,
            reply,
        };
    }

    if p1 >= READ_GUESS_MIN && margin >= READ_GUESS_MARGIN {
        return RouteOutcome::Routed {
            project_id: candidates[top_idx].id,
            reason: RouteReason::JevBestGuess,
        };
    }

    match fallback_project(default_project_id, candidates) {
        Some((project_id, reason)) => RouteOutcome::Routed { project_id, reason },
        None => RouteOutcome::NoReadableProject,
    }
}

/// Resolves the target project for an inbound Slack `@mention` or DM that is NOT already pinned
/// to an existing `chat_asks` thread.
pub(crate) async fn resolve_for_message(
    state: &AppState,
    install: &Install,
    actor_id: Uuid,
    org_id: Uuid,
    message: &Message,
    event_id: &str,
) -> AppResult<RouteOutcome> {
    resolve_for_message_with(
        state,
        install,
        actor_id,
        org_id,
        message,
        event_id,
        |prompt_state, questions, attribution| {
            call_jev(state, org_id, install.project_id, prompt_state, questions, attribution)
        },
    )
    .await
}

/// Same as [`resolve_for_message`], with an injectable Jev runner for deterministic testing.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn resolve_for_message_with<F, Fut>(
    state: &AppState,
    install: &Install,
    actor_id: Uuid,
    org_id: Uuid,
    message: &Message,
    event_id: &str,
    jev_runner: F,
) -> AppResult<RouteOutcome>
where
    F: FnOnce(String, Vec<Question>, Value) -> Fut,
    Fut: Future<Output = Result<JevCallResult, JevCallError>>,
{
    let all_readable = readable_candidates(state, actor_id, org_id, None).await?;
    // 1. Channel-first routing (deterministic, 0 latency) for non-DM channels. A project the
    //    speaker names explicitly wins over the channel's link: the channel is a default, not a
    //    fence, and the name is matched only against projects the speaker can read.
    let (candidates, from_channel_mapping) = if !message.direct {
        let mapped =
            mapped_projects_for_channel(&state.pool, install.id, org_id, &message.conversation)
                .await?;
        if !mapped.is_empty() {
            if let Some(idx) = explicit_project_override(&message.text, &all_readable) {
                return Ok(RouteOutcome::Routed {
                    project_id: all_readable[idx].id,
                    reason: RouteReason::ExplicitOverride,
                });
            }
            let readable: Vec<ProjectCandidate> = all_readable
                .into_iter()
                .filter(|candidate| mapped.contains(&candidate.id))
                .collect();
            if readable.is_empty() {
                return Ok(RouteOutcome::ChannelAccessDenied);
            }
            if readable.len() == 1 {
                return Ok(RouteOutcome::Routed {
                    project_id: readable[0].id,
                    reason: RouteReason::ChannelDirect,
                });
            }
            (readable, true)
        } else {
            (all_readable, false)
        }
    } else {
        (all_readable, false)
    };

    if candidates.is_empty() {
        return Ok(RouteOutcome::NoReadableProject);
    }

    // 2. 1-project fast path (0 ms, 0 tokens).
    if candidates.len() == 1 {
        return Ok(RouteOutcome::Routed {
            project_id: candidates[0].id,
            reason: RouteReason::SingleProject,
        });
    }

    // 3. Explicit user override (e.g. "in Platform, ...").
    if let Some(idx) = explicit_project_override(&message.text, &candidates) {
        return Ok(RouteOutcome::Routed {
            project_id: candidates[idx].id,
            reason: RouteReason::ExplicitOverride,
        });
    }

    // 4. Flat-DM short-window context for unthreaded top-level DM messages.
    let recent_dm_turns = if message.direct && !message.in_thread {
        let readable_ids: Vec<Uuid> = candidates.iter().map(|c| c.id).collect();
        recent_flat_dm_turns(
            &state.pool,
            install,
            &message.conversation,
            &message.user,
            &readable_ids,
        )
        .await?
    } else {
        Vec::new()
    };

    // 5. Call Jev through the shared model broker.
    let prompt_state = routing_state(&message.text, message.direct, &recent_dm_turns, &candidates);
    let questions = routing_questions(&candidates);
    let attribution = json!({
        "organization": org_id,
        "project": install.project_id,
        "channel": message.conversation,
        "tier": "project_routing",
    });

    let started = Instant::now();
    let result = jev_runner(prompt_state.clone(), questions, attribution).await;
    let latency_ms = started.elapsed().as_millis().min(i64::MAX as u128) as i64;

    let mut detail = json!({
        "channel_mapped": from_channel_mapping,
        "candidate_count": candidates.len(),
        "recent_dm_turns": recent_dm_turns.len(),
    });

    let (outcome_label, route_outcome, provider_name, model_name, input_tokens, cost_usd, failure) =
        match result {
            Ok(call) => {
                let mut named = Some((call.provider.clone(), call.model.clone()));
                super::ambient::billed(&mut named, &mut detail, &call.decision);
                let (prov, modl) = named.unwrap_or_default();
                detail["answers"] = super::ambient::decide::answers_json(&call.decision.answers);
                let route = decide_from_answers(&call.decision.answers, &candidates, install.project_id);
                match &route {
                    RouteOutcome::Routed { project_id, reason } => {
                        detail["chosen_project_id"] = json!(project_id);
                        detail["reason"] = json!(reason.as_str());
                    }
                    RouteOutcome::Clarify { options, .. } => {
                        detail["clarify_options"] = json!(options);
                    }
                    _ => {}
                }
                (
                    "decided",
                    route,
                    prov,
                    modl,
                    call.decision.input_tokens,
                    call.decision.cost_usd,
                    None,
                )
            }
            Err(err) => {
                tracing::warn!(
                    install = %install.id,
                    error = %err.message,
                    "project routing Jev call failed; using fallback project"
                );
                let fallback = match fallback_project(install.project_id, &candidates) {
                    Some((project_id, reason)) => {
                        detail["chosen_project_id"] = json!(project_id);
                        detail["reason"] = json!(reason.as_str());
                        RouteOutcome::Routed { project_id, reason }
                    }
                    None => RouteOutcome::NoReadableProject,
                };
                (
                    "failed",
                    fallback,
                    err.provider.unwrap_or_default(),
                    err.model.unwrap_or_default(),
                    None,
                    None,
                    Some(truncate_chars(&err.message, 500)),
                )
            }
        };

    let chosen_project = match &route_outcome {
        RouteOutcome::Routed { project_id, .. } => Some(*project_id),
        _ => install.project_id,
    };
    let should_engage = matches!(route_outcome, RouteOutcome::Routed { .. });
    let excerpt = truncate_chars(&prompt_state, 8000);
    if let Err(error) = sqlx::query(
        "INSERT INTO chat_decisions(id,install_id,conversation_id,thread_id,last_event_id,kind,outcome,should_engage,suggested_mode,posted,provider,model,latency_ms,input_tokens,detail,excerpt,failure,project_id,cost_usd) \
         VALUES($1,$2,$3,$4,$5,'project_routing',$6,$7,NULL,false,$8,$9,$10,$11,$12,$13,$14,$15,$16) ON CONFLICT DO NOTHING",
    )
    .bind(Uuid::new_v4())
    .bind(install.id)
    .bind(&message.conversation)
    .bind(&message.thread)
    .bind(event_id)
    .bind(outcome_label)
    .bind(should_engage)
    .bind(&provider_name)
    .bind(&model_name)
    .bind(latency_ms)
    .bind(input_tokens)
    .bind(&detail)
    .bind(&excerpt)
    .bind(&failure)
    .bind(chosen_project)
    .bind(cost_usd)
    .execute(&state.pool)
    .await
    {
        tracing::warn!(install = %install.id, %event_id, %error, "project routing decision not recorded");
    }

    Ok(route_outcome)
}

/// Resolves the target project for an ambient channel burst:
/// 1. Channel-first mapping (1 mapped project -> direct, 0 Jev calls).
/// 2. 1 non-archived org project -> direct, 0 Jev calls.
/// 3. Explicit project mention in burst text -> direct, 0 Jev calls.
/// 4. Jev through the shared model broker, with fallback to `default_project_id` (if non-archived)
///    else first candidate.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn resolve_for_ambient(
    state: &AppState,
    install_id: Uuid,
    org_id: Uuid,
    default_project_id: Option<Uuid>,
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
    let prompt_state = routing_state(burst_text, false, &[], &candidates);
    let questions = routing_questions(&candidates);
    let attribution = json!({
        "organization": org_id,
        "project": default_project_id,
        "channel": conversation_id,
        "tier": "ambient_project_routing",
    });
    match call_jev(
        state,
        org_id,
        default_project_id,
        prompt_state,
        questions,
        attribution,
    )
    .await
    {
        Ok(call) => match decide_from_answers(&call.decision.answers, &candidates, default_project_id) {
            RouteOutcome::Routed { project_id, .. } => Ok(Some(project_id)),
            // Ambient bursts are read-only observations, never clarify; use fallback.
            _ => Ok(fallback_project(default_project_id, &candidates).map(|(id, _)| id)),
        },
        Err(err) => {
            tracing::debug!(
                %install_id,
                error = %err.message,
                "ambient project routing Jev call unavailable; using fallback"
            );
            Ok(fallback_project(default_project_id, &candidates).map(|(id, _)| id))
        }
    }
}

pub(crate) struct JevCallResult {
    pub provider: String,
    pub model: String,
    pub decision: provider::Decision,
}

pub(crate) struct JevCallError {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub message: String,
}

async fn call_jev(
    state: &AppState,
    org_id: Uuid,
    default_project_id: Option<Uuid>,
    prompt_state: String,
    questions: Vec<Question>,
    attribution: Value,
) -> Result<JevCallResult, JevCallError> {
    let resolved = settings::resolve(&state.pool, org_id, default_project_id)
        .await
        .map_err(|f| JevCallError {
            provider: f.provider,
            model: f.model,
            message: f.message,
        })?;
    let provider_name = resolved.provider.kind().as_str().to_owned();
    let model_name = resolved.provider.model().to_owned();
    let decision = provider::decide(
        resolved.provider.as_ref(),
        resolved.key.as_ref().map(|k| k.as_str()),
        &prompt_state,
        &questions,
        attribution,
    )
    .await
    .map_err(|message| JevCallError {
        provider: Some(provider_name.clone()),
        model: Some(model_name.clone()),
        message,
    })?;
    Ok(JevCallResult {
        provider: provider_name,
        model: model_name,
        decision,
    })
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
            assert_eq!(explicit_project_override(text, &candidates), Some(1), "{text}");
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
    fn match_clarification_reply_handles_bare_names_and_updated_asks() {
        let candidates = vec![
            candidate("System", "system", None, &[]),
            candidate("Platform", "platform", None, &[]),
        ];
        assert_eq!(match_clarification_reply("System", &candidates), Some((0, None)));
        assert_eq!(match_clarification_reply("platform.", &candidates), Some((1, None)));
        assert_eq!(match_clarification_reply("in Platform!", &candidates), Some((1, None)));
        assert_eq!(
            match_clarification_reply("in System, open a thread for deploys", &candidates),
            Some((0, Some("in System, open a thread for deploys".into())))
        );
        assert_eq!(match_clarification_reply("never mind, check billing", &candidates), None);
    }

    #[test]
    fn decide_from_answers_clarifies_on_low_confidence_or_tied_write_but_falls_back_on_read() {
        let c0 = candidate("System", "system", Some("Core studio"), &["gethamster/oss-system"]);
        let c1 = candidate("Platform", "platform", Some("Infra"), &["gethamster/platform"]);
        let candidates = vec![c0.clone(), c1.clone()];

        // Confident write -> routes directly.
        let confident_write = choice_answers(&[("p0", 0.12), ("p1", 0.88)], 0.90);
        assert_eq!(
            decide_from_answers(&confident_write, &candidates, Some(c0.id)),
            RouteOutcome::Routed {
                project_id: c1.id,
                reason: RouteReason::JevConfident,
            }
        );

        // Tied write -> 1-line clarification.
        let tied_write = choice_answers(&[("p0", 0.52), ("p1", 0.48)], 0.85);
        assert_eq!(
            decide_from_answers(&tied_write, &candidates, Some(c0.id)),
            RouteOutcome::Clarify {
                options: vec!["System".into(), "Platform".into()],
                candidate_ids: vec![c0.id, c1.id],
                reply: "Which project should this go in: **System** or **Platform**? Reply with the project name.".into(),
            }
        );

        // Tied read -> falls back to default_project_id if readable.
        let tied_read = choice_answers(&[("p0", 0.51), ("p1", 0.49)], 0.15);
        assert_eq!(
            decide_from_answers(&tied_read, &candidates, Some(c1.id)),
            RouteOutcome::Routed {
                project_id: c1.id,
                reason: RouteReason::FallbackDefault,
            }
        );

        // Tied read with archived/unreadable default -> falls back to first readable candidate.
        let archived_default = Uuid::new_v4();
        assert_eq!(
            decide_from_answers(&tied_read, &candidates, Some(archived_default)),
            RouteOutcome::Routed {
                project_id: c0.id,
                reason: RouteReason::FallbackFirst,
            }
        );

        // Ambiguous-but-leaning read (0.55 vs 0.45) -> best guess.
        let leaning_read = choice_answers(&[("p0", 0.45), ("p1", 0.55)], 0.10);
        assert_eq!(
            decide_from_answers(&leaning_read, &candidates, Some(c0.id)),
            RouteOutcome::Routed {
                project_id: c1.id,
                reason: RouteReason::JevBestGuess,
            }
        );
    }

    #[test]
    fn routing_state_includes_rich_context_and_recent_dm_turns() {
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
        let turns = vec![RecentDmTurn {
            project_id: c1.id,
            project_name: "Platform".into(),
            text: "How is the egress proxy rollout going?".into(),
        }];
        let state = routing_state("yes, check staging too", true, &turns, &[c0, c1]);
        assert!(state.contains("Previous DM (project \"Platform\"): How is the egress proxy rollout going?"));
        assert!(state.contains("[p0] System — Description: Studio and agent harness — Repositories: gethamster/oss-system"));
        assert!(state.contains("[p1] Platform — Description: Cloud infra — Repositories: gethamster/oss-sre"));
    }

    #[test]
    fn ask_reply_blocks_adds_subtle_project_cue_only_when_present() {
        assert!(
            crate::chat::slack::ask_reply_blocks("All green.", &[], None, None).is_none(),
            "single-project reply without images uses plain text"
        );
        let blocks =
            crate::chat::slack::ask_reply_blocks("All green.", &[], None, Some("Platform"))
            .expect("multi-project reply builds blocks");
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["type"], "markdown");
        assert_eq!(blocks[0]["text"], "All green.");
        assert_eq!(blocks[1]["type"], "context");
        assert_eq!(blocks[1]["elements"][0]["text"], "Project: Platform");
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_multi_project_slack_routing_covers_all_paths() -> anyhow::Result<()> {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        studio_db::test_util::isolated("slack_auto_project_routing", |pool| async move {
            let state = crate::chat::thread_list::tests::test_state(pool.clone()).await;

            // Create org admin (owns all projects) and a regular member with scoped read access.
            let admin = Uuid::new_v4();
            let member = Uuid::new_v4();
            let single_reader = Uuid::new_v4();
            for (id, name) in [
                (admin, "Admin User"),
                (member, "Scoped Member"),
                (single_reader, "Single Project Reader"),
            ] {
                sqlx::query("INSERT INTO users(id,name,email) VALUES($1,$2,$3)")
                    .bind(id)
                    .bind(name)
                    .bind(format!("{id}@test.invalid"))
                    .execute(&pool)
                    .await?;
            }
            let org = state.authz.bootstrap_org(admin).await?;
            for id in [member, single_reader] {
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
                desc: &str,
                repo: &str,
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
                    "INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) \
                     VALUES($1,$2,$1,$2,'project',$3,$4)",
                )
                .bind(id)
                .bind(org)
                .bind(json!({"description": desc}))
                .bind(creator)
                .execute(pool)
                .await?;
                let repo_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state) \
                     VALUES($1,'routing-test','our-git','token',$2,'organization',$3,'Our Git',$4,'default','active')",
                )
                .bind(repo_id)
                .bind(format!("source-{repo_id}"))
                .bind(org)
                .bind(format!("our-git-{repo_id}"))
                .execute(pool)
                .await?;
                sqlx::query(
                    "INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) \
                     VALUES($1,$2,$3,'main',true)",
                )
                .bind(repo_id)
                .bind(id)
                .bind(repo)
                .execute(pool)
                .await?;
                Ok(id)
            }

            let system = create_project(
                &pool,
                org,
                admin,
                "System",
                "system",
                "Core Studio and agent harness",
                "gethamster/oss-system",
            )
            .await?;
            let platform = create_project(
                &pool,
                org,
                admin,
                "Platform",
                "platform",
                "Cloud infra and egress proxies",
                "gethamster/oss-sre",
            )
            .await?;
            let billing = create_project(
                &pool,
                org,
                admin,
                "Billing",
                "billing",
                "Credits and Stripe invoicing",
                "gethamster/oss-billing",
            )
            .await?;
            let restricted = create_project(
                &pool,
                org,
                admin,
                "Secret Security",
                "secret-security",
                "Confidential incident response",
                "gethamster/secret-sec",
            )
            .await?;

            // Grant `member` read access to System, Platform, Billing (NOT Secret Security).
            for proj in [system, platform, billing] {
                sqlx::query(
                    "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) \
                     SELECT $1,$2,$3,'user',$4,id,'allow','explicit' \
                     FROM authz_roles WHERE org_id=$2 AND name='Contributor'",
                )
                .bind(Uuid::new_v4())
                .bind(org)
                .bind(proj)
                .bind(member)
                .execute(&pool)
                .await?;
            }
            // Grant `single_reader` read access ONLY to Platform.
            sqlx::query(
                "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) \
                 SELECT $1,$2,$3,'user',$4,id,'allow','explicit' \
                 FROM authz_roles WHERE org_id=$2 AND name='Contributor'",
            )
            .bind(Uuid::new_v4())
            .bind(org)
            .bind(platform)
            .bind(single_reader)
            .execute(&pool)
            .await?;

            // Install Slack with default thread_list_channel = C_SHARED (System + Billing inherit it),
            // Platform overridden to C_PLAT, Secret Security overridden to C_SECRET.
            let install_id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id,thread_list_channel) \
                 VALUES($1,$2,'slack','T1','UBOT','token-ref',9,$3,'C_SHARED')",
            )
            .bind(install_id)
            .bind(org)
            .bind(system)
            .execute(&pool)
            .await?;
            for (proj, ch) in [(platform, "C_PLAT"), (restricted, "C_SECRET")] {
                sqlx::query(
                    "INSERT INTO slack_thread_list_project_channels(install_id,project_id,channel_id) \
                     VALUES($1,$2,$3)",
                )
                .bind(install_id)
                .bind(proj)
                .bind(ch)
                .execute(&pool)
                .await?;
            }

            let install = Install {
                id: install_id,
                provider: crate::chat::Provider::Slack,
                app_user_id: "UBOT".into(),
                token: "xoxb-test".into(),
                project_id: Some(system),
                app_version: 9,
            };

            let msg = |conv: &str, thread: &str, in_thread: bool, direct: bool, text: &str| {
                Message {
                    user: "UMEMBER".into(),
                    conversation: conv.into(),
                    thread: thread.into(),
                    in_thread,
                    text: text.into(),
                    direct,
                    mention: !direct,
                    mentions_other: false,
                    files: Vec::new(),
                }
            };

            // 1. Channel-first routing: C_PLAT maps ONLY to Platform -> 0 Jev calls!
            let calls = Arc::new(AtomicUsize::new(0));
            let c1 = calls.clone();
            let outcome = resolve_for_message_with(
                &state,
                &install,
                member,
                org,
                &msg("C_PLAT", "1.1", false, false, "why is staging slow?"),
                "ev-chan-direct",
                move |_, _, _| {
                    c1.fetch_add(1, Ordering::SeqCst);
                    async { unreachable!("Jev must not be called for 1-project channel") }
                },
            )
            .await?;
            assert_eq!(
                outcome,
                RouteOutcome::Routed {
                    project_id: platform,
                    reason: RouteReason::ChannelDirect,
                }
            );
            assert_eq!(calls.load(Ordering::SeqCst), 0);

            // 1b. A project the speaker names wins over the channel's link, 0 Jev calls. A name
            //     the speaker cannot read is not recognised: the channel's project stays.
            let outcome = resolve_for_message_with(
                &state,
                &install,
                member,
                org,
                &msg("C_PLAT", "1.11", false, false, "fix the invoice email, this lives in the billing project"),
                "ev-chan-named",
                |_, _, _| async { unreachable!("Jev must not be called for a named project") },
            )
            .await?;
            assert_eq!(
                outcome,
                RouteOutcome::Routed {
                    project_id: billing,
                    reason: RouteReason::ExplicitOverride,
                }
            );
            let outcome = resolve_for_message_with(
                &state,
                &install,
                member,
                org,
                &msg("C_PLAT", "1.12", false, false, "open the incident in secret security"),
                "ev-chan-named-unreadable",
                |_, _, _| async { unreachable!("Jev must not be called for 1-project channel") },
            )
            .await?;
            assert_eq!(
                outcome,
                RouteOutcome::Routed {
                    project_id: platform,
                    reason: RouteReason::ChannelDirect,
                }
            );
            assert_eq!(
                named_project(&state, member, org, "this lives in the billing project").await?,
                Some(billing)
            );
            assert_eq!(
                named_project(&state, member, org, "this lives in the secret security project").await?,
                None
            );

            // 2. Permission boundary on channel: C_SECRET maps ONLY to Secret Security -> denied, 0 Jev calls!
            let c2 = calls.clone();
            let outcome = resolve_for_message_with(
                &state,
                &install,
                member,
                org,
                &msg("C_SECRET", "1.2", false, false, "what happened?"),
                "ev-chan-denied",
                move |_, _, _| {
                    c2.fetch_add(1, Ordering::SeqCst);
                    async { unreachable!("Jev must not be called for denied channel") }
                },
            )
            .await?;
            assert_eq!(outcome, RouteOutcome::ChannelAccessDenied);
            assert_eq!(calls.load(Ordering::SeqCst), 0);

            // Billing works on invoice emails in a shared thread and on a private one; only the
            // shared thread's title reaches the routing model.
            for (title, private) in [("Invoice email layout", false), ("Private pricing talks", true)] {
                let thread = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,data,creator_id) \
                     VALUES($1,$2,$3,$3,'thread',$4,'{}',$5)",
                )
                .bind(thread)
                .bind(org)
                .bind(billing)
                .bind(private)
                .bind(admin)
                .execute(&pool)
                .await?;
                sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,$2,'')")
                    .bind(thread)
                    .bind(title)
                    .execute(&pool)
                    .await?;
            }

            // 3. Shared channel (C_SHARED has Billing + System, NOT Platform or Secret Security):
            //    Jev is called narrowed to ONLY [Billing, System]!
            let c3 = calls.clone();
            let seen_prompt = Arc::new(std::sync::Mutex::new(String::new()));
            let sp = seen_prompt.clone();
            let outcome = resolve_for_message_with(
                &state,
                &install,
                member,
                org,
                &msg("C_SHARED", "1.3", false, false, "why did invoice fail?"),
                "ev-shared",
                move |prompt, questions, _| {
                    c3.fetch_add(1, Ordering::SeqCst);
                    *sp.lock().unwrap() = prompt;
                    assert_eq!(questions.len(), 2);
                    // Options ordered by name: p0=Billing, p1=System
                    async {
                        Ok(JevCallResult {
                            provider: "typesafe".into(),
                            model: "jev-1.14.0".into(),
                            decision: provider::Decision {
                                answers: choice_answers(&[("p0", 0.91), ("p1", 0.09)], 0.10),
                                ..provider::Decision::default()
                            },
                        })
                    }
                },
            )
            .await?;
            assert_eq!(
                outcome,
                RouteOutcome::Routed {
                    project_id: billing,
                    reason: RouteReason::JevConfident,
                }
            );
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            {
                let prompt = seen_prompt.lock().unwrap();
                assert!(prompt.contains("Billing") && prompt.contains("gethamster/oss-billing"));
                assert!(prompt.contains("System") && prompt.contains("gethamster/oss-system"));
                assert!(!prompt.contains("Platform"), "shared channel narrows out other channels");
                assert!(!prompt.contains("Secret Security"), "restricted project never leaks");
                assert!(prompt.contains("Recent threads: Invoice email layout"));
                assert!(!prompt.contains("Private pricing talks"), "private threads stay out");
            }

            // 4. 1-project fast path: single_reader only reads Platform -> 0 Jev calls in DM!
            let c4 = calls.clone();
            let outcome = resolve_for_message_with(
                &state,
                &install,
                single_reader,
                org,
                &msg("D1", "2.1", false, true, "status update?"),
                "ev-single",
                move |_, _, _| {
                    c4.fetch_add(1, Ordering::SeqCst);
                    async { unreachable!("Jev must not be called for 1-project reader") }
                },
            )
            .await?;
            assert_eq!(
                outcome,
                RouteOutcome::Routed {
                    project_id: platform,
                    reason: RouteReason::SingleProject,
                }
            );
            assert_eq!(calls.load(Ordering::SeqCst), 1);

            // 5. Explicit override ("in Platform, ...") skips Jev!
            let c5 = calls.clone();
            let outcome = resolve_for_message_with(
                &state,
                &install,
                member,
                org,
                &msg("D2", "2.2", false, true, "in Platform, check the egress rollout"),
                "ev-override",
                move |_, _, _| {
                    c5.fetch_add(1, Ordering::SeqCst);
                    async { unreachable!("Explicit override must skip Jev") }
                },
            )
            .await?;
            assert_eq!(
                outcome,
                RouteOutcome::Routed {
                    project_id: platform,
                    reason: RouteReason::ExplicitOverride,
                }
            );
            assert_eq!(calls.load(Ordering::SeqCst), 1);

            // 6. Flat-DM short-window context: seed one recent DM turn (2 min ago, Platform)
            //    and one stale DM turn (25 min ago, Billing), plus a restricted project turn.
            let conn_id = Uuid::new_v4();
            let link_id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,expires_at) \
                 VALUES($1,$2,$3,$4,'slack','Slack',now()+interval '1 hour')",
            )
            .bind(conn_id)
            .bind(member)
            .bind(org)
            .bind(system)
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) \
                 VALUES($1,$2,'UMEMBER',$3,$4)",
            )
            .bind(link_id)
            .bind(install_id)
            .bind(member)
            .bind(conn_id)
            .execute(&pool)
            .await?;

            for (ev_id, thread_ts, proj, text, age_mins) in [
                ("ev-dm-recent", "3.1", platform, "How is egress proxy rollout going?", 2),
                ("ev-dm-stale", "3.0", billing, "Old invoice question", 25),
                ("ev-dm-secret", "3.2", restricted, "Secret incident details", 1),
            ] {
                let conv = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id) \
                     VALUES($1,$2,$3,$3,'conversation',true,$4)",
                )
                .bind(conv)
                .bind(org)
                .bind(proj)
                .bind(member)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,application_id) \
                     VALUES($1,$2,$3,$4,$5,'system-agent')",
                )
                .bind(conv)
                .bind(org)
                .bind(proj)
                .bind(member)
                .bind(format!("op-{ev_id}"))
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO chat_events(install_id,event_id,envelope,state) \
                     VALUES($1,$2,$3,'done')",
                )
                .bind(install_id)
                .bind(ev_id)
                .bind(json!({"event": {"type": "message", "channel": "D_FLAT", "channel_type": "im", "user": "UMEMBER", "ts": thread_ts, "text": text}}))
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO chat_asks(install_id,conversation_id,thread_id,link_id,invocation_id,last_event_id,state,updated_at) \
                     VALUES($1,'D_FLAT',$2,$3,$4,$5,'answered',now()-make_interval(mins=>$6))",
                )
                .bind(install_id)
                .bind(thread_ts)
                .bind(link_id)
                .bind(conv)
                .bind(ev_id)
                .bind(age_mins)
                .execute(&pool)
                .await?;
            }

            // Thread continuity check: existing ask thread `3.1` is pinned to `platform`.
            let ask_row = crate::chat::worker::tests::thread_ask_project(&pool, install_id, "D_FLAT", "3.1", "UMEMBER").await?;
            assert_eq!(ask_row, Some(platform), "existing thread stays pinned to its ask project");

            // Flat DM follow-up sees recent Platform turn, excludes stale Billing turn & restricted turn.
            let dm_prompt = Arc::new(std::sync::Mutex::new(String::new()));
            let dp = dm_prompt.clone();
            let outcome = resolve_for_message_with(
                &state,
                &install,
                member,
                org,
                &msg("D_FLAT", "3.9", false, true, "yes, check staging too"),
                "ev-dm-followup",
                move |prompt, _, _| {
                    *dp.lock().unwrap() = prompt;
                    // Candidates ordered by name: p0=Billing, p1=Platform, p2=System
                    async {
                        Ok(JevCallResult {
                            provider: "typesafe".into(),
                            model: "jev-1.14.0".into(),
                            decision: provider::Decision {
                                answers: choice_answers(
                                    &[("p0", 0.05), ("p1", 0.90), ("p2", 0.05)],
                                    0.10,
                                ),
                                ..provider::Decision::default()
                            },
                        })
                    }
                },
            )
            .await?;
            assert_eq!(
                outcome,
                RouteOutcome::Routed {
                    project_id: platform,
                    reason: RouteReason::JevConfident,
                }
            );
            {
                let prompt = dm_prompt.lock().unwrap();
                assert!(prompt.contains("How is egress proxy rollout going?"));
                assert!(!prompt.contains("Old invoice question"), "stale DM turn outside window excluded");
                assert!(!prompt.contains("Secret incident details"), "unreadable project turn excluded");
                assert!(!prompt.contains("Secret Security"), "restricted project never leaks in DM");
            }

            // 7. Low-confidence write -> 1-line clarification recorded in chat_decisions.
            let outcome = resolve_for_message_with(
                &state,
                &install,
                member,
                org,
                &msg("D_FLAT", "4.1", false, true, "open a thread to fix deploys"),
                "ev-write-tie",
                move |_, _, _| async {
                    Ok(JevCallResult {
                        provider: "typesafe".into(),
                        model: "jev-1.14.0".into(),
                        decision: provider::Decision {
                            answers: choice_answers(
                                &[("p0", 0.04), ("p1", 0.48), ("p2", 0.48)],
                                0.92,
                            ),
                            ..provider::Decision::default()
                        },
                    })
                },
            )
            .await?;
            assert_eq!(
                outcome,
                RouteOutcome::Clarify {
                    options: vec!["Platform".into(), "System".into()],
                    candidate_ids: vec![billing, platform, system],
                    reply: "Which project should this go in: **Platform** or **System**? Reply with the project name.".into(),
                }
            );
            let recorded_routing: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM chat_decisions WHERE install_id=$1 AND kind='project_routing'",
            )
            .bind(install_id)
            .fetch_one(&pool)
            .await?;
            assert!(
                recorded_routing >= 3,
                "project_routing decisions must be persisted in chat_decisions (found {recorded_routing})"
            );

            // 7b. Pending clarification follow-up:
            // (a) Channel thread reply with bare "System" (no @Hamster) is admitted by ingress::follows_up
            //     and resolves to System with the saved original ask text.
            save_clarification(
                &pool,
                install_id,
                "C_SHARED",
                "5.1",
                "UMEMBER",
                "open a thread to fix deploys",
                &[platform, system],
            )
            .await?;
            let bare_channel_reply = Message {
                user: "UMEMBER".into(),
                conversation: "C_SHARED".into(),
                thread: "5.1".into(),
                in_thread: true,
                text: "System".into(),
                direct: false,
                mention: false,
                mentions_other: false,
                files: Vec::new(),
            };
            assert!(
                crate::chat::ingress::follows_up(&pool, install_id, &bare_channel_reply).await?,
                "channel thread reply to pending clarification must be admitted without @mention"
            );
            let pending_chan = find_pending_clarification(
                &pool,
                install_id,
                "C_SHARED",
                "5.1",
                "UMEMBER",
                false,
            )
            .await?
            .expect("pending channel clarification found for speaker");
            let readable_chan = readable_candidates(
                &state,
                member,
                org,
                Some(&pending_chan.candidate_project_ids),
            )
            .await?;
            let (idx, updated) =
                match_clarification_reply(&bare_channel_reply.text, &readable_chan)
                    .expect("bare 'System' matches clarification candidate");
            assert_eq!(readable_chan[idx].id, system);
            assert_eq!(updated, None);
            assert_eq!(pending_chan.original_text, "open a thread to fix deploys");
            clear_clarification(&pool, install_id, "C_SHARED", "5.1").await?;
            assert!(
                !crate::chat::ingress::follows_up(&pool, install_id, &bare_channel_reply).await?,
                "cleared clarification no longer admits unmentioned channel replies"
            );

            // (b) Flat DM reply with bare "Platform" resolves to Platform with saved original ask.
            save_clarification(
                &pool,
                install_id,
                "D_FLAT",
                "6.1",
                "UMEMBER",
                "create a decision for egress allowlists",
                &[platform, system, restricted],
            )
            .await?;
            let pending_dm =
                find_pending_clarification(&pool, install_id, "D_FLAT", "6.2", "UMEMBER", true)
                    .await?
                    .expect("pending flat-DM clarification found");
            let readable_dm = readable_candidates(
                &state,
                member,
                org,
                Some(&pending_dm.candidate_project_ids),
            )
            .await?;
            // (c) Permission & hijack boundary: another user cannot read this clarification,
            //     and naming an unreadable project ("Secret Security") never matches.
            assert!(
                find_pending_clarification(&pool, install_id, "D_FLAT", "6.2", "UOTHER", true)
                    .await?
                    .is_none(),
                "another speaker cannot hijack a pending clarification"
            );
            assert_eq!(
                match_clarification_reply("Secret Security", &readable_dm),
                None,
                "unreadable project cannot be selected via clarification"
            );
            let (dm_idx, dm_updated) = match_clarification_reply("Platform", &readable_dm)
                .expect("bare 'Platform' matches flat-DM clarification");
            assert_eq!(readable_dm[dm_idx].id, platform);
            assert_eq!(dm_updated, None);
            assert_eq!(
                pending_dm.original_text,
                "create a decision for egress allowlists"
            );
            clear_clarification(&pool, install_id, "D_FLAT", "6.1").await?;

            // 8. Archived default_project_id + Jev failure -> graceful fallback to first readable non-archived project (Billing).
            sqlx::query("UPDATE projects SET archived_at = now() WHERE id = $1")
                .bind(system)
                .execute(&pool)
                .await?;
            let outcome = resolve_for_message_with(
                &state,
                &install,
                member,
                org,
                &msg("D_FLAT", "4.2", false, true, "status?"),
                "ev-archived-default",
                move |_, _, _| async {
                    Err(JevCallError {
                        provider: Some("typesafe".into()),
                        model: Some("jev-1.14.0".into()),
                        message: "timeout".into(),
                    })
                },
            )
            .await?;
            assert_eq!(
                outcome,
                RouteOutcome::Routed {
                    project_id: billing,
                    reason: RouteReason::FallbackFirst,
                }
            );

            // Verify multi_project_org reflects non-archived count.
            assert!(multi_project_org(&pool, org).await?);

            Ok(())
        })
        .await
    }
}
