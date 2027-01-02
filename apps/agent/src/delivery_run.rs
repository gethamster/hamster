//! `delivery_run`: one tool call that takes a thread's delivery from checkout to completion.
//!
//! A delivery is a fixed sequence: check out the repositories, give the coding session its
//! task, wait for it, run the checks it names, complete. None of those steps needs a model
//! to decide what comes next, but each one used to be a model call that carried the whole
//! conversation. Here the sequence runs in code, and the model is called for what does
//! need judgment: a question for a member, or a failure the sequence could not repair.
//!
//! Foundry, 12 November 2026, the model-driven sequence: a thread that cherry-picked one
//! prepared commit took 26 model calls and 823,000 input tokens, 18 of the calls shell
//! commands of the minion's own (other deliveries' scopes, the repository's documents, this
//! binary's help text). A thread that fixed a 57-line bug took 74 calls in its first run.
//!
//! The call is safe to repeat. Every step's operation ID derives from the call's
//! `operationId`, the coding supervisor and the validation runner replay by operation ID,
//! and [`Progress`] in `/sandbox/.coding/delivery.json` says how far a call got. A call that
//! reaches [`CALL_LIMIT`] while the session still works returns `running`; the same call
//! again continues the wait.
use crate::client::StudioClient;
use crate::coding::{Harness, Input as Session};
use crate::knowledge_files::Question;
use crate::validation::{Run, scope};
use anyhow::{Context, ensure};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// What a coding session reads to deliver: branches, publishing, checks, the outbox and the
/// report, then the agent kit's thread-writing rules, which local sessions follow too (the kit's
/// `references/thread-writing.md`, copied in by `build.rs`). Written beside the attempts, so a
/// task names it by path and no prompt repeats it.
pub const GUIDE: &str = concat!(
    include_str!("../delivery/session.md"),
    "\n",
    include_str!(concat!(env!("OUT_DIR"), "/thread-writing.md"))
);
const GUIDE_FILE: &str = "delivery.md";
const REPORT_FILE: &str = "report.json";
const PROGRESS_FILE: &str = "delivery.json";
const KNOWLEDGE: &str = "/sandbox/knowledge";
const REPOSITORIES: &str = "/sandbox/repos";
/// How long one call waits on the session before it returns `running`. Studio treats a
/// turn as hung after 45 minutes without progress (`team_work/stall.rs`). While the
/// session runs, only its progress counts there, not this call's return.
const CALL_LIMIT: Duration = Duration::from_secs(40 * 60);
// Each session wake drains the outbox. A five-minute wait can hide a working
// screenshot until the session has already finished.
const SESSION_WAIT_SECS: u64 = 15;
/// Times the session is asked to fix a failed check or a refused completion.
const FIX_ROUNDS: u32 = 2;
/// Times a session whose process stopped is asked to continue.
const PROCESS_RETRIES: u32 = 1;
/// Times a session that left no usable report is asked to write it.
const REPORT_RETRIES: u32 = 2;
/// Times a blocked session is asked to rewrite a question that shows the sandbox's insides.
const QUESTION_RETRIES: u32 = 1;
/// Times a session whose raised change conflicts with its base branch is asked to merge
/// the base, resolve the conflicts, re-validate and push before completing anyway.
const MERGE_RETRIES: u32 = 2;
/// Times a session whose raised change lacks the evidence its files need is asked to capture
/// it, before the delivery completes anyway (decision e2523454).
const EVIDENCE_RETRIES: u32 = 1;
/// Times a steer the session took is replayed when what followed it failed.
const REPLAY_RETRIES: u32 = 2;
const REPLAY_RETRY_DELAY: Duration = Duration::from_secs(10);
/// How long a new session waits for a subscription to reach this sandbox. Studio resumes
/// the thread as soon as the member's sign-in finishes; the owner publishes the new provider
/// references here a few seconds later (`sandbox_owner::providers::Refresh`).
const SUBSCRIPTION_SETTLE: Duration = Duration::from_secs(60);
const SUBSCRIPTION_POLL: Duration = Duration::from_secs(2);
/// How long a round waits for its sandbox to move to one that can run Docker, in seconds.
/// The move stops this agent with the sandbox; the agent in the new sandbox continues the
/// session. A move still pending after this did not happen and will not by waiting.
const DOCKER_MOVE_WAIT: i64 = 15 * 60;
const DOCKER_MOVE_POLL: Duration = Duration::from_secs(5);
/// What the thread is told when the session stops for a move to the Docker-capable sandbox.
const DOCKER_MOVING: &str =
    "Moving this sandbox to one that can run Docker; the work continues there.";
/// What the session is told when it continues in the sandbox that can run Docker. The
/// command was stopped and is not run again for it: it decides what to run.
const DOCKER_MOVED: &str = "Your sandbox moved to one that can run Docker, because a command                             asked for Docker. That command was stopped and was not run again.                             Your files and commits are as you left them. Run the command again                             if you still need it, continue the task, then write the report.";
/// A project with at most this many repositories has them all checked out unasked.
const AUTO_CHECKOUT: usize = 3;
/// What a session that replaces another is told about the one before it.
const EARLIER: &str = "An earlier coding session worked on this thread and stopped. Any commits \
                       and uncommitted changes it made are in the checkouts: look at them first \
                       with git status and git log, and keep what serves the scope.";
/// The longest summary `team.complete` accepts, in bytes: Studio's `team_work/completion.rs`
/// reads it with `text(args, "summary", 4000)`, and `text` (`team_work.rs`) measures `len()`.
const SUMMARY_BYTES: usize = 4000;
/// The longest title Studio accepts on completion (`completion.rs` `delivered`).
const TITLE_CHARS: usize = 120;
const UNATTACHED: &str = "\n\nScreenshots and media that were not attached to the thread (the files stay in the sandbox):";
/// Most screenshots a thread shows for one sandbox generation (Studio's indexes 0 to 7).
const SCREENSHOTS: usize = 8;
/// The largest screenshot Studio stores.
const SCREENSHOT_BYTES: u64 = 1024 * 1024;
/// The directory under `/sandbox/.coding` a session saves screenshots in.
const SCREENSHOT_DIR: &str = "screenshots";

/// Deliver this thread's accepted scope.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Input {
    /// Stable ID for this round of delivery. Call again with the same ID to continue a
    /// result of `running`, or after you resolved what a `failed` result named.
    pub operation_id: String,
    /// What was asked of this thread, word for word: the task it started with, or a
    /// member's follow-up. The coding session receives it as written. Omit it only when
    /// you continue the same round.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// repositoryId of each repository to check out: when a result of `chooseRepositories`
    /// asked for it, or to add a repository of the project the work also needs (it is checked
    /// out beside the thread's existing checkouts, with its Git credential). Never clone a
    /// project repository by hand: only a checkout has a credential.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repositories: Vec<String>,
    /// Set only when the request names a coding harness (`native` is the built-in coding
    /// session on the hosted model), or a member chose to retry the built-in session: then
    /// `native`. Otherwise the call uses the subscription the member has connected, or the
    /// built-in coding session when none is; a connected subscription also takes over from a
    /// built-in session that failed. A harness other than the one the thread's session runs
    /// on starts a new session on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<Harness>,
}

/// A repository of the thread's project.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Repository {
    pub repository_id: String,
    pub full_name: String,
    /// GitHub's own answer to whether the thread's starter can push to it. None when
    /// Studio has no answer: the repository is not on GitHub, or GitHub did not answer.
    #[serde(default)]
    pub push: Option<Push>,
    /// The directory of its checkout in this thread, once it is checked out.
    #[serde(default)]
    pub directory: Option<String>,
    /// The repository's source provider (`"our_git"` or `"github"`). Absent from older Studios.
    #[serde(default)]
    pub provider: Option<String>,
    /// The repository's configured base branch. Absent from older Studios.
    #[serde(default)]
    pub base_branch: Option<String>,
}

/// What a repository's `push` means, for each place the model reads it: the
/// `repositories_list` description and the `chooseRepositories` next step. A macro, so both
/// can join it into their text with `concat!`.
macro_rules! push_meaning {
    () => {
        "A GitHub repository's push is GitHub's answer to whether the member who started the \
         thread can push to it: write when they can, denied when they cannot, notLinked when \
         they have no GitHub account linked, notCovered when the repository is no longer in the \
         GitHub App's installation; there is no push when GitHub did not answer."
    };
}
pub(crate) use push_meaning;

/// What GitHub answered when Studio asked whether the thread's starter can push.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Push {
    Write,
    Denied,
    NotLinked,
    NotCovered,
    /// An answer this release does not know, which never stops the work.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Standing {
    Delivered,
    Blocked,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Delivered {
    path: String,
    branch: String,
    commit: String,
    #[serde(default)]
    pull_request: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawCheck {
    #[serde(default, alias = "path", alias = "cwd", alias = "dir")]
    directory: Option<PathBuf>,
    #[serde(alias = "command", alias = "cmd")]
    argv: Vec<String>,
}

#[derive(Debug, Clone)]
struct Check {
    directory: PathBuf,
    argv: Vec<String>,
}

/// A dependency the session could not fetch: pinned to `commit` of the repository at `url`.
#[derive(Debug, Clone, Deserialize)]
struct Dependency {
    #[serde(default)]
    url: String,
    commit: String,
}

/// A link the person opens to decide a blocked question.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct Link {
    label: String,
    url: String,
}

/// The most items `notChecked` carries, and the longest one.
const NOT_CHECKED: usize = 5;
const NOT_CHECKED_CHARS: usize = 300;
/// The longest description a raised change starts with: Studio keeps 1,000 characters, and the
/// rest is room for its line that the change was updated again.
const DESCRIPTION_CHARS: usize = 950;
/// The longest "Lessons applied" line a change description carries (about 40 short ids).
/// There is no count cap on lessons; this bounds the line's size only.
const APPLIED_CHARS: usize = 400;

/// A lesson's short id (the first 8 hex digits of its file id), as Studio counts a citation.
fn short_id(id: &str) -> Option<&str> {
    let id = id.trim();
    let short = id.get(..8)?;
    let valid = short.chars().all(|c| c.is_ascii_hexdigit())
        && (id.len() == 8 || uuid::Uuid::parse_str(id).is_ok());
    valid.then_some(short)
}

/// Actionable hint appended to report parse/check validation errors so a coding session can
/// repair `report.json` on the next turn without guessing field names.
const REPORT_SCHEMA_HINT: &str = " Each check needs `checks[].directory` (absolute checkout path) \
and `checks[].argv` (non-empty string array). Minimal valid report.json: \
{\"status\":\"delivered\",\"title\":\"<one line>\",\"summary\":\"<2-4 lines>\",\
\"repositories\":[{\"path\":\"/sandbox/repos/<repo>\",\"branch\":\"<branch>\",\"commit\":\"<full sha>\"}],\
\"checks\":[{\"directory\":\"/sandbox/repos/<repo>\",\"argv\":[\"<cmd>\",\"<arg>\"]}]}";

/// Raw JSON shape deserialized from `/sandbox/.coding/report.json` before normalizing `RawCheck`
/// entries into [`Check`].
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawReport {
    status: Standing,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    blocked: Option<String>,
    #[serde(default)]
    options: Vec<String>,
    #[serde(default)]
    context: Option<String>,
    #[serde(default)]
    links: Vec<Link>,
    #[serde(default)]
    not_checked: Vec<String>,
    #[serde(default)]
    dependency: Option<Dependency>,
    #[serde(default)]
    checkout: Option<String>,
    #[serde(default)]
    repositories: Vec<Delivered>,
    #[serde(default)]
    checks: Vec<RawCheck>,
    #[serde(default)]
    screenshots: Value,
    #[serde(default)]
    media: Value,
    #[serde(default)]
    preview: Value,
    #[serde(default)]
    lessons_applied: Vec<String>,
}

/// What the session wrote in `/sandbox/.coding/report.json`.
#[derive(Debug, Clone)]
pub(crate) struct Report {
    status: Standing,
    /// One line for the thread's status card. Optional: without it Studio shows the summary.
    title: Option<String>,
    summary: String,
    blocked: Option<String>,
    /// A blocked question's answers, background and links, in Chief's question shape. The
    /// delivery agent asks them as written.
    options: Vec<String>,
    context: Option<String>,
    links: Vec<Link>,
    /// What the session did not check, why, and how to finish it: one sentence each.
    not_checked: Vec<String>,
    /// Set by a blocked session when what it misses is a pinned Git dependency.
    dependency: Option<Dependency>,
    /// Set by a blocked session that needs a repository of the project it has no checkout
    /// of: its address or `owner/name`. A clone made by hand has no Git login.
    checkout: Option<String>,
    repositories: Vec<Delivered>,
    checks: Vec<Check>,
    /// Attached to the thread before completion, in this order. Kept as the session wrote it,
    /// so no screenshot problem rejects the report: `attach` names each one instead.
    screenshots: Value,
    /// Larger images and short videos, sent to the thread in parts after the screenshots
    /// (`media::attach`). Kept as written, like `screenshots`.
    media: Value,
    /// The app to open as the thread's preview, when the project asks for one. Kept as the
    /// session wrote it, so no preview problem rejects the report: [`preview`] names it.
    preview: Value,
    /// The file ids of the lessons to know that this work applied. The raised change names
    /// them on a "Lessons applied" line, which Studio counts as each lesson cited
    /// (`knowledge_files::lesson_uses`).
    lessons_applied: Vec<String>,
}

impl Report {
    /// The report in `text`, or what is wrong with it in words the session can act on.
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        let raw: RawReport = serde_json::from_str(text).map_err(|error| {
            format!("The report is not the JSON the guide describes: {error}.{REPORT_SCHEMA_HINT}")
        })?;
        let single_repo_dir = (raw.status == Standing::Delivered && raw.repositories.len() == 1)
            .then(|| PathBuf::from(raw.repositories[0].path.trim()))
            .filter(|path| path.is_absolute());
        let checks: Vec<Check> = raw
            .checks
            .into_iter()
            .map(|check| {
                let directory = check
                    .directory
                    .filter(|dir| {
                        dir.to_str()
                            .map_or(!dir.as_os_str().is_empty(), |s| !s.trim().is_empty())
                    })
                    .or_else(|| single_repo_dir.clone())
                    .unwrap_or_default();
                Check {
                    directory,
                    argv: check.argv,
                }
            })
            .collect();
        let report = Self {
            status: raw.status,
            title: raw.title,
            summary: raw.summary,
            blocked: raw.blocked,
            options: raw.options,
            context: raw.context,
            links: raw.links,
            not_checked: raw.not_checked,
            dependency: raw.dependency,
            checkout: raw.checkout,
            repositories: raw.repositories,
            checks,
            screenshots: raw.screenshots,
            media: raw.media,
            preview: raw.preview,
            lessons_applied: raw.lessons_applied,
        };
        if report.status == Standing::Blocked {
            return Ok(report);
        }
        if report.summary.trim().is_empty() {
            return Err("The report has no summary.".into());
        }
        if report.not_checked.len() > NOT_CHECKED
            || report
                .not_checked
                .iter()
                .any(|item| item.trim().is_empty() || item.chars().count() > NOT_CHECKED_CHARS)
        {
            return Err(format!(
                "notChecked lists at most {NOT_CHECKED} items, each one sentence of at most {NOT_CHECKED_CHARS} characters: what was not checked, why, and how to finish it."
            ));
        }
        if report
            .lessons_applied
            .iter()
            .any(|id| short_id(id).is_none())
        {
            return Err(
                "lessonsApplied names each lesson by the file id the task gives it.".into(),
            );
        }
        if report.checks.is_empty()
            || report
                .checks
                .iter()
                .any(|check| check.argv.is_empty() || !check.directory.is_absolute())
        {
            return Err(format!(
                "The report names no check System can run: each needs an absolute directory \
                 and the command as a list of arguments.{REPORT_SCHEMA_HINT}"
            ));
        }
        Ok(report)
    }
}

/// One intermediate capture, scoped to its checkout when a round raises several changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct WorkingImage {
    id: String,
    repository: Option<PathBuf>,
}

/// How far the current round got. Counters start again with a new `operationId`; the
/// attempt stays, because a thread has one primary coding session.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct Progress {
    operation_id: String,
    attempt_id: Option<String>,
    /// The harness of `attempt_id`. Absent in a file an earlier release wrote.
    harness: Option<Harness>,
    /// What the members asked of this thread, oldest first. Kept across rounds: a new session
    /// knows nothing of the one it replaces. Only in this sandbox: a new one starts empty.
    asked: Vec<String>,
    /// Turns this round gave the session.
    turns: u32,
    fix_rounds: u32,
    /// An enforced task cannot change its acceptance scope during a delivery round.
    enforced_scope: Option<String>,
    process_retries: u32,
    /// Checks that saw one sandbox memory stop this round, by checkout and argv.
    memory_checks: Vec<String>,
    report_retries: u32,
    /// Times this round asked the session to rewrite its question (`QUESTION_RETRIES`).
    question_retries: u32,
    /// Times this round asked the coding session to merge the base branch and resolve
    /// conflicts on a held submission before completing.
    merge_retries: u32,
    /// Times this round asked the coding session to capture the evidence Studio's check on
    /// its raised change found missing.
    evidence_retries: u32,
    /// Harnesses whose session could not run in this round.
    unusable: Vec<Harness>,
    /// Commits of pinned dependencies whose checkout the session was given in this round.
    dependencies: Vec<String>,
    /// Repositories a blocked session asked to have checked out in this round, as it named
    /// them: each is answered once.
    checkouts: Vec<String>,
    /// The turn whose screenshots were sent, and the lines for those that were not attached.
    /// A retry of the turn's completion composes the same summary from them, because
    /// Studio compares the summary when it replays `team.complete`.
    unattached: Option<(u32, Vec<String>)>,
    /// The newest message sequence System had for this thread when the round started.
    /// A later one arrived while the session worked and has not reached it.
    seen_sequence: Option<i64>,
    /// When the session's last comment went to the thread (Unix seconds). Kept across rounds:
    /// comments keep their distance whatever round sends them (`outbox::COMMENT_GAP`).
    last_comment: Option<i64>,
    /// One explicitly chosen milestone and one ready working image per round, across wakes.
    shared_milestone: bool,
    working_image: Option<WorkingImage>,
    /// What the thread is told once the work is complete: that its code was not sent for review.
    unsent: Option<String>,
    /// Outbox items returned since the session's last turn, for its next turn to rewrite.
    returned: Vec<String>,
    /// The screenshots this turn sent to the thread, by media id: the raised change's evidence.
    evidence: Vec<String>,
    /// When the session stopped for a move to the Docker-capable sandbox (Unix seconds),
    /// until it continues there. Kept across rounds, so the thread hears of a move once.
    docker_move_since: Option<i64>,
}

/// The newest message sequence in a `team.get` status, delivered or still queued.
fn newest_message(status: &Value) -> i64 {
    status["deliveries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|delivery| matches!(delivery["state"].as_str(), Some("delivered" | "queued")))
        .filter_map(|delivery| delivery["sequence"].as_i64())
        .max()
        .unwrap_or(0)
}

fn waiting_message(progress: &Progress, status: &Value) -> Option<Value> {
    if newest_message(status) > progress.seen_sequence.unwrap_or(0) {
        return Some(json!({"state":"messageWaiting",
            "next":"A member sent a message while the session worked, and the session has not seen it. The work is not complete. Read the message, then call delivery_run with a new operationId and the member's words as message."}));
    }
    None
}

impl Progress {
    fn for_round(self, operation_id: &str) -> Self {
        if self.operation_id == operation_id {
            return self;
        }
        Self {
            operation_id: operation_id.to_owned(),
            attempt_id: self.attempt_id,
            harness: self.harness,
            asked: self.asked,
            last_comment: self.last_comment,
            returned: self.returned,
            docker_move_since: self.docker_move_since,
            ..Self::default()
        }
    }
}

/// Everything the sequence does outside itself, so tests run it against a stand-in.
#[async_trait::async_trait]
pub(crate) trait Effects: Send + Sync {
    async fn status(&self) -> anyhow::Result<Value>;
    async fn repositories(&self) -> anyhow::Result<Vec<Repository>>;
    /// The repositories the team's decision model (Jev, through Studio and the model broker)
    /// says `work` changes. `Err` says why it did not decide; the agent then chooses.
    async fn decided_repositories(&self, work: &str) -> Result<Vec<String>, String>;
    /// Repository checkouts already in the sandbox.
    fn checkouts(&self) -> Vec<PathBuf>;
    async fn checkout(&self, repository_id: &str) -> anyhow::Result<PathBuf>;
    /// Whether the checkout has `commit` anywhere in its history.
    async fn has_commit(&self, checkout: &Path, commit: &str) -> bool;
    /// The commit `checkout` is at, and its branch unless it is detached.
    async fn head(&self, checkout: &Path) -> anyhow::Result<(String, Option<String>)>;
    /// The thread's own pushed branch, when it has work the base does not and `checkout` is
    /// somewhere else.
    async fn left_branch(&self, checkout: &Path) -> anyhow::Result<Option<String>>;
    /// Whether `base` of `checkout`'s remote already has everything the checkout is at.
    async fn already_merged(&self, checkout: &Path, base: Option<&str>) -> bool;
    /// The local application, when the thread works on one and has no repository.
    fn application(&self) -> Option<PathBuf>;
    /// Connected subscriptions and the available built-in session, in the order a
    /// new session prefers them.
    fn connected(&self) -> Vec<Harness>;
    async fn session(&self, input: Session) -> anyhow::Result<Value>;
    fn report(&self) -> Result<Report, String>;
    /// Removes the report, so the next turn's result is never an earlier turn's.
    fn clear_report(&self);
    /// The directory a session saves screenshots in; nothing outside it is attached.
    fn screenshots(&self) -> PathBuf;
    async fn validate(&self, run: Run) -> anyhow::Result<Value>;
    /// A validation retry can return a record from before the checkout moved.
    fn scope_current(&self, record: &Value) -> bool;
    /// Whether the passing runs are of the current revisions and every repository the work
    /// changed is published.
    async fn publishable(&self, runs: &[String]) -> anyhow::Result<()>;
    /// Sends one screenshot to the thread (`team.delivery_screenshot`).
    async fn attach(&self, arguments: Value) -> anyhow::Result<Value>;
    /// One `team.media` call: a step of an upload in parts.
    async fn media(&self, arguments: Value) -> anyhow::Result<Value> {
        let _ = arguments;
        anyhow::bail!("this sandbox sends no media")
    }
    /// Brings `/sandbox/media` to the thread's media now; returns the items that are new.
    async fn refresh_media(&self) -> anyhow::Result<Vec<crate::sandbox_media::NewItem>> {
        Ok(Vec::new())
    }
    /// Starts the app unless it already answers, then declares it (`team.preview`).
    async fn preview(&self, open: crate::preview::Open) -> anyhow::Result<Value>;
    async fn complete(&self, arguments: Value) -> anyhow::Result<Value>;
    /// Shows the thread's members where the delivery is. Never fails the delivery.
    async fn say(&self, progress: &str);
    /// The files in the session's outbox (`outbox`).
    fn outbox(&self) -> Vec<outbox::Item> {
        Vec::new()
    }
    /// Moves an outbox file into `folder` beside it, adding `reason` when it is returned.
    fn outbox_move(&self, name: &str, folder: &str, reason: Option<&str>) {
        let _ = (name, folder, reason);
    }
    /// The session's comment on the thread (`team.comment`).
    async fn comment(&self, arguments: Value) -> anyhow::Result<Value> {
        let _ = arguments;
        anyhow::bail!("this sandbox posts no comments")
    }
    /// Asks the member this thread works for (`team.question`); the caller names no respondent.
    async fn question(&self, arguments: Value) -> anyhow::Result<Value> {
        let _ = arguments;
        anyhow::bail!("this sandbox asks no questions")
    }
    /// The session's lesson or decision proposal, published with the thread (`team.knowledge`).
    async fn knowledge(&self, arguments: Value) -> anyhow::Result<Value> {
        let _ = arguments;
        anyhow::bail!("this sandbox publishes no knowledge")
    }
    /// Raises a repository's pushed head as the thread's change (`team.source.submit`).
    async fn submit(&self, arguments: Value) -> anyhow::Result<Value> {
        let _ = arguments;
        anyhow::bail!("this sandbox raises no change")
    }
    /// Fallback when Studio cannot open a GitHub pull request itself (`openUnsupported` or an
    /// older Studio returning 400): runs `gh pr create` post-check/post-evidence and returns the
    /// pull request URL.
    async fn open_github_pr(
        &self,
        checkout: &Path,
        base_branch: &str,
        title: &str,
        body: &str,
    ) -> anyhow::Result<String> {
        let _ = (checkout, base_branch, title, body);
        anyhow::bail!("this sandbox cannot run gh pr create")
    }
    /// Now, in Unix seconds.
    fn now(&self) -> i64 {
        chrono::Utc::now().timestamp()
    }
    fn load(&self) -> Progress;
    fn save(&self, progress: &Progress) -> anyhow::Result<()>;
}

/// What the sequence does after a turn of the session stopped.
enum Step {
    /// Give the session another turn with this message.
    Turn(String),
    /// Only announce an active contract repair after the session accepts this turn.
    Repair(String),
    /// The session's harness cannot run: start a session on this one.
    Replace(Harness),
    /// Return this result to the model.
    Done(Value),
    /// The sandbox is moving: look at the session again after a pause.
    Wait,
}

fn failed(what: impl Into<String>, next: &str) -> Value {
    json!({"state":"failed","what":what.into(),"next":next})
}

fn frozen_contract_path(
    configured: Option<&str>,
    environment: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    configured
        .filter(|value| !value.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            environment
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        })
}

fn named(harness: Harness) -> &'static str {
    match harness {
        Harness::Claude => "Claude",
        Harness::Codex => "Codex",
        Harness::Cursor => "Cursor",
        Harness::Native => "the built-in coding session",
    }
}

/// [`named`] at the start of a sentence.
fn sentence_start(harness: Harness) -> String {
    let name = named(harness);
    let mut characters = name.chars();
    characters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(characters).collect()
    })
}

/// What else the member can use: another subscription, or the built-in coding session.
fn also(harness: Harness) -> String {
    match harness {
        Harness::Native => "The built-in coding session is available.".into(),
        other => format!("The member also has {} connected.", named(other)),
    }
}

/// Whether delivery may start Cursor sessions, the switch Studio's offer follows too, and its
/// notice of a new subscription (`after_subscription`,
/// apps/studio/server/src/team_work/resume.rs). Claude and Codex come first in
/// [`Effects::connected`] in any case.
const CURSOR_ON: bool = system_identity::CURSOR_CODING;

/// The harness of a new session: the connected one the request names, or the first the member has
/// connected, the built-in coding session last (`connected` lists it last when Studio offers
/// it). `None` when none of those can start.
fn harness(connected: &[Harness], asked: Option<Harness>) -> Option<Harness> {
    asked
        .filter(|asked| connected.contains(asked))
        .or_else(|| connected.first().copied())
}

/// The result when no harness can start. A model that built-in coding cannot run on is said
/// by its session, which reads the team's choice when it starts.
fn no_harness() -> Value {
    failed(
        "The member has no coding subscription connected and the built-in coding session is not available, so no coding session can start.",
        "Ask the member with team_question and waitForAnswer true to connect a coding subscription in Settings → Personal → Inference, or ask the installation operator to enable built-in coding, then end the turn. The thread resumes when one is ready. Never simulate the work.",
    )
}

/// Asks the member to connect a coding subscription, marked (`asksFor`) so that Studio answers
/// it when one connects, and returns `stopped` with the step that is left. The model does not
/// ask this itself: only a marked question is answered by a sign-in. Its text is fixed and its
/// operation new each time, because Studio keeps one such question open on a thread. When
/// Studio refuses it, the model asks as before.
async fn ask_for_subscription<E: Effects>(effects: &E, mut stopped: Value) -> Value {
    let question = Question {
        operation_id: uuid::Uuid::new_v4().to_string(),
        respondent_id: String::new(),
        prompt: "Coding cannot continue on this thread. Can you connect a coding subscription?".into(),
        options: vec!["I connected one".into(), "Try again without one".into()],
        context: Some("Connect it, or connect it again, in Settings → Personal → Inference. The thread then continues by itself. Without one, ask the people who run this Hamster installation to check built-in coding first.".into()),
        links: Vec::new(),
        wait_for_answer: Some(true),
    };
    let asked = match question.studio_arguments() {
        Ok(mut arguments) => {
            arguments["asksFor"] = json!("coding_subscription");
            effects.question(arguments).await
        }
        Err(error) => Err(error),
    };
    match asked {
        Ok(_) => {
            stopped["next"] = json!(
                "Hamster has asked the member to connect a coding subscription in Settings → Personal → Inference. Do not ask this again with team_question. End the turn now: the thread resumes when a subscription connects or the member answers. Then call delivery_run with a new operationId. Never simulate the work or take over the session's work."
            );
        }
        Err(error) => {
            tracing::warn!(failure = %format!("{error:#}"), "The thread's agent asks for the subscription itself");
        }
    }
    stopped
}

/// A coding agent a status field names. Only the subscriptions in use can be chosen, so no
/// round waits for Cursor while it is off; a value this release does not know is ignored.
fn coding_agent(status: &Value, field: &str) -> Option<Harness> {
    serde_json::from_value(status[field].clone())
        .ok()
        .filter(|harness| *harness != Harness::Native)
        .filter(|harness| CURSOR_ON || *harness != Harness::Cursor)
}

/// Puts the member's preferred coding agent first when it is connected. The others keep
/// their order.
fn prefer(connected: &mut Vec<Harness>, preferred: Option<Harness>) {
    if let Some(preferred) = preferred.filter(|preferred| connected.contains(preferred)) {
        connected.retain(|harness| *harness != preferred);
        connected.insert(0, preferred);
    }
}

/// `harness`, after the sandbox has had time to receive a subscription the member just
/// connected. Staging, 16 November 2026: the member connected Claude, Studio resumed the
/// thread, and the round read the sandbox's references before the refresh wrote them.
/// When Studio says a subscription connected (`expected`), the built-in session waits too: it
/// starts only when the subscription does not arrive in time.
// ponytail: fixed wait; a refresh still failing after it ends gets the member's question,
// ask Studio for the pending provider revision if that proves too short.
async fn settled<E: Effects>(
    effects: &E,
    asked: Option<Harness>,
    preferred: Option<Harness>,
    expected: bool,
) -> Result<Harness, Value> {
    let deadline = tokio::time::Instant::now() + SUBSCRIPTION_SETTLE;
    loop {
        let mut connected = effects.connected();
        prefer(&mut connected, preferred);
        let subscribed = connected.iter().any(|harness| *harness != Harness::Native);
        let chosen = harness(&connected, asked);
        let waiting_for_subscription = expected
            && match asked.or(preferred) {
                Some(Harness::Native) => false,
                Some(wanted) => !connected.contains(&wanted),
                None => !subscribed,
            };
        let waiting = chosen.is_none() || waiting_for_subscription;
        if !waiting || tokio::time::Instant::now() >= deadline {
            return chosen.ok_or_else(no_harness);
        }
        tokio::time::sleep(SUBSCRIPTION_POLL).await;
    }
}

/// The harness that could replace the thread's session now, waiting for a subscription Studio
/// said connected (`expected`) and for nothing else.
async fn replacement<E: Effects>(
    effects: &E,
    asked: Option<Harness>,
    preferred: Option<Harness>,
    expected: bool,
) -> Option<Harness> {
    if expected {
        return settled(effects, asked, preferred, true).await.ok();
    }
    let mut connected = effects.connected();
    prefer(&mut connected, preferred);
    harness(&connected, asked)
}

/// Whether the thread's built-in session stopped with a failure. One that is running, idle
/// or interrupted with its sandbox did not fail, nor did one stopped for a Docker move.
async fn built_in_failed<E: Effects>(effects: &E, progress: &Progress) -> anyhow::Result<bool> {
    let (Some(attempt_id), Some(Harness::Native)) = (&progress.attempt_id, progress.harness) else {
        return Ok(false);
    };
    let session = effects
        .session(Session::Inspect {
            attempt_id: attempt_id.clone(),
            wait_seconds: None,
        })
        .await?;
    Ok(session["state"] == "failed" && session["dockerMove"].is_null())
}

/// The answer an older Studio writes when a member's subscription connects, with no
/// `answerOperation` (`team_work/resume.rs`).
const SUBSCRIPTION_CONNECTED: &str = "is now connected as this member's coding subscription.";
/// How long after Studio's answer a round still expects that subscription.
const SUBSCRIPTION_EXPECTED: Duration = Duration::from_secs(15 * 60);

/// Whether Studio recently resumed this thread because the member's coding subscription
/// connected: the newest answer is Studio's, by its `answerOperation`
/// (`subscription-connected:<questionId>`). An older Studio sends no `answerOperation` on
/// any question; then its answer text decides.
fn subscription_expected(status: &Value) -> bool {
    let questions = status["questions"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let marked = questions
        .iter()
        .any(|question| question["answerOperation"].is_string());
    let latest = questions
        .iter()
        .filter_map(|question| {
            let at = chrono::DateTime::parse_from_rfc3339(question["answeredAt"].as_str()?).ok()?;
            Some((at, question))
        })
        .max_by_key(|(at, _)| *at);
    latest.is_some_and(|(at, question)| {
        let studio = if marked {
            question["answerOperation"]
                .as_str()
                .is_some_and(|operation| operation.starts_with("subscription-connected:"))
        } else {
            question["answer"].as_str().is_some_and(|answer| {
                answer.starts_with("Studio: ") && answer.ends_with(SUBSCRIPTION_CONNECTED)
            })
        };
        studio
            && chrono::Utc::now()
                .signed_duration_since(at)
                .to_std()
                .unwrap_or_default()
                < SUBSCRIPTION_EXPECTED
    })
}

/// One line for each knowledge file the binding names, as a path in the sandbox's tree.
fn pins(entries: &Value) -> String {
    let one = |entry: &Value| {
        let title = entry["title"].as_str().unwrap_or("untitled");
        match entry["path"].as_str() {
            Some(path) => format!("- {title}: {KNOWLEDGE}/{path}"),
            None => format!("- {title}"),
        }
    };
    match entries {
        Value::Array(entries) if !entries.is_empty() => {
            entries.iter().map(one).collect::<Vec<_>>().join("\n")
        }
        Value::Object(_) => one(entries),
        _ => "- none".into(),
    }
}

/// Most characters of lesson text the task carries; the binding already bounds each one.
const LESSON_TEXT: usize = 6000;

/// Lessons to know, best match first: the strongest with their text, the rest (`full: false`)
/// as a title and a one-line hook. Older bindings have none, and the task then says nothing
/// about lessons.
fn lessons(entries: &Value) -> String {
    let mut budget = LESSON_TEXT;
    let lines: Vec<String> = entries
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| {
            let title = entry["title"].as_str().unwrap_or("Lesson");
            let place = entry["path"]
                .as_str()
                .map_or_else(String::new, |path| format!(" ({KNOWLEDGE}/{path})"));
            let id = entry["fileId"]
                .as_str()
                .map_or_else(String::new, |id| format!(" [file {id}]"));
            let text: String = entry["excerpt"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(budget)
                .collect();
            budget = budget.saturating_sub(text.chars().count());
            // Past the strongest few, Studio sends a lesson as its title and a one-line hook.
            if entry["full"] == false {
                return format!("- {title}{place}{id}: {}", text.trim());
            }
            format!(
                "- {title}{place}{id}:\n  {}",
                text.trim().replace('\n', "\n  ")
            )
        })
        .collect();
    if lines.is_empty() {
        return String::new();
    }
    format!(
        "Lessons to know (what earlier work learned that matches this scope, best match first; not decisions, but apply each where it fits; a lesson shown by one line is on disk at its path: read it when it fits; list the file id of each one you applied in the report's lessonsApplied):\n{}\n",
        lines.join("\n")
    )
}

/// The most the messages of a thread take in a task, in bytes. The session supervisor takes
/// a task of 32,000 (`coding::TASK_MAX_BYTES`).
const ASKED_BYTES: usize = 16_000;

/// What a new session is told that the members asked, as written and oldest first. When not
/// all fit, the newest message stays whole, then the first one, which is the request, then the
/// ones before the newest.
fn asked(messages: &[String]) -> Option<String> {
    let (first, later) = messages.split_first()?;
    let Some((newest, between)) = later.split_last() else {
        return Some(first.clone());
    };
    let mut room = ASKED_BYTES.saturating_sub(newest.len());
    let mut text = first[..first.floor_char_boundary(room)].to_owned();
    room -= text.len();
    if text.len() < first.len() {
        text.push_str("\n\n[The rest of this message is left out here.]");
    }
    let kept = between
        .iter()
        .rev()
        .take_while(|message| {
            let fits = message.len() <= room;
            room = room.saturating_sub(message.len());
            fits
        })
        .count();
    let left_out = between.len() - kept;
    if left_out > 0 {
        text.push_str(&format!("\n\n[Messages left out here: {left_out}]"));
    }
    for message in between[left_out..].iter().chain([newest]) {
        text.push_str(&format!("\n\nThen:\n{message}"));
    }
    Some(text)
}

/// The session's task. Composed here, never by a model: it names files and does not
/// restate them, except lessons, whose text it carries.
fn task(
    status: &Value,
    places: &[PathBuf],
    unpushable: Option<&str>,
    message: Option<&str>,
) -> String {
    task_with_media_root(
        status,
        places,
        unpushable,
        message,
        Path::new(crate::sandbox_media::ROOT),
    )
}

fn task_with_media_root(
    status: &Value,
    places: &[PathBuf],
    unpushable: Option<&str>,
    message: Option<&str>,
    media_root: &Path,
) -> String {
    let binding = &status["scopeBinding"];
    let thread = status["threadId"].as_str().unwrap_or("unknown");
    let places = places
        .iter()
        .map(|path| format!("- {}", path.display()))
        .collect::<Vec<_>>()
        .join("\n");
    let unpushable = unpushable.map_or_else(String::new, |line| format!("\n{line}"));
    let asked = message.map_or_else(String::new, |message| {
        format!("\n\nWhat was asked of this thread, as written:\n{message}")
    });
    let media = crate::sandbox_media::initial_note(media_root, status["threadId"].as_str())
        .map_or_else(String::new, |note| format!("\n\n{note}"));
    let preview = if previews_asked(status) {
        "\n\nThis project asks for a preview link: when the change has a web app, add \
         `preview` to the report as the guide says."
    } else {
        ""
    };
    format!(
        "You are the coding session in the delivery sandbox of System thread {thread}. Deliver its accepted \
         scope. First read {root}/{GUIDE_FILE}: it says how to branch, publish, check and \
         report, and System completes the thread from the report you write.\n\n\
         Scope (knowledge revision {revision}):\n{scope}\n\
         Decisions the scope requires:\n{decisions}\n\
         Methods to follow:\n{methods}\n{lessons}\n\
         The code:\n{places}{unpushable}{asked}{media}{preview}",
        root = crate::coding::sandbox_dirs().0.display(),
        revision = binding["revision"].as_str().unwrap_or("unknown"),
        scope = pins(&binding["scope"]),
        decisions = pins(&binding["decisions"]),
        methods = pins(&binding["method"]),
        lessons = lessons(&binding["lessons"]),
    )
}

/// Where the code is: the checkouts there are, or the ones made now, with the lines that
/// name those the starter cannot push to, and the checkouts this call added to ones that
/// already existed. `Err` is the result to return instead: one that asks the model which
/// repositories to check out, or one that stops before the work because the starter can push
/// to none of them. Checkouts that already exist, as in a follow-up thread, are checked at
/// the first turn of a round; later calls of the round only wait.
///
/// Foundry, 25 November 2026: a thread with oss-system checked out named oss-verdict in
/// `repositories`, and the call ignored it because a checkout existed. The coding session
/// then cloned it by hand without a credential and Our Git answered 403. A repository the
/// call names that is not checked out yet is now checked out beside the others.
async fn places<E: Effects>(
    effects: &E,
    input: &Input,
    first_turn: bool,
    work: &str,
) -> anyhow::Result<Result<(Vec<PathBuf>, Option<String>, Vec<PathBuf>), Value>> {
    let mut existing = effects.checkouts();
    if !existing.is_empty() {
        if !first_turn && input.repositories.is_empty() {
            return Ok(Ok((existing, None, Vec::new())));
        }
        // The same check stops work on existing checkouts the starter cannot push to; only a
        // list that fails skips it, and the work runs as before the check existed.
        let offered = match effects.repositories().await {
            Ok(offered) => offered,
            Err(error) if input.repositories.is_empty() => {
                tracing::warn!(error = %format!("{error:#}"), "the push check on existing checkouts was skipped: the repositories could not be listed");
                return Ok(Ok((existing, None, Vec::new())));
            }
            Err(error) => return Err(error),
        };
        let is_checked_out = |repository: &Repository| {
            let directory = repository.directory.as_deref().map(std::ffi::OsStr::new);
            directory.is_some_and(|directory| {
                existing
                    .iter()
                    .any(|path| path.file_name() == Some(directory))
            })
        };
        let checked_out: Vec<&Repository> = offered.iter().filter(|r| is_checked_out(r)).collect();
        let added: Vec<&Repository> = requested(&offered, &input.repositories)?
            .into_iter()
            .filter(|r| !is_checked_out(r))
            .collect();
        let checked: Vec<&Repository> = if first_turn {
            checked_out.iter().chain(&added).copied().collect()
        } else {
            added.clone()
        };
        let lines = match push_check(&checked) {
            Ok(lines) => lines,
            Err(stop) => return Ok(Err(stop)),
        };
        let mut new = Vec::with_capacity(added.len());
        for repository in added {
            match effects.checkout(&repository.repository_id).await {
                Ok(path) => new.push(path),
                Err(error) => {
                    return Ok(Err(checkout_blocked(
                        &repository.full_name,
                        &format!("{error:#}"),
                    )));
                }
            }
        }
        existing.extend(new.iter().cloned());
        return Ok(Ok((existing, lines, new)));
    }
    let offered = effects.repositories().await?;
    if offered.is_empty() {
        let application = effects
            .application()
            .context("This thread has no repository and no application source to work on")?;
        return Ok(Ok((vec![application], None, Vec::new())));
    }
    let chosen: Vec<&Repository> = if input.repositories.is_empty() {
        if offered.len() > AUTO_CHECKOUT {
            match decided(effects, &offered, work).await {
                Some(decided) => decided,
                None => {
                    return Ok(Err(json!({"state":"chooseRepositories",
                        "repositories": offered.iter().map(choice).collect::<Vec<_>>(),
                        "next":concat!("Call delivery_run again with the same operationId and message, and repositories set to the repositoryId of each repository this scope changes. ", push_meaning!())})));
                }
            }
        } else {
            offered.iter().collect()
        }
    } else {
        requested(&offered, &input.repositories)?
    };
    let lines = match push_check(&chosen) {
        Ok(lines) => lines,
        Err(stop) => return Ok(Err(stop)),
    };
    let mut paths = Vec::with_capacity(chosen.len());
    for repository in chosen {
        match effects.checkout(&repository.repository_id).await {
            Ok(path) => paths.push(path),
            Err(error) => {
                return Ok(Err(checkout_blocked(
                    &repository.full_name,
                    &format!("{error:#}"),
                )));
            }
        }
    }
    Ok(Ok((paths, lines, Vec::new())))
}

/// The repositories the team's decision model chose for `work`, in the project's order. `None`
/// leaves the choice to the delivery agent: the model did not decide, or named a repository
/// the thread cannot access. Each outcome is logged, so how often the agent still chooses can
/// be counted.
async fn decided<'a, E: Effects>(
    effects: &E,
    offered: &'a [Repository],
    work: &str,
) -> Option<Vec<&'a Repository>> {
    match effects.decided_repositories(work).await {
        Ok(ids) if !ids.is_empty() => match requested(offered, &ids) {
            Ok(chosen) => {
                tracing::info!(
                    judgment = "repository_choice",
                    by = "decisions",
                    chosen = chosen.len(),
                    offered = offered.len(),
                    "the decision model chose the repositories"
                );
                effects
                    .say(&format!(
                        "Working in {}, as the team's decision model chose for this scope.",
                        chosen
                            .iter()
                            .map(|repository| repository.full_name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ))
                    .await;
                Some(chosen)
            }
            Err(error) => {
                tracing::warn!(judgment = "repository_choice", by = "agent", error = %format!("{error:#}"), "the decision model named a repository this thread cannot access");
                None
            }
        },
        Ok(_) => None,
        Err(reason) => {
            tracing::info!(judgment = "repository_choice", by = "agent", %reason, offered = offered.len(), "the delivery agent chooses the repositories");
            None
        }
    }
}

/// What the decision model reads to choose repositories: the request as written and the
/// thread's accepted scope, read from the knowledge on disk like the verdict check reads it.
fn work_for_choice(status: &Value, message: Option<&str>) -> String {
    let scope = &status["scopeBinding"]["scope"];
    let text = scope["path"].as_str().and_then(|path| {
        let path = Path::new(path);
        let safe = !path.is_absolute()
            && path
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_)));
        safe.then(|| std::fs::read_to_string(Path::new(KNOWLEDGE).join(path)).ok())
            .flatten()
    });
    let mut work = String::new();
    if let Some(message) = message.filter(|message| !message.trim().is_empty()) {
        work.push_str(message.trim());
    }
    match (text, scope["title"].as_str()) {
        (Some(text), _) => work.push_str(&format!("\n\nAccepted scope:\n{}", text.trim())),
        (None, Some(title)) => work.push_str(&format!("\n\nAccepted scope: {title}")),
        (None, None) => {}
    }
    work.trim().to_owned()
}

/// The repositories of `offered` that `ids` names; an error names what the thread can access
/// when one of `ids` is not among them.
fn requested<'a>(offered: &'a [Repository], ids: &[String]) -> anyhow::Result<Vec<&'a Repository>> {
    let chosen: Vec<&Repository> = offered
        .iter()
        .filter(|repository| ids.contains(&repository.repository_id))
        .collect();
    ensure!(
        chosen.len() == ids.len(),
        "repositories names a repository this thread cannot access. It can access: {}",
        offered
            .iter()
            .map(|r| format!("{} ({})", r.full_name, r.repository_id))
            .collect::<Vec<_>>()
            .join(", ")
    );
    Ok(chosen)
}

/// A repository the model can choose, with the starter's push answer when there is one.
fn choice(repository: &Repository) -> Value {
    let mut entry =
        json!({"repositoryId":repository.repository_id,"fullName":repository.full_name});
    if let Some(push) = repository.push {
        entry["push"] = json!(push);
    }
    entry
}

/// Why GitHub answered that the thread's starter cannot push to `repository`; none when
/// they can or there is no answer.
fn cannot_push(repository: &Repository) -> Option<Push> {
    repository
        .push
        .filter(|push| matches!(push, Push::Denied | Push::NotLinked | Push::NotCovered))
}

/// The sentence that names the repositories the thread's starter cannot push to.
fn needs_write(names: &[&str]) -> String {
    format!(
        "The member who started this thread needs write access on GitHub to {}.",
        names.join(", ")
    )
}

/// The sentence that names the repositories the GitHub App's installation no longer includes.
fn not_covered(names: &[&str]) -> String {
    format!(
        "The GitHub App's installation no longer includes {}.",
        names.join(", ")
    )
}

/// What GitHub's push answers mean for the work on `chosen`. `Err` is the stop when the
/// starter can push to none of them: they lack write access or a linked account, or the
/// GitHub App's installation no longer includes the repository, which GitHub's own listing of
/// the installation says. `Ok` holds the task's lines naming each one they cannot push to,
/// with GitHub's reason; one they can push to, or one without an answer, runs the work.
fn push_check(chosen: &[&Repository]) -> Result<Option<String>, Value> {
    const NEXT_WRITE: &str = "Ask the member with team_question and waitForAnswer true to get \
        write access to each named repository from someone who administers it on GitHub, and to \
        answer once they have it, then end the turn. Never simulate the work.";
    const NEXT_LINK: &str = "Ask the member with team_question and waitForAnswer true to link \
        their GitHub account in Studio Settings, and to answer once it is linked, then end the \
        turn. Never simulate the work.";
    const NEXT_COVER: &str = "Ask the member with team_question and waitForAnswer true to have \
        an admin of this instance add each named repository to the GitHub App's installation on \
        GitHub, and to answer once it is added, then end the turn. Never simulate the work.";
    const NEXT_WRITE_AND_COVER: &str = "Ask the member with team_question and waitForAnswer true \
        to get write access to each repository named as needing it from someone who administers \
        it on GitHub, to have an admin of this instance add each repository the installation no \
        longer includes to the GitHub App's installation on GitHub, and to answer once both are \
        done, then end the turn. Never simulate the work.";
    let named = |reason: Push| -> Vec<&str> {
        chosen
            .iter()
            .filter(|repository| cannot_push(repository) == Some(reason))
            .map(|repository| repository.full_name.as_str())
            .collect()
    };
    let denied = named(Push::Denied);
    let unlinked = named(Push::NotLinked);
    let uncovered = named(Push::NotCovered);
    if !chosen.is_empty() && denied.len() + unlinked.len() + uncovered.len() == chosen.len() {
        return Err(match (denied.is_empty(), uncovered.is_empty()) {
            (true, true) => failed(
                "The member who started this thread has no GitHub account linked. Branches and \
                pull requests from threads they start use their GitHub account.",
                NEXT_LINK,
            ),
            (false, true) => failed(needs_write(&denied), NEXT_WRITE),
            (true, false) => failed(not_covered(&uncovered), NEXT_COVER),
            (false, false) => failed(
                format!("{} {}", needs_write(&denied), not_covered(&uncovered)),
                NEXT_WRITE_AND_COVER,
            ),
        });
    }
    let mut lines = Vec::new();
    if !denied.is_empty() {
        lines.push(needs_write(&denied));
    }
    if !unlinked.is_empty() {
        lines.push(format!(
            "The member who started this thread has no GitHub account linked to push to {}.",
            unlinked.join(", ")
        ));
    }
    if !uncovered.is_empty() {
        lines.push(not_covered(&uncovered));
    }
    Ok((!lines.is_empty()).then(|| lines.join("\n")))
}

/// Gives the session a turn: a steer of the thread's session, or a new session when there
/// is none or it cannot be steered (its process never established a native session).
///
/// A steer the session took is never replaced, because a new session would do the turn's
/// work again: any failure after the session took it is replayed under the same operation
/// ID. A replacing start the new session took saves the new attempt before it returns.
async fn turn<E: Effects>(
    effects: &E,
    input: &Input,
    harness: Harness,
    progress: &mut Progress,
    task: &str,
    message: Option<&str>,
) -> anyhow::Result<Value> {
    effects.clear_report();
    let number = progress.turns + 1;
    let round = &input.operation_id;
    let steered = match (progress.attempt_id.clone(), message) {
        (Some(attempt_id), Some(message)) => {
            let mut retries = 0;
            loop {
                let steer = Session::Steer {
                    operation_id: format!("{round}:turn:{number}"),
                    attempt_id: attempt_id.clone(),
                    message: message.to_owned(),
                    wait_seconds: Some(SESSION_WAIT_SECS),
                };
                match effects.session(steer).await {
                    Ok(result) => break Some(result),
                    // After one `Applied`, the session has the turn whatever a replay says.
                    Err(error) if retries > 0 || error.is::<crate::coding::Applied>() => {
                        if retries == REPLAY_RETRIES || !error.is::<crate::coding::Applied>() {
                            // The session has the turn: the same call again waits on it.
                            progress.turns = number;
                            effects.save(progress)?;
                            return Err(error);
                        }
                        retries += 1;
                        tracing::warn!(failure = %format!("{error:#}"), "The session took the steered turn but what followed failed; replaying it");
                        tokio::time::sleep(REPLAY_RETRY_DELAY).await;
                    }
                    Err(error) => {
                        tracing::warn!(failure = %format!("{error:#}"), "The coding session could not be steered; starting a new one");
                        break None;
                    }
                }
            }
        }
        _ => None,
    };
    let result = match steered {
        Some(result) => result,
        None => {
            // A new session gets the task, and what an earlier one was about to be told.
            let prompt = match message {
                Some(message) => format!("{task}\n\n{message}"),
                None => task.to_owned(),
            };
            let start = Session::Start {
                operation_id: format!("{round}:start:{number}"),
                harness,
                prompt,
                wait_seconds: Some(SESSION_WAIT_SECS),
            };
            match effects.session(start).await {
                Ok(result) => result,
                Err(error) => {
                    // The new session runs: the same call again waits on it, never on the
                    // session it replaced.
                    if let Some(applied) = error.downcast_ref::<crate::coding::Applied>() {
                        progress.attempt_id = Some(applied.attempt_id.clone());
                        progress.harness = Some(harness);
                        progress.turns = number;
                        effects.save(progress)?;
                    }
                    return Err(error);
                }
            }
        }
    };
    progress.attempt_id = result["attemptId"]
        .as_str()
        .map(str::to_owned)
        .or(progress.attempt_id.take());
    progress.harness = serde_json::from_value(result["harness"].clone())
        .ok()
        .or(progress.harness)
        .or(Some(harness));
    progress.turns = number;
    effects.save(progress)?;
    Ok(result)
}

/// Waits until the session's turn stops. `None` when `deadline` comes first. Each wake sends
/// what the session put in its outbox meanwhile.
async fn settle<E: Effects>(
    effects: &E,
    progress: &mut Progress,
    attempt_id: &str,
    latest: Option<Value>,
    deadline: tokio::time::Instant,
) -> anyhow::Result<Option<Value>> {
    let mut latest = latest;
    loop {
        if let Some(result) = latest.take()
            && result["state"] != "running"
        {
            return Ok(Some(result));
        }
        drain(effects, progress, false).await?;
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return Ok(None);
        }
        latest = Some(
            effects
                .session(Session::Inspect {
                    attempt_id: attempt_id.to_owned(),
                    wait_seconds: Some(left.as_secs().clamp(1, SESSION_WAIT_SECS)),
                })
                .await?,
        );
    }
}

/// Sends the outbox, keeping what it returned for the session's next turn.
async fn drain<E: Effects>(
    effects: &E,
    progress: &mut Progress,
    ending: bool,
) -> anyhow::Result<()> {
    let pass = outbox::send(effects, progress, ending).await?;
    progress.returned.extend(pass.returned);
    effects.save(progress)
}

/// The session's title as Studio's status card takes it (`team_work/completion.rs`
/// `delivered`): one line of at most [`TITLE_CHARS`] characters, or `None` without one.
/// Studio before level 8 of studio-agent-api ignores it.
fn card_title(report: &Report) -> Option<String> {
    let line = report.title.as_deref()?.lines().next()?.trim();
    match line.chars().count() {
        0 => None,
        n if n <= TITLE_CHARS => Some(line.to_owned()),
        _ => Some(format!(
            "{}…",
            line.chars()
                .take(TITLE_CHARS - 1)
                .collect::<String>()
                .trim_end()
        )),
    }
}

/// Where the work is, as fields for Studio's status card; the summary keeps the same lines
/// as text for a Studio that does not read them.
fn card_repositories(report: &Report) -> Vec<Value> {
    // Only values Studio's `delivered` accepts: one it refuses would refuse the completion.
    report
        .repositories
        .iter()
        .filter_map(|delivered| {
            let name = delivered.path.trim_end_matches('/').rsplit('/').next()?.trim();
            let branch = delivered.branch.trim();
            let commit = delivered.commit.trim();
            let one_line = |s: &str| !s.is_empty() && !s.contains(['\0', '\n']);
            let hex = (7..=64).contains(&commit.len()) && commit.bytes().all(|b| b.is_ascii_hexdigit());
            (one_line(name) && name.chars().count() <= 200 && one_line(branch)
                && branch.chars().count() <= 255 && hex)
                .then(|| {
                    let pull_request = delivered.pull_request.as_deref().map(str::trim).filter(|url| {
                        url.starts_with("https://") && one_line(url) && url.chars().count() <= 500
                    });
                    json!({"name": name, "branch": branch, "commit": commit, "pullRequest": pull_request})
                })
        })
        .collect()
}

/// The completion summary, which is also the thread's last status line: the session's words,
/// then the `unattached` screenshot lines, then each pull request. The repository, branch and
/// commit stay on the change and in the result, not in the status line (accepted decision "A
/// delivery sandbox reports on its thread first-hand"). Pull requests come last and are never
/// cut: Studio takes the last pull request URL in the summary as the thread's. The rest shares what [`SUMMARY_BYTES`] leaves:
/// the words give way to the unattached block, which shows as many lines as fit and how many
/// more there are; when the block does not fit, a count alone; when that does not fit either,
/// nothing. So the unattached screenshots never make a summary too long that fits without them,
/// and the minion's result lists them all (`unattachedScreenshots`).
fn summary(report: &Report, unattached: &[String]) -> String {
    let places = report
        .repositories
        .iter()
        .filter_map(|delivered| delivered.pull_request.as_deref())
        .map(|url| format!("\n- Pull request: {url}"))
        .collect::<String>();
    let places = if places.is_empty() {
        places
    } else {
        format!("\n{places}")
    };
    let more = |count: usize| format!("\n- and {count} more");
    let count = format!(
        "\n\nScreenshots not attached to the thread: {}.",
        unattached.len()
    );
    let lines = UNATTACHED.len() + more(unattached.len()).len();
    let room = SUMMARY_BYTES.saturating_sub(places.len());
    let reserve = match unattached.len() {
        0 => 0,
        _ if room >= lines => lines,
        _ if room >= count.len() => count.len(),
        _ => 0,
    };
    let mut summary = cut(report.summary.trim(), room - reserve).to_owned();
    if reserve == lines {
        summary.push_str(UNATTACHED);
        for (shown, line) in unattached.iter().enumerate() {
            let after = unattached.len() - shown - 1;
            let room = SUMMARY_BYTES
                .saturating_sub(summary.len() + places.len())
                .saturating_sub(if after > 0 { more(after).len() } else { 0 });
            if line.len() + 1 > room {
                summary.push_str(&more(after + 1));
                break;
            }
            summary.push('\n');
            summary.push_str(line);
        }
    } else if reserve > 0 {
        summary.push_str(&count);
    }
    summary.push_str(&places);
    summary
}

/// Whether the project asks for a preview link. Studio sends `previewLink` only where it
/// offers `team.preview`; a Studio of an earlier release sends nothing, which means no.
fn previews_asked(status: &Value) -> bool {
    status["previewLink"].as_bool() == Some(true)
}

/// Opens the report's `preview` entry as the thread's preview. `Err` says, for the member,
/// why there is none. One bounded wait for the app; no session turn and no retry.
async fn preview<E: Effects>(
    effects: &E,
    input: &Input,
    progress: &Progress,
    report: &Report,
) -> Result<Value, String> {
    if report.preview.is_null() {
        return Err("the coding session found no web app to show".into());
    }
    let entry: crate::preview::Restorable = serde_json::from_value(report.preview.clone())
        .map_err(|error| format!("the report's preview entry is not valid ({error})"))?;
    let open = crate::preview::Open {
        operation_id: format!("{}:preview:{}", input.operation_id, progress.turns),
        port: entry.port,
        name: entry.name,
        start: entry.start,
    };
    open.validate()
        .map_err(|error| format!("the report's preview entry is not valid ({error:#})"))?;
    effects
        .preview(open)
        .await
        .map_err(|error| format!("{error:#}"))
}

/// `text` cut to at most `bytes`, at a character boundary.
fn cut(text: &str, bytes: usize) -> &str {
    let mut end = bytes.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Sends the report's screenshots to the thread, in order, through the same path for every
/// repository: Studio's own Git has no pull request to carry them, and on GitHub Studio
/// adds the thread's screenshots to the pull request after completion. Returns one line
/// for each screenshot that was not attached, with its file and why. The operation IDs name
/// the turn, as the checks' do: Studio replays an ID it stored, so a retake in a later turn
/// of the round needs its own. The caption and side go to Studio as written: its
/// `team_work/screenshot.rs` `arguments` owns their rules, and its refusal is the reason.
async fn attach<E: Effects>(
    effects: &E,
    input: &Input,
    progress: &Progress,
    report: &Report,
    evidence: &mut Vec<String>,
) -> Vec<String> {
    use base64::Engine;
    let entries = match &report.screenshots {
        Value::Null => &[][..],
        Value::Array(entries) => entries.as_slice(),
        _ => {
            return vec![
                "- The report's screenshots are not a list, so none were attached.".into(),
            ];
        }
    };
    let mut unattached = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let path = entry["path"].as_str();
        let sent = async {
            ensure!(
                index < SCREENSHOTS,
                "the thread shows at most {SCREENSHOTS} screenshots"
            );
            ensure!(
                entry.is_object(),
                "it is not an object with a path and a caption"
            );
            let path = path.context("it names no file path")?;
            let png = png(&effects.screenshots(), Path::new(path))?;
            let mut arguments = json!({
                "operationId": format!(
                    "{}:screenshot:{}:{index}",
                    input.operation_id, progress.turns
                ),
                "index": index, "kind": "image", "caption": entry["caption"],
                "data": base64::engine::general_purpose::STANDARD.encode(png)});
            if !entry["side"].is_null() {
                arguments["side"] = entry["side"].clone();
            }
            effects.attach(arguments).await
        }
        .await;
        if let Ok(saved) = &sent
            && let Some(id) = saved["screenshot"]["id"].as_str()
        {
            evidence.push(id.to_owned());
        }
        if let Err(error) = sent {
            let name = path.map_or_else(|| format!("screenshot {}", index + 1), str::to_owned);
            unattached.push(single_slashes(&format!(
                "- {name}: {}",
                unattached_reason(&error)
            )));
        }
    }
    unattached
}

/// `line` with each run of slashes as one. Studio reads the thread's pull request from the
/// completion summary with `https://github\.com/…/pull/N` (`team_work/completion.rs`
/// `pull_requests`), which needs `//`; a path the session named means the same file with
/// single slashes, so no unattached line can pass for a pull request.
fn single_slashes(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    for c in line.chars() {
        if !(c == '/' && out.ends_with('/')) {
            out.push(c);
        }
    }
    out
}

/// Why a screenshot was not attached, in words for a member: Studio's own reason when Studio
/// refused it, without the text the client adds for a caller.
fn unattached_reason(error: &anyhow::Error) -> String {
    refused_because(error, "screenshots")
}

/// [`unattached_reason`] for `what` the session listed: screenshots or media.
fn refused_because(error: &anyhow::Error, what: &str) -> String {
    match error.downcast_ref::<crate::client::CapabilityError>() {
        // Studio refuses an operation it does not permit before it reads the arguments: a
        // Studio from before `team.delivery_screenshot` (or `team.media`) answers this way.
        Some(refused) if refused.status == reqwest::StatusCode::FORBIDDEN => {
            format!("this Studio version does not take {what} from delivery yet")
        }
        Some(refused) => refused.message.clone(),
        None => format!("{error:#}"),
    }
}

/// The PNG a session saved at `path`: a regular file, at most [`SCREENSHOT_BYTES`] long,
/// whose resolved path is inside `dir`. The final component is opened without following a
/// link and without waiting for a writer, and the read stops at the limit. The session owns
/// the sandbox, so this keeps a device or pipe from filling memory or holding the call; it is
/// not a boundary against the session.
fn png(dir: &Path, path: &Path) -> anyhow::Result<Vec<u8>> {
    file(dir, path, SCREENSHOT_BYTES)
}

/// A file a session saved at `path` under `dir`, at most `limit` bytes, read as [`png`] reads.
fn file(dir: &Path, path: &Path, limit: u64) -> anyhow::Result<Vec<u8>> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let resolved = path
        .canonicalize()
        .with_context(|| format!("could not read {}", path.display()))?;
    ensure!(
        dir.canonicalize()
            .is_ok_and(|dir| resolved.starts_with(dir)),
        "it is not in {}",
        dir.display()
    );
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&resolved)
        .with_context(|| format!("could not read {}", path.display()))?;
    let metadata = file.metadata()?;
    ensure!(metadata.is_file(), "it is not a regular file");
    ensure!(
        metadata.len() <= limit,
        "it is larger than {} MiB",
        limit >> 20
    );
    let mut png = Vec::with_capacity(metadata.len() as usize);
    file.take(limit + 1)
        .read_to_end(&mut png)
        .with_context(|| format!("could not read {}", path.display()))?;
    ensure!(
        png.len() as u64 <= limit,
        "it is larger than {} MiB",
        limit >> 20
    );
    Ok(png)
}

/// Asks the session to fix `problem`, or gives up after [`FIX_ROUNDS`]. `what` tells the
/// thread's members which kind of problem it is.
async fn fix<E: Effects>(
    effects: &E,
    progress: &mut Progress,
    what: &str,
    problem: String,
) -> Step {
    let step = fix_turn(progress, problem);
    if matches!(step, Step::Turn(_)) {
        effects
            .say(&format!(
                "{what}. The coding session is fixing it ({} of {FIX_ROUNDS}).",
                progress.fix_rounds
            ))
            .await;
    }
    step
}

fn fix_turn(progress: &mut Progress, problem: String) -> Step {
    if progress.fix_rounds >= FIX_ROUNDS {
        return Step::Done(failed(
            format!("The coding session did not fix this in {FIX_ROUNDS} rounds. {problem}"),
            "Record what fails with team_progress and end the turn. Do not take over the session's work.",
        ));
    }
    progress.fix_rounds += 1;
    Step::Turn(format!(
        "{problem}\nFix the cause, commit and push, and write the report again."
    ))
}

/// Runs the report's checks. `Ok` holds the passing runs; `Err` is the step to take.
async fn check<E: Effects>(
    effects: &E,
    input: &Input,
    progress: &mut Progress,
    report: &Report,
) -> anyhow::Result<Result<Vec<String>, Step>> {
    let mut runs = Vec::with_capacity(report.checks.len());
    for (index, check) in report.checks.iter().enumerate() {
        let operation_id = format!("{}:check:{}:{index}", input.operation_id, progress.turns);
        let command = check.argv.join(" ");
        let ran = effects
            .validate(Run {
                operation_id: operation_id.clone(),
                command: check.argv.clone(),
                directory: Some(check.directory.clone()),
                frozen_contract_path: None,
            })
            .await;
        let result = match ran {
            Ok(result) => result,
            // Studio not taking the record is not the session's to fix.
            Err(error) if error.is::<crate::client::CapabilityError>() => return Err(error),
            // The runner refused the check as the report wrote it (a directory that is
            // not a checkout, an empty command): the session wrote it, so it rewrites it.
            Err(error) => {
                let problem = format!(
                    "System could not run the check `{command}` in {}: {error:#}. A check's \
                     directory is a repository's checkout path itself, never a directory \
                     inside it; put the subdirectory in the command.",
                    check.directory.display()
                );
                return Ok(Err(fix(
                    effects,
                    progress,
                    "A check could not run",
                    problem,
                )
                .await));
            }
        };
        if let Some(reason) = result["environment"]["memoryStop"].as_str() {
            // The counter covers the whole sandbox, and job limits can change
            // without changing argv. Only a second observed stop rules out a retry.
            let key = format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&(&check.directory, &check.argv))?)
            );
            if progress.memory_checks.contains(&key) {
                return Ok(Err(Step::Done(failed(
                    format!(
                        "The sandbox ran out of memory twice during check {}. The check remains unverified.",
                        index + 1
                    ),
                    "Do not repeat this command. Report the unverified check and ask how to proceed.",
                ))));
            }
            progress.memory_checks.push(key);
            let mut problem = format!("Check {} could not be verified. {reason}", index + 1);
            if progress.fix_rounds < FIX_ROUNDS {
                problem.push_str(
                    " You can retry this check once after reducing memory use. A second memory stop during the same check ends this delivery.",
                );
            }
            return Ok(Err(fix(
                effects,
                progress,
                "The sandbox ran out of memory during a check",
                problem,
            )
            .await));
        }
        if result["passed"] == true {
            runs.push(operation_id);
            continue;
        }
        if let Some(tool) = result["missingToolchain"].as_str() {
            return Ok(Err(Step::Done(failed(
                format!(
                    "`{tool}` is not installed in this thread's environment, so `{command}` did not run and nothing was validated."
                ),
                "Record the missing tool and its repository with team_progress, ask with team_question, and do not complete.",
            ))));
        }
        let outcome = result["exitCode"].as_i64().map_or_else(
            || "failed without an exit code".to_owned(),
            |code| format!("exited with code {code}"),
        );
        let problem = format!(
            "Check {} in your report {outcome}. Rerun the same check to reproduce the failure.",
            index + 1
        );
        return Ok(Err(fix(effects, progress, "A check failed", problem).await));
    }
    Ok(Ok(runs))
}

/// A session whose process stopped again cannot run on its harness in this round. The
/// next connected harness takes over, unless the request named this one.
///
/// Foundry, 12 November 2026: a member's Codex session lost its connection on every turn
/// ("websocket closed by server before response.completed"). The thread reported the same
/// failure six times and asked for help twice; nothing tried another harness.
async fn unusable<E: Effects>(
    effects: &E,
    input: &Input,
    progress: &mut Progress,
    why: &str,
) -> Step {
    let stopped = progress.harness;
    if let Some(stopped) = stopped
        && !progress.unusable.contains(&stopped)
    {
        progress.unusable.push(stopped);
    }
    let others: Vec<Harness> = effects
        .connected()
        .into_iter()
        .filter(|harness| !progress.unusable.contains(harness))
        .collect();
    let native = stopped == Some(Harness::Native);
    let stopped = stopped.map_or_else(|| "The coding session".to_owned(), sentence_start);
    if others.is_empty() || (native && input.harness.is_some()) {
        tell_stopped(effects, input, progress, &stopped, why).await;
    }
    match others.first() {
        Some(next) if input.harness.is_none() => {
            effects
                .say(&format!(
                    "{stopped} could not run: {}. Starting {} instead.",
                    why.trim_end_matches('.'),
                    named(*next)
                ))
                .await;
            Step::Replace(*next)
        }
        Some(other) => Step::Done(failed(
            format!(
                "{stopped} stopped again without finishing: {why} {}",
                also(*other)
            ),
            "Record this with team_progress and ask the member with team_question whether to use the other harness. If they agree, call delivery_run with a new operationId and harness set to it. Do not take over the session's work.",
        )),
        None if native => {
            let stopped = failed(
                format!("{stopped} stopped again without finishing: {why}"),
                "Record this with team_progress, tell the member with team_question why it stopped, as the reason above says it, and that they can connect a coding subscription in Settings → Personal → Inference. Offer another try only when that reason says to try again, start the work again or start a new round. Then end the turn. Do not take over the session's work.",
            );
            Step::Done(ask_for_subscription(effects, stopped).await)
        }
        // Its own server ends a turn while the member's connection works: no reason to ask for
        // a subscription.
        None if progress.harness == Some(Harness::Cursor) => Step::Done(failed(
            format!("{stopped} stopped again without finishing: {why}"),
            "Record this with team_progress, tell the member with team_question why Cursor stopped, as the reason above says it, and offer another try. Name Settings → Personal → Inference only when that reason is about the sign-in or the subscription. Then end the turn. Do not take over the session's work.",
        )),
        None => {
            let stopped = failed(
                format!("{stopped} stopped again without finishing: {why}"),
                "The session cannot reach or use the member's subscription. Record this with team_progress, tell the member with team_question that their coding subscription may need to be connected again in Settings → Personal → Inference, and end the turn. Do not take over the session's work.",
            );
            Step::Done(ask_for_subscription(effects, stopped).await)
        }
    }
}

/// Puts why coding stopped, and what to do, on the thread. The sentence is Studio's or the
/// session's own, so it reaches people whatever the thread's agent then writes.
///
/// Chow, 23 December 2026: with the Default model's provider disconnected, the agent gave the fix
/// only in its closing text, which the thread page does not show.
async fn tell_stopped<E: Effects>(
    effects: &E,
    input: &Input,
    progress: &mut Progress,
    stopped: &str,
    why: &str,
) {
    let body = format!("{stopped} stopped: {why}");
    let operation = format!("{}:stopped", input.operation_id);
    tell(effects, progress, operation, &body).await;
}

/// Puts `body` on the thread as a comment, once for `operation`. A Studio that takes none gets
/// it as the status line.
async fn tell<E: Effects>(effects: &E, progress: &mut Progress, operation: String, body: &str) {
    let body: String = body.chars().take(outbox::COMMENT_CHARS).collect();
    let sent = effects
        .comment(json!({"operationId": operation, "body": body}))
        .await;
    match sent {
        Ok(_) => progress.last_comment = Some(effects.now()),
        Err(error) => {
            tracing::info!(failure = %format!("{error:#}"), operation, "A comment went to the status line");
            effects.say(&body).await;
        }
    }
}

/// Says on the finished thread that its code was not sent for review: the thread's page shows
/// neither the summary nor the delivery agent's words. After the completion, because a try
/// before it can still send the code. True when Studio did not take it: it stays saved then,
/// and the next call posts it. Studio keeps one comment for an operation, so never a second.
async fn tell_unsent<E: Effects>(effects: &E, progress: &mut Progress) -> anyhow::Result<bool> {
    let Some(unsent) = &progress.unsent else {
        return Ok(false);
    };
    let operation = format!("{}:unsent", progress.operation_id);
    let sent = effects
        .comment(json!({"operationId": operation, "body": unsent}))
        .await;
    if let Err(error) = sent {
        let refused = error
            .downcast_ref::<crate::client::CapabilityError>()
            .is_some_and(|refused| {
                refused.status.is_client_error()
                    && !matches!(refused.status.as_u16(), 401 | 408 | 429)
            });
        tracing::warn!(failure = %format!("{error:#}"), refused, "The thread was not told that its code was not sent for review");
        // A refusal, as on a closed thread, stays one. Anything else can pass.
        if !refused {
            return Ok(true);
        }
    } else {
        progress.last_comment = Some(effects.now());
    }
    progress.unsent = None;
    effects.save(progress)?;
    Ok(false)
}

/// Ends the thread's session so another can start: one primary session runs at a time.
async fn retire<E: Effects>(effects: &E, input: &Input, progress: &mut Progress) {
    if let Some(attempt_id) = progress.attempt_id.take() {
        let cancelled = effects
            .session(Session::Cancel {
                operation_id: format!("{}:retire:{}", input.operation_id, progress.turns + 1),
                attempt_id,
            })
            .await;
        if let Err(error) = cancelled {
            tracing::warn!(failure = %format!("{error:#}"), "The earlier coding session was not cancelled");
        }
    }
    progress.harness = None;
    progress.process_retries = 0;
    progress.report_retries = 0;
}

/// Whether a repository's name suggests it is the one at `url`: `oss-adam` for
/// `https://github.com/gethamster/adam.git`. It only orders the search.
fn alike(full_name: &str, url: &str) -> bool {
    let name = |text: &str| {
        let text = text.trim_end_matches('/').trim_end_matches(".git");
        text.rsplit('/').next().unwrap_or(text).to_ascii_lowercase()
    };
    let (ours, theirs) = (name(full_name), name(url));
    ours.contains(&theirs) || theirs.contains(&ours)
}

/// The checkout that has `commit`: one the thread has, or the first repository of the
/// project that has it once checked out. A repository is checked out to look, because
/// Source cannot say which repository has a commit and the checkout is what the session
/// needs. One that does not have the commit stays; nothing publishes an untouched checkout.
/// `Err` says which repository could not be looked in, when none that could has the commit.
async fn holder<E: Effects>(
    effects: &E,
    wanted: &Dependency,
    commit: &str,
) -> Result<Option<PathBuf>, String> {
    let existing = effects.checkouts();
    for path in &existing {
        if effects.has_commit(path, commit).await {
            return Ok(Some(path.clone()));
        }
    }
    let mut offered = effects
        .repositories()
        .await
        .map_err(|error| format!("The project's repositories could not be listed: {error:#}"))?;
    if offered.is_empty() {
        return Ok(None);
    }
    let mut unread = None;
    effects
        .say("The coding session needs a repository the code depends on. Looking for it in the project.")
        .await;
    // Stable, so repositories whose name gives no hint keep the project's order.
    offered.sort_by_key(|repository| !alike(&repository.full_name, &wanted.url));
    for repository in offered {
        let path = match effects.checkout(&repository.repository_id).await {
            Ok(path) => path,
            Err(error) => {
                unread.get_or_insert(format!(
                    "{} could not be checked out: {error:#}",
                    repository.full_name
                ));
                continue;
            }
        };
        if !existing.contains(&path) && effects.has_commit(&path, commit).await {
            effects
                .say(&format!(
                    "Checked out {}, which the code depends on. The coding session continues.",
                    repository.full_name
                ))
                .await;
            return Ok(Some(path));
        }
    }
    unread.map_or(Ok(None), Err)
}

/// Gives a session that is blocked on a pinned Git dependency the checkout that has the
/// pinned commit, or, when no repository of the project has it, tells the session once to
/// continue without it. `None` leaves the question to a member: the report names no
/// dependency, or the session was already given the checkout or told to continue.
///
/// Foundry, 12 November 2026: thread b5f36880 could not build `apps/agent`, which pins
/// `https://github.com/gethamster/adam.git`. The project has that repository as `oss-adam`,
/// one of ten, and the thread had checked out only the one its scope changes. The session
/// reported blocked and a member was asked for access nobody could give.
async fn dependency<E: Effects>(
    effects: &E,
    progress: &mut Progress,
    report: &Report,
) -> Option<Step> {
    let wanted = report.dependency.as_ref()?;
    let commit = wanted.commit.trim();
    // Git reads the commit as an argument: only an object name is passed on.
    let named = (7..=64).contains(&commit.len()) && commit.bytes().all(|b| b.is_ascii_hexdigit());
    if !named || progress.dependencies.iter().any(|given| given == commit) {
        return None;
    }
    let path = match holder(effects, wanted, commit).await {
        Ok(Some(path)) => path,
        // A hosted team, 17 November 2026: a GitHub dependency no project repository had made
        // the thread ask the member and wait, though what was installed built and checked
        // the change.
        Ok(None) => {
            progress.dependencies.push(commit.to_owned());
            return Some(Step::Turn(format!(
                "No repository of the project has commit {commit}, so that dependency \
                 cannot be installed here. Continue without it as \
                 /sandbox/.coding/{GUIDE_FILE} says: use what installed, build and run the \
                 checks you can, and name the dependency and each check it stopped in the \
                 summary. Report blocked only if the change cannot be built or checked \
                 without it. Then write the report."
            )));
        }
        // A checkout that cannot be reached will not be reached by looking again: ask.
        Err(unread) => {
            return Some(Step::Done(checkout_blocked(
                &format!("The repository with commit {commit}, which the code depends on"),
                &unread,
            )));
        }
    };
    progress.dependencies.push(commit.to_owned());
    let url = match wanted.url.trim() {
        "" => "the dependency's URL, as the lockfile has it",
        url => url,
    };
    Some(Step::Turn(format!(
        "The project has the repository with commit {commit}: it is checked out at {path}. \
         Point Git at it as /sandbox/.coding/{GUIDE_FILE} says \
         (`git config --global url.\"{path}\".insteadOf \"{url}\"`), install again and \
         continue the task. Do not change that checkout. Then write the report.",
        path = path.display()
    )))
}

/// Whether the session named this repository: its `owner/name`, or an address whose
/// path ends with it (`https://host/git/owner/name.git`, `git@host:owner/name`).
fn names_repository(full_name: &str, named: &str) -> bool {
    let named = named.trim().trim_end_matches('/');
    let named = named.strip_suffix(".git").unwrap_or(named);
    let full_name = full_name.to_ascii_lowercase();
    let named = named.to_ascii_lowercase();
    named == full_name
        || named
            .strip_suffix(&full_name)
            .is_some_and(|rest| rest.ends_with('/') || rest.ends_with(':'))
}

/// Checks out the project repository a blocked session named in `checkout`, or tells it
/// once to continue without it when the project has no such repository. `None` leaves the
/// question to a member: the report names none, or this one was already answered.
///
/// Foundry, 29 November 2026: thread e39655f4 cloned oss-openshell-kata from Our Git by
/// hand. Only a checkout carries a repository's Git login, so Git stopped with "could not
/// read Username", and the session reported that Docker sandboxes miss Git credentials.
async fn requested_checkout<E: Effects>(
    effects: &E,
    progress: &mut Progress,
    report: &Report,
) -> Option<Step> {
    let named = report.checkout.as_deref().map(str::trim)?;
    if named.is_empty()
        || named.len() > 512
        || progress.checkouts.iter().any(|given| given == named)
    {
        return None;
    }
    let offered = match effects.repositories().await {
        Ok(offered) => offered,
        Err(error) => {
            return Some(Step::Done(checkout_blocked(
                named,
                &format!("The project's repositories could not be listed: {error:#}"),
            )));
        }
    };
    progress.checkouts.push(named.to_owned());
    let Some(repository) = offered
        .iter()
        .find(|repository| names_repository(&repository.full_name, named))
    else {
        return Some(Step::Turn(format!(
            "The project has no repository {named}, so it cannot be checked out here. \
             Continue without it: do what the task needs with the checkouts under \
             /sandbox/repos, and name each check it stopped in notChecked. Then write the report."
        )));
    };
    let path = match effects.checkout(&repository.repository_id).await {
        Ok(path) => path,
        Err(error) => {
            return Some(Step::Done(checkout_blocked(
                &repository.full_name,
                &format!("{error:#}"),
            )));
        }
    };
    effects
        .say(&format!(
            "Checked out {}, which the work also needs. The coding session continues.",
            repository.full_name
        ))
        .await;
    Some(Step::Turn(format!(
        "{} is checked out at {}, with its Git login. Use that checkout; a clone made by hand \
         has no login. Continue the task. Then write the report.",
        repository.full_name,
        path.display()
    )))
}

/// The turn that asks a blocked session to rewrite its question when the question shows the
/// sandbox's insides. Foundry, 17 December 2026: thread 76462f95 asked its owner "Which
/// original Slack conversation and second linked member should be used…", with "The restored
/// checkouts are clean, but /sandbox/.coding/restore.json is missing" as its background. The
/// conversation was the thread's own origin, and the path meant nothing to him. A question
/// still unreadable after the rewrite is asked without what names the sandbox, never with it.
fn unreadable_question(progress: &mut Progress, report: &mut Report) -> Option<Step> {
    let line = report.blocked.as_deref().unwrap_or(&report.summary);
    let why = std::iter::once(line)
        .chain(report.options.iter().map(String::as_str))
        .chain(report.context.as_deref())
        .find_map(outbox::internal)?;
    if progress.question_retries < QUESTION_RETRIES {
        progress.question_retries += 1;
        tracing::info!(
            reason = why,
            retry = progress.question_retries,
            "a blocked question named the sandbox's insides; the session writes it again"
        );
        return Some(Step::Turn(format!(
            "Your question was not sent: {why}. People read it in Hamster and Slack and cannot \
             open this sandbox. Write `blocked`, `options` and `context` again in plain words \
             about the work: no paths in the sandbox, ids or details of this sandbox (its files, \
             checkouts or recovery). Do not ask for what the thread already has: its request, \
             the conversation it started from, its scope and earlier answers are in your task. \
             A real person's conversation, account or data needed only to check the work live is \
             not a question either: make test data of your own, check with it, and name what \
             you could not check in notChecked. Then write the report again."
        )));
    }
    tracing::warn!(
        reason = why,
        "a rewritten blocked question still named the sandbox's insides; it is asked without them"
    );
    plain_question(report);
    None
}

/// The line asked instead of one that still names the sandbox's insides after its rewrite.
const PLAIN_QUESTION: &str =
    "The delivery cannot go on without a decision. How should it continue?";
/// Answers offered when fewer than two of the session's own are plain.
const PLAIN_OPTIONS: [&str; 2] = ["Continue with what can be done", "Stop this thread"];

/// Keeps only what a person can read: a line, answers and background that name no path in
/// the sandbox and no id. A line that does is replaced with a plain one, such answers are
/// dropped (two plain ones stand in when fewer than two remain), and such background goes.
fn plain_question(report: &mut Report) {
    let line = report.blocked.as_deref().unwrap_or(&report.summary);
    if outbox::internal(line).is_some() {
        report.blocked = Some(PLAIN_QUESTION.to_owned());
    }
    let had_options = !report.options.is_empty();
    report
        .options
        .retain(|option| outbox::internal(option).is_none());
    if had_options && report.options.len() < 2 {
        report.options = PLAIN_OPTIONS.map(str::to_owned).to_vec();
    }
    if report
        .context
        .as_deref()
        .is_some_and(|context| outbox::internal(context).is_some())
    {
        report.context = None;
    }
}

/// A blocked session's question for a member, in Chief's question shape: the line, its
/// answers, background and links, as the session wrote them.
fn blocked(report: Report) -> Value {
    let prompt = report.blocked.unwrap_or(report.summary);
    let shaped = !report.options.is_empty();
    let question = if shaped {
        "as written with its options, context and links"
    } else {
        "in one line with two to four short options"
    };
    let mut result = json!({"state":"blocked", "question": prompt.trim(),
        "next": format!("For a missing decision, access or approval, ask a permitted respondent with team_question and waitForAnswer true, {question}. End the turn and resume with their answer. Only if the member already answered this exact choice, call delivery_run now with a new operationId and their exact answer as message. An instruction to finish resolves whether to continue, never a new design choice. Stop and report a repeated block without progress with team_progress.")
    });
    if shaped {
        result["options"] = json!(report.options);
    }
    if let Some(context) = report.context.filter(|c| !c.trim().is_empty()) {
        result["context"] = json!(context);
    }
    if !report.links.is_empty() {
        result["links"] = json!(report.links);
    }
    result
}

/// The blocked result for a repository checkout that failed: the thread asks its owner
/// instead of staying marked running with no session. Foundry, 28 November 2026: the sandbox
/// egress proxy refused Our Git's host for a recovered sandbox, the checkout error left the
/// tool call as a plain failure, and the thread showed running with no session and no question.
///
/// Each cause Git shows (a time limit, no base branch, not found or no access, a refused or
/// unreachable host) gets its own question and fix; continuing without the repository is
/// offered first.
fn checkout_blocked(what: &str, error: &str) -> Value {
    let cause =
        checkout_failure::Cause::of(error, checkout_failure::egress_proxy_host().as_deref());
    let fix = cause.fix();
    let mut context = format!("{what} could not be checked out in this sandbox: {error}");
    context.truncate(context.floor_char_boundary(600 - fix.len() - 2));
    // Git's own text often has no closing stop; the fix is a new sentence.
    let context = context.trim_end();
    let stop = if context.ends_with(['.', '!', '?']) {
        ""
    } else {
        "."
    };
    let context = format!("{context}{stop} {fix}");
    let report = json!({"status":"blocked",
        "blocked":cause.question(),
        "options":cause.options(),
        "context":context});
    blocked(Report::parse(&report.to_string()).expect("a blocked report always parses"))
}

/// The raised change's description: the session's summary, then a "Not checked here" line when
/// it left checks for someone else, then a "Lessons applied" line naming the lessons it used
/// by short id, within [`DESCRIPTION_CHARS`].
fn description(report: &Report) -> String {
    let not_checked = match report.not_checked.as_slice() {
        [] => String::new(),
        items => format!(
            "\n\nNot checked here: {}",
            items
                .iter()
                .map(|item| item.trim())
                .collect::<Vec<_>>()
                .join(" ")
        ),
    };
    let mut applied = String::new();
    for short in report.lessons_applied.iter().filter_map(|id| short_id(id)) {
        if applied.contains(short) {
            continue;
        }
        if applied.is_empty() {
            applied = format!("\n\nLessons applied: {short}");
        } else if applied.len() + 1 + short.len() <= APPLIED_CHARS {
            applied = format!("{applied} {short}");
        }
    }
    let room = DESCRIPTION_CHARS.saturating_sub(applied.chars().count());
    let not_checked: String = not_checked.chars().take(room).collect();
    let room = room.saturating_sub(not_checked.chars().count());
    let words: String = report.summary.trim().chars().take(room).collect();
    format!("{}{not_checked}{applied}", words.trim_end())
}

/// The close-out's reason when the session left checks for someone else: its first item, as
/// "More coming, because <it>" says it.
fn more_coming(report: &Report) -> Option<String> {
    let first = report.not_checked.first()?.trim();
    Some(first.chars().take(500).collect())
}

/// Names the checks a person or a local session has to finish, in a comment on the thread, or
/// the status line on a Studio without comments.
async fn handoff<E: Effects>(effects: &E, input: &Input, progress: &mut Progress, report: &Report) {
    let items = report
        .not_checked
        .iter()
        .map(|item| item.trim())
        .collect::<Vec<_>>()
        .join(" ");
    let body = format!("Not checked here, for a person or a local session to finish: {items}");
    let operation = format!("{}:handoff", input.operation_id);
    tell(effects, progress, operation, &body).await;
}

struct HeldConflict {
    repository: String,
    path: String,
    base_branch: String,
    conflicts: Vec<String>,
}

/// Code that is not in review: what the thread says, and what the delivery agent is told.
struct Unsent {
    thread: String,
    agent: String,
    /// The answer was lost: the code may be in review.
    unknown: bool,
}

struct RaiseOutcome {
    changes: Result<Vec<Value>, Unsent>,
    conflicts: Vec<HeldConflict>,
    /// Studio's evidence check of each raised (or deferred) change that has fewer items than its
    /// files need (`evidenceCheck`; absent from an older Studio, which never asks).
    short_of_evidence: Vec<Value>,
    /// Pull request URLs opened or adopted during `raise`, paired with their index in
    /// `report.repositories`, so `after()` merges them into the report before composing the
    /// completion summary and status card.
    pull_requests: Vec<(usize, String)>,
}

fn is_bad_request(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<crate::client::CapabilityError>()
        .is_some_and(|refused| refused.status == reqwest::StatusCode::BAD_REQUEST)
}

fn fallback_pr_title(report: &Report) -> String {
    card_title(report).unwrap_or_else(|| {
        let first = report.summary.lines().next().unwrap_or_default().trim();
        if first.is_empty() {
            "Delivery change".to_owned()
        } else {
            first.chars().take(TITLE_CHARS).collect()
        }
    })
}

/// Raises each repository the session pushed under `/sandbox/repos` (Our Git or GitHub) as the
/// thread's change, with the report's title, the description and the turn's screenshots as
/// evidence. For GitHub repositories, Studio defers opening a pull request when evidence is short
/// and `defer_evidence` is true, or opens/adopts the pull request and returns its URL.
async fn raise<E: Effects>(
    effects: &E,
    report: &Report,
    offered: Result<Vec<Repository>, Unsent>,
    description: &str,
    progress: &Progress,
    defer_evidence: bool,
) -> RaiseOutcome {
    let candidates = raisable(report);
    if candidates.is_empty() {
        return RaiseOutcome {
            changes: Ok(Vec::new()),
            conflicts: Vec::new(),
            short_of_evidence: Vec::new(),
            pull_requests: Vec::new(),
        };
    }
    let offered = match offered {
        Ok(offered) => offered,
        Err(error) => {
            return RaiseOutcome {
                changes: Err(error),
                conflicts: Vec::new(),
                short_of_evidence: Vec::new(),
                pull_requests: Vec::new(),
            };
        }
    };
    let mut raised = Vec::new();
    let mut problems = Vec::new();
    let mut conflicts = Vec::new();
    let mut short_of_evidence = Vec::new();
    let mut pull_requests = Vec::new();
    let single = candidates.len() == 1;
    for (repo_index, delivered) in candidates {
        let directory = delivered
            .path
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or_default();
        // The checkout's directory, or the repository's name when Studio names no directory.
        let Some(repository) = offered.iter().find(|repository| {
            repository.directory.as_deref() == Some(directory)
                || repository.full_name.rsplit('/').next() == Some(directory)
        }) else {
            let why = format!("{directory} is not a checkout of the project's repositories");
            problems.push(Unsent {
                thread: why.clone(),
                agent: why,
                unknown: false,
            });
            continue;
        };
        if delivered.commit.is_empty() {
            let why = "its commit could not be read";
            problems.push(not_raised(repository, delivered, single, why, why));
            continue;
        }
        let is_github = repository.provider.as_deref() == Some("github");
        let mut arguments = json!({"headSha": delivered.commit.trim(),
            "repositoryId": repository.repository_id, "description": description,
            "mediaIds": progress.evidence});
        if let Some(image) = &progress.working_image
            && image
                .repository
                .as_deref()
                .map_or(single, |path| path == Path::new(&delivered.path))
            && let Some(items) = arguments["mediaIds"].as_array_mut()
        {
            // Reserve a place inside Studio's 16-item limit, after the walkthrough.
            items.insert(items.len().min(SCREENSHOTS), json!(image.id));
        }
        if let Some(title) = card_title(report) {
            arguments["title"] = json!(title);
        }
        if is_github {
            arguments["branch"] = json!(delivered.branch.trim());
            arguments["deferIfShortOfEvidence"] = json!(defer_evidence);
            if let Some(base) = repository
                .base_branch
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                arguments["baseBranch"] = json!(base);
            }
            if let Some(pr) = delivered
                .pull_request
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                arguments["pullRequest"] = json!(pr);
            }
        }
        match effects.submit(arguments.clone()).await {
            Ok(change) => {
                if change["state"].as_str() == Some("deferred") {
                    short_of_evidence.push(change["evidenceCheck"].clone());
                    continue;
                }
                if is_github && change["state"].as_str() == Some("openUnsupported") {
                    if defer_evidence && short_of(&change["evidenceCheck"]) {
                        short_of_evidence.push(change["evidenceCheck"].clone());
                        continue;
                    }
                    let base = repository
                        .base_branch
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("main");
                    let pr_title = fallback_pr_title(report);
                    match effects
                        .open_github_pr(Path::new(&delivered.path), base, &pr_title, description)
                        .await
                    {
                        Ok(pr_url) => {
                            pull_requests.push((repo_index, pr_url.clone()));
                            let mut adopt_args = arguments;
                            adopt_args["pullRequest"] = json!(pr_url);
                            adopt_args["deferIfShortOfEvidence"] = json!(false);
                            match effects.submit(adopt_args).await {
                                Ok(adopted) => {
                                    raised.push(json!({
                                        "repository": repository.full_name,
                                        "changeId": adopted["changeId"],
                                        "state": adopted["state"],
                                    }));
                                }
                                Err(error) => {
                                    problems.push(refused(repository, delivered, single, &error));
                                }
                            }
                        }
                        Err(error) => problems.push(not_raised(
                            repository,
                            delivered,
                            single,
                            NO_PULL_REQUEST,
                            &format!("{error:#}"),
                        )),
                    }
                    continue;
                }
                if change["state"].as_str() == Some("held")
                    && change["merge"]["clean"].as_bool() == Some(false)
                {
                    let base_branch = change["baseBranch"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("main")
                        .to_owned();
                    let paths = change["merge"]["conflicts"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect();
                    conflicts.push(HeldConflict {
                        repository: repository.full_name.clone(),
                        path: delivered.path.clone(),
                        base_branch,
                        conflicts: paths,
                    });
                }
                if short_of(&change["evidenceCheck"]) {
                    short_of_evidence.push(change["evidenceCheck"].clone());
                }
                if let Some(url) = change["prUrl"]
                    .as_str()
                    .or_else(|| change["pullRequest"].as_str())
                    .map(str::trim)
                    .filter(|url| !url.is_empty())
                {
                    pull_requests.push((repo_index, url.to_owned()));
                }
                raised.push(json!({"repository": repository.full_name,
                    "changeId": change["changeId"], "state": change["state"]}));
            }
            // A repository the work read, or one whose change is merged, has nothing to review.
            Err(_)
                if effects
                    .already_merged(
                        Path::new(&delivered.path),
                        repository.base_branch.as_deref(),
                    )
                    .await => {}
            // An older Studio rejects GitHub fields on `team.source.submit` with 400:
            // fall back to `gh pr create` post-check/post-evidence when no PR URL is set yet.
            Err(error)
                if is_github
                    && is_bad_request(&error)
                    && delivered
                        .pull_request
                        .as_deref()
                        .map(str::trim)
                        .is_none_or(str::is_empty) =>
            {
                let base = repository
                    .base_branch
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("main");
                let pr_title = fallback_pr_title(report);
                match effects
                    .open_github_pr(Path::new(&delivered.path), base, &pr_title, description)
                    .await
                {
                    Ok(pr_url) => pull_requests.push((repo_index, pr_url)),
                    Err(gh_error) => problems.push(not_raised(
                        repository,
                        delivered,
                        single,
                        NO_PULL_REQUEST,
                        &format!("{gh_error:#}"),
                    )),
                }
            }
            Err(error) => problems.push(refused(repository, delivered, single, &error)),
        }
    }
    let changes = match problems.is_empty() {
        true => Ok(raised),
        false => {
            let unknown = problems.iter().all(|problem| problem.unknown);
            let what = match (unknown, raised.is_empty()) {
                (true, _) => "It is not known whether the code was sent for review",
                (false, true) => "The code was not sent for review",
                (false, false) => "Part of the code was not sent for review",
            };
            let then = match problems.iter().any(|problem| problem.unknown) {
                true => "Look for its review first, and send it only when there is none.",
                false => SEND_IT,
            };
            let join = |text: fn(&Unsent) -> &str| {
                let problems: Vec<_> = problems.iter().map(text).collect();
                format!("{what}: {}", problems.join("; "))
            };
            // What to do next stays when the reasons fill a comment.
            let room = outbox::COMMENT_CHARS - then.len() - 2;
            Err(Unsent {
                thread: format!("{}. {then}", cut(&join(|problem| &problem.thread), room)),
                agent: join(|problem| &problem.agent),
                unknown,
            })
        }
    };
    RaiseOutcome {
        changes,
        conflicts,
        short_of_evidence,
        pull_requests,
    }
}

/// What the delivery agent does once the work is complete; what else to tell the member follows.
const COMPLETE: &str = "The delivery is complete and published. Suspend with knowledge_files action suspend, then tell the member what was delivered in one or two sentences.";

/// What a person does about code that was not sent.
const SEND_IT: &str = "A person needs to send it for review.";

/// What the thread says when GitHub did not take the pull request; the cause can be technical.
const NO_PULL_REQUEST: &str = "the pull request could not be opened";

/// Why a repository's pushed work is not in review: `why` for the thread, `detail` for the agent.
fn not_raised(
    repository: &Repository,
    delivered: &Delivered,
    single: bool,
    why: &str,
    detail: &str,
) -> Unsent {
    let branch = delivered.branch.trim();
    // The name that the thread's page shows (`card_repositories`), where it tells them apart.
    let name = delivered.path.trim_end_matches('/').rsplit('/').next();
    let name = name.filter(|_| !single).map(|name| format!("{name}: "));
    tracing::warn!(repository = %repository.full_name, reason = %detail, "delivered code was not sent for review");
    Unsent {
        thread: format!(
            "{}{why}. The code is on branch {branch}",
            name.unwrap_or_default()
        ),
        agent: format!(
            "{}: {}. The code is on branch {branch}",
            repository.full_name,
            detail.trim().trim_end_matches('.')
        ),
        unknown: false,
    }
}

/// [`not_raised`] for Studio's answer `error`. The thread gets Studio's own reason, and no
/// error text when Studio gave none. An error of Studio itself (500 and up) is no refusal: it
/// can come after Studio saved the change.
fn refused(
    repository: &Repository,
    delivered: &Delivered,
    single: bool,
    error: &anyhow::Error,
) -> Unsent {
    match error.downcast_ref::<crate::client::CapabilityError>() {
        Some(refused) if !refused.says_nothing() && !refused.status.is_server_error() => {
            let most = if single { 250 } else { 100 };
            let reason = cut(refused.reason().trim().trim_end_matches('.'), most);
            let why = format!("Hamster answered \"{reason}\"");
            not_raised(repository, delivered, single, &why, &refused.message)
        }
        _ => {
            let why = "Hamster did not confirm it";
            let detail = format!("{why}: {error:#}");
            Unsent {
                unknown: true,
                ..not_raised(repository, delivered, single, why, &detail)
            }
        }
    }
}

/// Whether Studio's evidence check names fewer items than the change's files need. A stated
/// reason ("blocked") counts too: "no live stack" is no reason when the sandbox can start one,
/// so the session is asked once either way.
fn short_of(check: &Value) -> bool {
    match (check["attached"].as_u64(), check["required"].as_u64()) {
        (Some(attached), Some(required)) => attached < required,
        _ => false,
    }
}

/// The turn that asks the session for the evidence its changes lack.
fn evidence_turn_prompt(checks: &[Value]) -> String {
    let mut lines = vec![
        "Your change lacks the evidence its files need before it can be completed:".to_owned(),
    ];
    for check in checks {
        let what = check["missing"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| {
                check["reason"]
                    .as_str()
                    .map(|reason| format!("Its live check was reported as blocked: {reason}"))
            })
            .unwrap_or_else(|| "It has fewer screenshots than it needs.".to_owned());
        lines.push(format!("- {what}"));
    }
    lines.push(format!(
        "Start the app or stack this sandbox can run (the repository's own dev command), and \
         capture what the change does on it: for a screen, a screenshot before the change (from \
         the base commit) and one after, saved as PNGs in /sandbox/.coding/{SCREENSHOT_DIR} and \
         listed in the report's `screenshots` with `side` before and after; for code that \
         crosses a runtime boundary, run the changed path and send what it did: a log or a \
         response as a text page in `media` (one .html file that shows it as printed, as \
         your guide says), or a screenshot in `screenshots` when it shows on a screen. \
         \"No live stack\" is not a \
         reason when this sandbox can start one: only if starting it fails, put the command you \
         ran and its error in `notChecked`. Then write /sandbox/.coding/{REPORT_FILE} again and \
         end your turn."
    ));
    lines.join("\n")
}

fn conflict_status_line(conflicts: &[HeldConflict]) -> String {
    match conflicts {
        [only] => format!(
            "The change in {} conflicts with {}. Merging {} and resolving the conflicts before finishing.",
            only.repository, only.base_branch, only.base_branch
        ),
        many => {
            let names = many
                .iter()
                .map(|c| c.repository.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "Changes in {names} conflict with their base branch. Merging the base branch and resolving the conflicts before finishing."
            )
        }
    }
}

fn conflict_turn_prompt(conflicts: &[HeldConflict]) -> String {
    let mut lines = vec![
        "Your pushed change is held because it conflicts with the current base branch. Resolve the conflicts before this delivery finishes:".to_owned(),
    ];
    for conflict in conflicts {
        let where_ = match conflict.conflicts.as_slice() {
            [] => String::new(),
            paths => {
                let shown: Vec<&str> = paths.iter().take(10).map(String::as_str).collect();
                let suffix = match paths.len().saturating_sub(10) {
                    0 => String::new(),
                    more => format!(" and {more} more"),
                };
                format!(" (conflicting files: {}{suffix})", shown.join(", "))
            }
        };
        lines.push(format!(
            "- {} at {}: run `git fetch origin {base} && git merge origin/{base}`{where_}, resolve all conflicts while keeping your changes intact, re-run your validation checks, commit and push.",
            conflict.repository,
            conflict.path,
            base = conflict.base_branch,
        ));
    }
    lines.push(format!(
        "Then update /sandbox/.coding/{REPORT_FILE} with the new commit SHA and checks, and end your turn."
    ));
    lines.join("\n")
}

/// Every repository checkout under `/sandbox/repos` the session pushed (Our Git or GitHub):
/// the ones the delivery raises via `team.source.submit`.
fn raisable(report: &Report) -> Vec<(usize, &Delivered)> {
    report
        .repositories
        .iter()
        .enumerate()
        .filter(|(_, delivered)| Path::new(&delivered.path).starts_with(REPOSITORIES))
        .collect()
}

/// The project's repositories the raised change needs, listed while the work still runs:
/// Studio lists them only to running work.
async fn offered<E: Effects>(effects: &E, report: &Report) -> Result<Vec<Repository>, Unsent> {
    if raisable(report).is_empty() {
        return Ok(Vec::new());
    }
    effects
        .repositories()
        .await
        .map_err(|error| {
            tracing::warn!(error = %format!("{error:#}"), "the repositories of a finished delivery were not listed");
            let what = "The code was not sent for review: the project's repositories could not be listed";
            Unsent {
                thread: format!("{what}. {SEND_IT}"),
                agent: format!("{what}: {error:#}"),
                unknown: false,
            }
        })
}

/// What follows a turn of the session that stopped in `state`.
async fn after<E: Effects>(
    effects: &E,
    input: &Input,
    progress: &mut Progress,
    settled: &Value,
) -> anyhow::Result<Step> {
    if let Some(step) = docker_move(effects, progress, settled).await? {
        return Ok(step);
    }
    let state = settled["state"].as_str().unwrap_or("unknown");
    // A Cursor session whose turn failed is not continued, now or in a later round: what it waits
    // for may be lost for good (local stack, 1 January 2027: 3 of 9 turns hung, and a new session
    // finished each time). The next one is new and gets everything asked in this sandbox.
    let replaced = matches!(state, "failed" | "interrupted" | "exited_unobserved")
        && progress.harness == Some(Harness::Cursor);
    if replaced {
        progress.attempt_id = None;
    }
    // A background process can die just as the session finishes. Its report
    // and checks still decide the outcome, even after an earlier process retry.
    if state == "failed"
        && let Some(reason) = settled["memoryStop"].as_str()
    {
        if progress.process_retries >= PROCESS_RETRIES {
            return Ok(Step::Done(failed(
                reason,
                "Do not repeat the command or switch coding agents. Report what remains unverified and ask how to proceed.",
            )));
        }
        progress.process_retries += 1;
        let stopped = settled["exitSignal"] == libc::SIGKILL || settled["exitCode"] == 137;
        let what = if stopped {
            "The sandbox ran out of memory and stopped the coding agent."
        } else {
            "The sandbox ran out of memory during a command."
        };
        effects
            .say(&format!(
                "{what} The coding session is resuming with the saved work."
            ))
            .await;
        return Ok(Step::Turn(format!(
            "{what} {reason} Check the saved work and continue the task, then write the report."
        )));
    }
    if matches!(state, "failed" | "interrupted" | "exited_unobserved") {
        let why = settled["lastError"]
            .as_str()
            .map_or_else(|| format!("its turn ended {state}"), str::to_owned);
        if progress.process_retries >= PROCESS_RETRIES {
            return Ok(unusable(effects, input, progress, &why).await);
        }
        progress.process_retries += 1;
        if replaced {
            effects
                .say(&format!(
                    "Cursor stopped: {}. Starting it again with the saved work.",
                    why.trim_end_matches('.')
                ))
                .await;
            return Ok(Step::Turn(EARLIER.to_owned()));
        }
        return Ok(Step::Turn(format!(
            "Your last turn stopped before it finished: {why}\nContinue the task, then write the report."
        )));
    }
    if state != "idle" {
        return Ok(Step::Done(failed(
            format!("The coding session is {state}."),
            "Inspect it with coding_session. Ask the member with team_question if you cannot tell how to continue.",
        )));
    }
    // What the session wrote at the end of its turn goes out first, a proposal it is blocked
    // on included.
    drain(effects, progress, false).await?;
    let mut report = match effects.report() {
        Ok(report) => report,
        Err(problem) if progress.report_retries < REPORT_RETRIES => {
            progress.report_retries += 1;
            return Ok(Step::Turn(format!(
                "{problem} Write /sandbox/.coding/{REPORT_FILE} as /sandbox/.coding/{GUIDE_FILE} says, then end your turn."
            )));
        }
        Err(problem) => {
            return Ok(Step::Done(failed(
                format!("The coding session left no usable report. {problem}"),
                "Record this with team_progress and end the turn.",
            )));
        }
    };
    if report.status == Standing::Blocked {
        if let Some(step) = dependency(effects, progress, &report).await {
            return Ok(step);
        }
        if let Some(step) = requested_checkout(effects, progress, &report).await {
            return Ok(step);
        }
        if let Some(step) = unreadable_question(progress, &mut report) {
            return Ok(step);
        }
        return Ok(Step::Done(blocked(report)));
    }
    let runs = match check(effects, input, progress, &report).await? {
        Ok(runs) => runs,
        Err(step) => return Ok(step),
    };
    let status = effects.status().await?;
    if let Some(stop) = repair::scope_changed(progress, &status) {
        return Ok(Step::Done(stop));
    }
    if scope::required(&status)
        && let Some(step) = repair::check(effects, input, progress, &report, &status).await?
    {
        return Ok(step);
    }
    if status["verdictMode"] == "report" {
        // Report-only verdicts never participate in completion's required runs.
        let mut directories = std::collections::BTreeSet::new();
        for check in &report.checks {
            if !directories.insert(check.directory.clone()) {
                continue;
            }
            let verdict = Run {
                operation_id: format!(
                    "{}:verdict:{}:{}",
                    input.operation_id,
                    progress.turns,
                    directories.len()
                ),
                command: vec![
                    "/sandbox/.system-agent/bin/oss-verdict".into(),
                    "run".into(),
                    "--all".into(),
                ],
                directory: Some(check.directory.clone()),
                frozen_contract_path: None,
            };
            if let Err(error) = effects.validate(verdict).await {
                tracing::warn!(%error, "report-only verdict could not be recorded");
            }
        }
    }
    if !scope::required(&status) && status["verdictMode"] == "enforce" {
        let scope = status["scopeBinding"]["scope"]["path"].as_str();
        let scope_text = scope.and_then(|path| {
            let path = Path::new(path);
            if path.is_absolute()
                || path
                    .components()
                    .any(|part| !matches!(part, std::path::Component::Normal(_)))
            {
                return None;
            }
            std::fs::read_to_string(Path::new(KNOWLEDGE).join(path)).ok()
        });
        let Some(scope_text) = scope_text else {
            return Ok(Step::Done(failed(
                "The bound scope could not be read for verdict validation.",
                "Restore the bound scope and run validation again.",
            )));
        };
        let actual = format!("{:x}", Sha256::digest(scope_text.as_bytes()));
        if status["scopeBinding"]["scope"]["contentSha256"].as_str() != Some(actual.as_str()) {
            return Ok(Step::Done(failed(
                "The bound scope does not match its recorded hash.",
                "Restore the bound scope and run validation again.",
            )));
        }
        let applies = scope_text
            .lines()
            .any(|line| line == "```toml oss-verdict-contract");
        let records = status["validationRuns"]
            .as_array()
            .map_or(&[][..], Vec::as_slice);
        let existing = records.iter().rev().find(|record| {
            record["command"][0] == "/sandbox/.system-agent/bin/oss-verdict"
                && record["command"][1] == "run"
        });
        let applicable = existing.is_some_and(|verdict| {
            records.iter().any(|record| {
                record["operationId"]
                    .as_str()
                    .is_some_and(|id| runs.iter().any(|run| run == id))
                    && record["revisions"] == verdict["revisions"]
            })
        });
        if applies && !applicable {
            let operation_id = format!("{}:verdict:{}", input.operation_id, progress.turns);
            let directory = report.checks.first().map(|check| check.directory.clone());
            let verdict = effects
                .validate(Run {
                    operation_id,
                    command: vec![
                        "/sandbox/.system-agent/bin/oss-verdict".into(),
                        "run".into(),
                        "--brief".into(),
                    ],
                    directory,
                    frozen_contract_path: frozen_contract_path(
                        status["frozenContractPath"].as_str(),
                        std::env::var_os("OSS_VERDICT_FROZEN_CONTRACT").as_deref(),
                    ),
                })
                .await?;
            if verdict["passed"] != true {
                return Ok(Step::Done(failed(
                    "The verdict did not pass. Inspect the validation record.",
                    "Record the failed verdict and do not complete.",
                )));
            }
        }
    }
    if let Err(error) = effects.publishable(&runs).await {
        let problem = format!("The work cannot be completed yet: {error:#}.");
        return Ok(fix(effects, progress, "The work is not published yet", problem).await);
    }
    for delivered in raisable(&report)
        .into_iter()
        .map(|(_, delivered)| delivered)
    {
        let (what, problem) = match effects.left_branch(Path::new(&delivered.path)).await {
            Ok(None) => continue,
            Ok(Some(branch)) => (
                "The checkout is not on this thread's branch",
                format!(
                    "The checkout {} is not on this thread's branch {branch}, which has pushed work that \
                 is not on the base branch. The checks ran without that work. Switch to {branch}. \
                 If your new work is on another branch, move it to this thread's branch. \
                 If the base branch already has all of it, leave this repository out of the report.",
                    delivered.path
                ),
            ),
            Err(error) => (
                "The pushed work could not be checked",
                format!("The work cannot be completed yet: {error:#}."),
            ),
        };
        return Ok(fix(effects, progress, what, problem).await);
    }
    // The commit and branch come from the checkout, never from the report: a model writes those.
    // Local stack, 31 December 2026, thread e963833a: the report had the first 7 characters
    // right and made up the rest, so Studio refused the change and finished work stayed unsent.
    for delivered in &mut report.repositories {
        if Path::new(&delivered.path).starts_with(REPOSITORIES) {
            let (commit, branch) = effects
                .head(Path::new(&delivered.path))
                .await
                .inspect_err(|error| tracing::warn!(%error, "A delivered commit was not read"))
                .unwrap_or_default();
            delivered.commit = commit;
            if let Some(branch) = branch {
                delivered.branch = branch;
            }
        }
    }
    // Staging, 16 November 2026, thread 7a970964: a member wrote "hold off, use SQLite" while
    // the session worked. The message reached this agent's inbox, but this call completed
    // the thread first, so the session never saw it and the change shipped as first asked.
    let status = effects.status().await?;
    if let Some(stop) = repair::scope_changed(progress, &status) {
        return Ok(Step::Done(stop));
    }
    if let Some(message) = waiting_message(progress, &status) {
        return Ok(Step::Done(message));
    }
    // Before completion: on GitHub, Studio adds the thread's screenshots to the pull request
    // once the thread completes. A retry of this turn's completion sends what the first
    // attempt composed, whatever its uploads would do this time.
    let unattached = match progress.unattached.take() {
        Some((turn, unattached)) if turn == progress.turns => unattached,
        _ => {
            let mut evidence = Vec::new();
            let mut unattached = attach(effects, input, progress, &report, &mut evidence).await;
            unattached
                .extend(media::attach(effects, input, progress, &report, &mut evidence).await);
            progress.evidence = evidence;
            unattached
        }
    };
    // Lessons and proposals still in the outbox go out now; a comment still waiting gives
    // way to the completion.
    drain(effects, progress, true).await?;
    progress.unattached = Some((progress.turns, unattached.clone()));
    effects.save(progress)?;
    // Never holds up completion: a preview that does not open is named, not repaired.
    let preview = match previews_asked(&status) {
        true => Some(preview(effects, input, progress, &report).await),
        false => None,
    };
    let mut next = COMPLETE.to_owned();
    match &preview {
        Some(Ok(_)) => next.push_str(" Also tell them the thread has a Preview link to the changed app."),
        Some(Err(problem)) => next.push_str(&format!(
            " The project asks for a preview link, but none was opened: {problem}. Tell them so in one sentence."
        )),
        None => {}
    }
    if !unattached.is_empty() {
        next.push_str(
            " Also tell them which screenshots were not attached, why, and where the files are: \
             unattachedScreenshots lists each one.",
        );
    }
    let description = description(&report);
    let more_coming = more_coming(&report);
    if more_coming.is_some() {
        // Before completion: on a Studio without comments it is the status line, which
        // finished work can no longer change.
        handoff(effects, input, progress, &report).await;
        next.push_str(
            " Some checks could not run here and are handed on: tell them which, from notChecked.",
        );
    }
    // The change is raised just before completion: Studio takes a thread's change only from
    // running work (`source::bindings::require_live_generation`). Local stack, 27 November
    // 2026: raised after completion, it was refused and the change stayed unraised.
    let offered = offered(effects, &report).await;
    let defer_evidence = progress.evidence_retries < EVIDENCE_RETRIES;
    let raised = raise(
        effects,
        &report,
        offered,
        &description,
        progress,
        defer_evidence,
    )
    .await;
    for (index, url) in &raised.pull_requests {
        if let Some(delivered) = report.repositories.get_mut(*index) {
            delivered.pull_request = Some(url.clone());
        }
    }
    if !raised.conflicts.is_empty() && progress.merge_retries < MERGE_RETRIES {
        progress.merge_retries += 1;
        effects.save(progress)?;
        effects.say(&conflict_status_line(&raised.conflicts)).await;
        return Ok(Step::Turn(conflict_turn_prompt(&raised.conflicts)));
    }
    if !raised.short_of_evidence.is_empty() && progress.evidence_retries < EVIDENCE_RETRIES {
        progress.evidence_retries += 1;
        effects.save(progress)?;
        effects
            .say("The change has no screenshots yet. Capturing them on the running app before finishing.")
            .await;
        return Ok(Step::Turn(evidence_turn_prompt(&raised.short_of_evidence)));
    }
    // Build summary and status-card repositories AFTER raise() merges any newly opened PR URL
    // so summary, status["pullRequest"], and post-completion screenshot publishing all see it.
    if let Err(unsent) = &raised.changes {
        // First, so that no one reads finished work that waits for a review nobody was asked for.
        report.summary = format!("{}\n\n{}", unsent.thread, report.summary.trim());
        let what = match unsent.unknown {
            true => "it is not known whether the code was sent for review",
            false => "the code was not sent for review",
        };
        next = format!(
            "The checks passed, but {what}: changeProblem says why. Do not call the work complete. Suspend with knowledge_files action suspend, then tell the member this first.{}",
            next.strip_prefix(COMPLETE).unwrap_or_default()
        );
    }
    let summary = summary(&report, &unattached);
    let mut arguments = json!({"operationId": format!("{}:complete", input.operation_id),
        "summary": summary, "validationRuns": runs,
        "title": card_title(&report), "details": description,
        "repositories": card_repositories(&report)});
    if let Some(reason) = &more_coming {
        arguments["moreComing"] = json!(reason);
    }
    let raised = raised.changes;
    // Saved first, so that a restart right after the completion still says it.
    progress.unsent = raised.as_ref().err().map(|unsent| unsent.thread.clone());
    effects.save(progress)?;
    let completion = effects.complete(arguments).await;
    Ok(Step::Done(match completion {
        Ok(_) => {
            if tell_unsent(effects, progress).await? {
                next = format!(
                    "The thread was not told yet that its code is not in review. Call delivery_run once more with the same operationId before you suspend. {next}"
                );
            }
            let mut done =
                json!({"state":"completed","summary":summary,"validationRuns":runs,"next":next});
            if !report.not_checked.is_empty() {
                done["notChecked"] = json!(report.not_checked);
            }
            match raised {
                Ok(changes) if !changes.is_empty() => done["changes"] = json!(changes),
                Ok(_) => {}
                Err(unsent) => done["changeProblem"] = json!(unsent.agent),
            }
            if !unattached.is_empty() {
                done["unattachedScreenshots"] = json!(unattached);
            }
            match preview {
                Some(Ok(opened)) => done["preview"] = opened["preview"].clone(),
                Some(Err(problem)) => done["previewProblem"] = json!(problem),
                None => {}
            }
            done
        }
        Err(error) => failed(
            format!("The checks passed, but System refused the completion: {error:#}"),
            "Resolve what it names, then call delivery_run again with the same operationId.",
        ),
    }))
}

/// A session the workspace helper stopped because a command asked for Docker. The sandbox
/// moves to one that can run Docker, which is not the session failing: it uses no retry and
/// never switches the coding agent. `None` for any other stop.
///
/// Foundry, 27 November 2026, thread 75660cb6: Claude ran docker, the helper stopped it with
/// exit 125 to move the sandbox, and delivery counted that as Claude failing. After one
/// retry it started Codex, then the built-in session, and each stopped the same way.
async fn docker_move<E: Effects>(
    effects: &E,
    progress: &mut Progress,
    settled: &Value,
) -> anyhow::Result<Option<Step>> {
    match settled["dockerMove"].as_str() {
        Some("pending") => {
            let now = effects.now();
            let since = match progress.docker_move_since {
                Some(since) => since,
                None => {
                    progress.docker_move_since = Some(now);
                    effects.save(progress)?;
                    effects.say(DOCKER_MOVING).await;
                    now
                }
            };
            if now - since < DOCKER_MOVE_WAIT {
                return Ok(Some(Step::Wait));
            }
            progress.docker_move_since = None;
            Ok(Some(Step::Done(failed(
                format!(
                    "A command asked for Docker, and the sandbox did not move to one that can run Docker within {} minutes. The coding session did not fail and was not replaced.",
                    DOCKER_MOVE_WAIT / 60
                ),
                "Record this with team_progress, tell the member with team_question that this sandbox could not move to one that can run Docker and that work needing Docker cannot continue until it can, and end the turn. Do not start another coding session for it.",
            ))))
        }
        Some("moved") => {
            progress.docker_move_since = None;
            effects.save(progress)?;
            let continues = progress
                .harness
                .map_or_else(|| "The coding session".to_owned(), sentence_start);
            effects
                .say(&format!(
                    "This sandbox can run Docker now. {continues} continues the work."
                ))
                .await;
            Ok(Some(Step::Turn(DOCKER_MOVED.to_owned())))
        }
        _ => Ok(None),
    }
}

/// The sequence, against `effects`, waiting at most `limit` on the session.
pub(crate) async fn run<E: Effects>(
    effects: &E,
    input: &Input,
    limit: Duration,
) -> anyhow::Result<Value> {
    ensure!(
        !input.operation_id.trim().is_empty() && input.operation_id.len() <= 100,
        "operationId must be 1 to 100 characters"
    );
    let status = effects.status().await?;
    if let Some(ended @ ("completed" | "stopped")) = status["state"].as_str() {
        if ended == "completed" {
            tell_unsent(effects, &mut effects.load()).await?;
        }
        return Ok(json!({"state": ended,
            "next": "This thread's work has ended and does not resume. Tell the member; new work needs a new thread."}));
    }
    let deadline = tokio::time::Instant::now() + limit;
    let mut progress = effects.load().for_round(&input.operation_id);
    if progress.seen_sequence.is_none() {
        progress.seen_sequence = Some(newest_message(&status));
        effects.save(&progress)?;
    }
    // Kept before anything can end the round, for the session that a later one starts.
    if let Some(message) = &input.message
        && progress.asked.last() != Some(message)
    {
        progress.asked.push(message.clone());
        effects.save(&progress)?;
    }
    if let Some(stop) = repair::scope_changed(&progress, &status) {
        return Ok(stop);
    }
    let first_turn = progress.turns == 0;
    let work = work_for_choice(&status, input.message.as_deref());
    let (places, unpushable, added) = match places(effects, input, first_turn, &work).await? {
        Ok(places) => places,
        Err(choose) => return Ok(choose),
    };
    if scope::required(&status) {
        let freeze = scope::command(&status, &places, None)?;
        let result = effects.validate(freeze).await?;
        if status["verdictMode"] == "enforce" && result["passed"] == true {
            progress.enforced_scope = Some(scope::pin(&status)?.to_owned());
            effects.save(&progress)?;
        }
        if result["passed"] != true {
            if let Some(guidance) = result["scopeRecovery"].as_str() {
                return Ok(failed(
                    guidance,
                    "Report the recovery steps to the requester. Do not start coding or replace the original freeze.",
                ));
            }
            return Ok(failed(
                "The accepted scope could not be frozen before coding. Inspect the validation record.",
                "Restore the pinned scope and Verdict toolchain or request a corrected scope from Chief.",
            ));
        }
    }
    let asked = asked(&progress.asked);
    // A repository can be checked out while the round runs, and a later session needs its place.
    let compose = || {
        let mut places = places.clone();
        for path in effects.checkouts() {
            if !places.contains(&path) {
                places.push(path);
            }
        }
        task(&status, &places, unpushable.as_deref(), asked.as_deref())
    };
    // A file an earlier release wrote names the session and not its harness.
    if let (Some(attempt_id), None, Some(_)) =
        (&progress.attempt_id, progress.harness, input.harness)
    {
        progress.harness = effects
            .session(Session::Inspect {
                attempt_id: attempt_id.clone(),
                wait_seconds: None,
            })
            .await
            .ok()
            .and_then(|session| serde_json::from_value(session["harness"].clone()).ok());
    }
    // Keep the requested choice while a newly connected subscription reaches the
    // sandbox. Only a choice that actually becomes available replaces a working session.
    let explicit = input
        .harness
        .or_else(|| coding_agent(&status, "codingAgent"));
    let preferred = coding_agent(&status, "preferredCodingAgent");
    let expected = subscription_expected(&status);
    let requested = if progress.turns > 0 || progress.attempt_id.is_none() {
        None
    } else if input.harness.is_some() {
        if input.harness == progress.harness {
            None
        } else {
            replacement(effects, input.harness, preferred, expected)
                .await
                .filter(|chosen| Some(*chosen) == input.harness)
        }
    } else if built_in_failed(effects, &progress).await? {
        // Chow, 22 December 2026, thread 6c362a4c: the member connected Claude because the
        // built-in session had failed, and the round resumed the built-in session first.
        replacement(effects, explicit, preferred, expected)
            .await
            .filter(|chosen| *chosen != Harness::Native)
    } else {
        None
    };
    let replaces = progress.turns == 0
        && progress.attempt_id.is_some()
        && (matches!((requested, progress.harness), (Some(asked), Some(current)) if asked != current)
            || (!CURSOR_ON && progress.harness == Some(Harness::Cursor)));
    let mut harness = match progress
        .harness
        .filter(|_| progress.attempt_id.is_some() && !replaces)
        .or(requested)
    {
        // Keep the existing session, or use the replacement that just settled.
        Some(current) => current,
        None => match settled(effects, explicit, preferred, expected).await {
            Ok(harness) => harness,
            Err(unconnected) => return Ok(ask_for_subscription(effects, unconnected).await),
        },
    };
    let input = &Input {
        harness: explicit.filter(|asked| *asked == harness),
        ..input.clone()
    };
    // The harness stays when its session is dropped.
    let existed = progress.harness.is_some() || progress.attempt_id.is_some();
    if replaces {
        retire(effects, input, &mut progress).await;
    }
    // A round's first call gives the session its turn; a repeat of the call only waits.
    let mut latest = None;
    // Without a session there is nothing to wait on: the one it had was dropped.
    if progress.attempt_id.is_none() || (progress.turns == 0 && input.message.is_some()) {
        // A member's message to the thread's session: the media it refers to may have
        // arrived since the boot placed /sandbox/media.
        let fresh = match (&progress.attempt_id, &input.message) {
            (Some(_), Some(_)) => media::refresh(effects, &status).await,
            _ => None,
        };
        let follow_up = if progress.attempt_id.is_some() {
            input.message.as_deref().map(|message| {
                format!(
                    "A follow-up for this thread, as written:\n{message}\n\nDo what it asks \
                     within the accepted scope, then write the report again."
                )
            })
        } else {
            existed.then(|| EARLIER.to_owned())
        };
        let follow_up = match (follow_up, fresh) {
            (Some(follow_up), Some(fresh)) => Some(format!("{follow_up}\n\n{fresh}")),
            (follow_up, fresh) => follow_up.or(fresh),
        };
        // Items the session has to rewrite reach it with its next turn.
        let rewrite = match progress.attempt_id {
            Some(_) => outbox::rewrite(&std::mem::take(&mut progress.returned)),
            None => None,
        };
        let follow_up = match (follow_up, rewrite) {
            (Some(text), Some(rewrite)) => Some(format!("{text}\n\n{rewrite}")),
            (follow_up, rewrite) => follow_up.or(rewrite),
        };
        // A session that is already running learns of a checkout only from its turn.
        let follow_up = match (
            follow_up,
            progress.attempt_id.is_some() && !added.is_empty(),
        ) {
            (follow_up, true) => {
                let listed = added
                    .iter()
                    .map(|path| format!("- {}", path.display()))
                    .collect::<Vec<_>>()
                    .join("\n");
                let line = format!("Repositories now checked out for this thread:\n{listed}");
                Some(follow_up.map_or_else(|| line.clone(), |text| format!("{text}\n\n{line}")))
            }
            (follow_up, false) => follow_up,
        };
        latest = Some(
            turn(
                effects,
                input,
                harness,
                &mut progress,
                &compose(),
                follow_up.as_deref(),
            )
            .await?,
        );
    }
    loop {
        let attempt_id = progress
            .attempt_id
            .clone()
            .context("The coding session reported no attempt")?;
        let Some(settled) =
            settle(effects, &mut progress, &attempt_id, latest.take(), deadline).await?
        else {
            return Ok(json!({"state":"running","attemptId":attempt_id,
                "next":"The coding session is still working. Call delivery_run again with the same operationId and no message."}));
        };
        let step = after(effects, input, &mut progress, &settled).await?;
        let repairing = matches!(step, Step::Repair(_));
        match step {
            Step::Done(result) => {
                effects.save(&progress)?;
                return Ok(result);
            }
            Step::Turn(message) | Step::Repair(message) => {
                let message = match outbox::rewrite(&std::mem::take(&mut progress.returned)) {
                    Some(rewrite) => format!("{message}\n\n{rewrite}"),
                    None => message,
                };
                latest = Some(
                    turn(
                        effects,
                        input,
                        harness,
                        &mut progress,
                        &compose(),
                        Some(&message),
                    )
                    .await?,
                );
                if repairing && let Some(result) = &latest {
                    repair::progress(effects, progress.fix_rounds, result).await;
                }
            }
            Step::Wait => {
                effects.save(&progress)?;
                let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                tokio::time::sleep(DOCKER_MOVE_POLL.min(left)).await;
            }
            Step::Replace(next) => {
                retire(effects, input, &mut progress).await;
                harness = next;
                latest = Some(
                    turn(
                        effects,
                        input,
                        harness,
                        &mut progress,
                        &compose(),
                        Some(EARLIER),
                    )
                    .await?,
                );
            }
        }
    }
}

/// The coding agents a thread can use, in the order a new session prefers them: a connected
/// subscription (`held` says which credential references the sandbox has), then built-in coding.
fn available(held: impl Fn(&str) -> bool, cursor: bool, built_in: bool) -> Vec<Harness> {
    [
        (Harness::Claude, held("CLAUDE_CODE_OAUTH_TOKEN")),
        (Harness::Codex, held("SYSTEM_CODEX_ACCESS_TOKEN")),
        (Harness::Cursor, cursor),
        (Harness::Native, built_in),
    ]
    .into_iter()
    .filter_map(|(harness, connected)| connected.then_some(harness))
    .collect()
}

/// The sequence in this thread's sandbox.
struct Sandbox {
    client: StudioClient,
    root: PathBuf,
}

impl Sandbox {
    fn read<T: serde::de::DeserializeOwned>(&self, file: &str) -> Option<T> {
        serde_json::from_slice(&std::fs::read(self.root.join(file)).ok()?).ok()
    }
}

#[async_trait::async_trait]
impl Effects for Sandbox {
    async fn status(&self) -> anyhow::Result<Value> {
        self.client.execute("team.get", json!({})).await
    }

    async fn repositories(&self) -> anyhow::Result<Vec<Repository>> {
        let listed = self.client.execute("team.source.list", json!({})).await?;
        Ok(serde_json::from_value(
            listed
                .get("repositories")
                .cloned()
                .unwrap_or_else(|| json!([])),
        )?)
    }

    async fn decided_repositories(&self, work: &str) -> Result<Vec<String>, String> {
        if work.is_empty() {
            return Err("no work to decide on".into());
        }
        let listed = self
            .client
            .execute("team.source.list", json!({"choose": work}))
            .await
            .map_err(|error| format!("{error:#}"))?;
        // A Studio from before the decision ignores `choose` and sends no `chosen`.
        let chosen = &listed["chosen"];
        if chosen.is_null() {
            return Err("this Studio does not decide repositories".into());
        }
        if let Some(reason) = chosen["unavailable"].as_str() {
            return Err(reason.to_owned());
        }
        Ok(chosen["repositoryIds"]
            .as_array()
            .map(|ids| {
                ids.iter()
                    .filter_map(|id| id.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default())
    }

    fn checkouts(&self) -> Vec<PathBuf> {
        std::fs::read_dir(REPOSITORIES)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.join(".git").is_dir())
            .collect()
    }

    async fn checkout(&self, repository_id: &str) -> anyhow::Result<PathBuf> {
        let result = crate::source_checkout::run(
            self.client.clone(),
            serde_json::from_value(json!({"repositoryId": repository_id}))?,
        )
        .await?;
        Ok(result["path"]
            .as_str()
            .context("The checkout returned no path")?
            .into())
    }

    async fn has_commit(&self, checkout: &Path, commit: &str) -> bool {
        crate::source_checkout::has_commit(checkout, commit).await
    }

    async fn head(&self, checkout: &Path) -> anyhow::Result<(String, Option<String>)> {
        Ok((
            crate::source_checkout::head(checkout).await?,
            crate::source_checkout::branch(checkout).await,
        ))
    }

    async fn left_branch(&self, checkout: &Path) -> anyhow::Result<Option<String>> {
        match crate::minion::binding()?.and_then(|binding| binding.thread_id) {
            // A short fault of the remote is not for the session to fix.
            Some(thread) => match crate::source_checkout::left_branch(checkout, thread).await {
                Err(_) => {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    crate::source_checkout::left_branch(checkout, thread).await
                }
                found => found,
            },
            None => Ok(None),
        }
    }

    async fn already_merged(&self, checkout: &Path, base: Option<&str>) -> bool {
        crate::source_checkout::already_merged(checkout, base).await
    }

    fn application(&self) -> Option<PathBuf> {
        let application = crate::coding::sandbox_dirs().1;
        application.is_dir().then_some(application)
    }

    fn connected(&self) -> Vec<Harness> {
        // The same references a coding process is given (`coding::Supervisor::command_with`).
        let snapshot = |key: &str| {
            crate::provider_environment::var(key)
                .ok()
                .flatten()
                .is_some_and(|reference| !reference.is_empty())
        };
        available(
            snapshot,
            CURSOR_ON && std::env::var("CURSOR_AUTH_TOKEN").is_ok_and(|token| !token.is_empty()),
            crate::provider_environment::hosted_coding(),
        )
    }

    async fn session(&self, input: Session) -> anyhow::Result<Value> {
        crate::coding::execute(self.client.clone(), input).await
    }

    fn report(&self) -> Result<Report, String> {
        let text = std::fs::read_to_string(self.root.join(REPORT_FILE))
            .map_err(|_| "You ended your turn without a report.".to_owned())?;
        Report::parse(&text)
    }

    fn clear_report(&self) {
        let _ = std::fs::remove_file(self.root.join(REPORT_FILE));
    }

    fn screenshots(&self) -> PathBuf {
        self.root.join(SCREENSHOT_DIR)
    }

    async fn validate(&self, run: Run) -> anyhow::Result<Value> {
        crate::validation::execute(self.client.clone(), run).await
    }

    fn scope_current(&self, record: &Value) -> bool {
        let (_, workspace) = crate::coding::sandbox_dirs();
        scope::current(&workspace, record)
    }

    async fn publishable(&self, runs: &[String]) -> anyhow::Result<()> {
        let (root, workspace) = crate::coding::sandbox_dirs();
        crate::validation::ensure_current(&root, &workspace, runs)?;
        crate::source_checkout::ensure_changes_published(&workspace).await
    }

    async fn attach(&self, arguments: Value) -> anyhow::Result<Value> {
        self.client
            .execute("team.delivery_screenshot", arguments)
            .await
    }

    async fn complete(&self, arguments: Value) -> anyhow::Result<Value> {
        self.client.execute("team.complete", arguments).await
    }

    async fn media(&self, arguments: Value) -> anyhow::Result<Value> {
        self.client.execute("team.media", arguments).await
    }

    async fn refresh_media(&self) -> anyhow::Result<Vec<crate::sandbox_media::NewItem>> {
        media::refresh_tree(&self.client).await
    }

    async fn preview(&self, open: crate::preview::Open) -> anyhow::Result<Value> {
        crate::preview_runtime::serve(open.port, &open.start).await?;
        crate::preview::declare(&self.client, &open).await
    }

    async fn say(&self, progress: &str) {
        if let Err(error) = self
            .client
            .execute("team.progress", json!({"progress": progress}))
            .await
        {
            tracing::warn!(failure = %format!("{error:#}"), "Delivery progress was not recorded");
        }
    }

    fn outbox(&self) -> Vec<outbox::Item> {
        let dir = self.root.join(outbox::DIR);
        let mut items: Vec<outbox::Item> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                // The session owns the sandbox: a bounded read keeps one file from filling memory.
                let text = file(&dir, &entry.path(), 64 * 1024).ok()?;
                Some(outbox::Item {
                    name,
                    text: String::from_utf8_lossy(&text).into_owned(),
                })
            })
            .filter(|item| item.name.ends_with(".json"))
            .collect();
        items.sort_by(|a, b| a.name.cmp(&b.name));
        items
    }

    fn outbox_move(&self, name: &str, folder: &str, reason: Option<&str>) {
        let dir = self.root.join(outbox::DIR);
        let from = dir.join(name);
        let into = dir.join(folder);
        let moved = std::fs::create_dir_all(&into).and_then(|()| match reason {
            Some(reason) => {
                let text = std::fs::read_to_string(&from).unwrap_or_default();
                std::fs::write(into.join(name), outbox::returned_text(&text, reason))?;
                std::fs::remove_file(&from)
            }
            None => std::fs::rename(&from, into.join(name)),
        });
        if let Err(error) = moved {
            tracing::warn!(item = %name, %error, "An outbox item could not be moved; removing it so it is not sent twice");
            let _ = std::fs::remove_file(&from);
        }
    }

    async fn comment(&self, arguments: Value) -> anyhow::Result<Value> {
        self.client.execute("team.comment", arguments).await
    }

    async fn question(&self, mut arguments: Value) -> anyhow::Result<Value> {
        arguments["respondentId"] = json!(self.client.actor());
        self.client.execute("team.question", arguments).await
    }

    async fn knowledge(&self, arguments: Value) -> anyhow::Result<Value> {
        self.client.execute("team.knowledge", arguments).await
    }

    async fn submit(&self, arguments: Value) -> anyhow::Result<Value> {
        self.client.execute("team.source.submit", arguments).await
    }

    async fn open_github_pr(
        &self,
        checkout: &Path,
        base_branch: &str,
        title: &str,
        body: &str,
    ) -> anyhow::Result<String> {
        let mut command = tokio::process::Command::new("gh");
        command.current_dir(checkout).args([
            "pr",
            "create",
            "--base",
            base_branch,
            "--title",
            title,
            "--body",
            body,
        ]);
        if let Ok(Some(token)) = crate::provider_environment::var("GITHUB_USER_TOKEN")
            && !token.is_empty()
        {
            command.env("GH_TOKEN", token);
        } else if let Ok(token) = std::env::var("GITHUB_USER_TOKEN")
            && !token.is_empty()
        {
            command.env("GH_TOKEN", token);
        }
        let output = command.output().await.context("run gh pr create")?;
        ensure!(
            output.status.success(),
            "gh pr create failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let url = stdout
            .lines()
            .rev()
            .map(str::trim)
            .find(|line| line.starts_with("https://"))
            .context("gh pr create returned no pull request URL")?;
        Ok(url.to_owned())
    }

    fn load(&self) -> Progress {
        self.read(PROGRESS_FILE).unwrap_or_default()
    }

    fn save(&self, progress: &Progress) -> anyhow::Result<()> {
        let path = self.root.join(PROGRESS_FILE);
        std::fs::write(&path, serde_json::to_vec(progress)?)
            .with_context(|| format!("write {}", path.display()))
    }
}

/// Puts the session's guide where its task names it, replacing an earlier release's copy.
fn write_guide(root: &Path) -> anyhow::Result<()> {
    let path = root.join(GUIDE_FILE);
    if std::fs::read_to_string(&path).is_ok_and(|current| current == GUIDE) {
        return Ok(());
    }
    std::fs::create_dir_all(root)?;
    std::fs::write(&path, GUIDE).with_context(|| format!("write {}", path.display()))
}

/// Tool entry.
pub async fn execute(client: StudioClient, input: Input) -> anyhow::Result<Value> {
    let root = crate::coding::sandbox_dirs().0;
    write_guide(&root)?;
    run(&Sandbox { client, root }, &input, CALL_LIMIT).await
}

mod checkout_failure;
mod media;
pub(crate) mod outbox;
mod repair;
#[cfg(test)]
pub(crate) mod tests;
