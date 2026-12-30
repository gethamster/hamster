//! Recovery records of thread environments (migration 0077, ADR 0010).
//!
//! When a generation is replaced or restarted in place, System records what the
//! lost sandbox could have taken with it: the capture window between the last
//! code checkpoint and the loss while a coding session was writing, against the
//! agreed bound. Completion after a recovery must cite a validation run in the
//! recovered environment, which reconciles the record.
use super::*;

/// The agreed maximum time a lost sandbox's uncaptured work may span (RECOVER-01).
pub(super) const CAPTURE_BOUND_SECONDS: i64 = 120;

/// Coding attempt states whose session may still have been writing files.
pub(super) const WRITING: &str =
    "('running','uncertain_launch','exited_unobserved','cancel_failed')";

/// What the sandbox of a new generation holds of the files the thread had in the one
/// before it (`team_delivery_recoveries.files`). Only the owner knows this for another
/// sandbox, so nothing here claims it from the sandbox's name alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Files {
    /// The same sandbox with its own disk.
    Kept,
    /// Another sandbox, into which the owner copied the workspace and compared the copy.
    Copied,
    /// Another sandbox that started empty: only a code checkpoint can bring code back.
    Fresh,
    /// Nobody said, or the owner saw the disk gone: neither a loss nor a copy is claimed.
    Unknown,
}

impl Files {
    /// Reads the owner's `disk` report with an activation in `sandbox`:
    /// `{"origin":"copied","from":"<sandbox>"}`, `{"origin":"empty"}` or
    /// `{"origin":"unknown"}`. An owner from before the report sends none. A copy counts
    /// only when it was made from `lost_sandbox`, the one the agent worked in.
    pub(super) fn reported(input: &Value, lost_sandbox: &str, sandbox: &str) -> Self {
        let disk = &input["disk"];
        match disk["origin"].as_str() {
            Some("unknown") => Self::Unknown,
            _ if lost_sandbox == sandbox => Self::Kept,
            Some("copied") if disk["from"] == lost_sandbox => Self::Copied,
            Some("empty") => Self::Fresh,
            _ => Self::Unknown,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Kept => "kept",
            Self::Copied => "copied",
            Self::Fresh => "fresh",
            Self::Unknown => "unknown",
        }
    }

    /// A recorded value. A recovery from before the column has none: only a restart in
    /// place is then known to have kept its files.
    fn recorded(value: Option<&str>, restarted: bool) -> Self {
        match value {
            Some("kept") => Self::Kept,
            Some("copied") => Self::Copied,
            Some("fresh") => Self::Fresh,
            None if restarted => Self::Kept,
            _ => Self::Unknown,
        }
    }
}

/// The measured window, or `None` when it cannot be measured: coding was
/// writing in the lost sandbox, and no checkpoint of it exists or nobody knows
/// whether its files came along.
fn capture_window(
    files: Files,
    writing: bool,
    lost_at: chrono::DateTime<chrono::Utc>,
    saved_at: Option<chrono::DateTime<chrono::Utc>>,
) -> Option<i64> {
    if matches!(files, Files::Kept | Files::Copied) || !writing {
        return Some(0);
    }
    let saved_at = saved_at.filter(|_| files == Files::Fresh);
    saved_at.map(|saved| {
        let millis = (lost_at - saved).num_milliseconds().max(0);
        // Rounded up, so a window reported within the bound is within it.
        (millis + 999) / 1000
    })
}

/// The capture window a continuation and the thread's progress report.
pub(super) struct Recovery {
    pub window: Option<i64>,
}

impl Recovery {
    /// The worst of several recoveries one continuation reports: unknown if any
    /// window is unknown, otherwise the longest.
    pub(super) fn worst(windows: &[Option<i64>]) -> Self {
        Self {
            window: windows
                .iter()
                .try_fold(0, |worst, window| window.map(|w| worst.max(w))),
        }
    }
    /// Whether the window is known and within the agreed bound.
    pub(super) fn within_bound(&self) -> bool {
        self.window.is_some_and(|w| w <= CAPTURE_BOUND_SECONDS)
    }
    pub(super) fn describe(&self) -> String {
        match self.window {
            Some(window) => format!(
                "Capture window: {window}s of work could have been lost, {} the agreed {CAPTURE_BOUND_SECONDS}s bound.",
                if self.within_bound() {
                    "within"
                } else {
                    "over"
                }
            ),
            None => format!(
                "Capture window: unknown, because coding ran in the lost sandbox and no code checkpoint was saved from it; that does not meet the agreed {CAPTURE_BOUND_SECONDS}s bound."
            ),
        }
    }
}

type At = chrono::DateTime<chrono::Utc>;

/// How a generation the owner replaced to move it to Docker ended
/// (`team_delivery_bindings.revoke_reason`). It is a planned move, not a loss: the
/// thread shows it as one, and nothing counts it as a lost sandbox.
pub(super) const MOVED_TO_DOCKER: &str = "moved_to_docker";

/// Whether the owner's `lost` report is a planned move to Docker (`"move":"docker"`).
/// An owner from before the move was reported sends no `move`: a plain loss.
pub(super) fn moves_to_docker(input: &Value) -> AppResult<bool> {
    match input.get("move") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::String(to)) if to == "docker" => Ok(true),
        Some(_) => Err(AppError::Invalid(
            "Provide move as \"docker\" or leave it out.".into(),
        )),
    }
}

/// Where a move's reason names the Docker command that asked for it (`with_trigger`).
const TRIGGER: &str = " Triggered by: ";
/// The longest trigger kept, in characters; the sandbox records at most 160.
const TRIGGER_CHARS: usize = 160;

/// A move's `reason` with the Docker command the owner reports as its `trigger`, as one
/// bounded line. Without a usable trigger (an older owner or image) the reason is kept.
pub(super) fn with_trigger(reason: &str, input: &Value) -> String {
    let trigger = input["trigger"]
        .as_str()
        .map(|t| t.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|t| !t.is_empty());
    match trigger {
        Some(trigger) => {
            let trigger: String = trigger.chars().take(TRIGGER_CHARS).collect();
            format!("{reason}{TRIGGER}{trigger}")
        }
        None => reason.to_owned(),
    }
}

/// The Docker command a move's reason names (`with_trigger`), if any.
pub(super) fn trigger(lost_reason: &str) -> Option<&str> {
    lost_reason
        .rsplit_once(TRIGGER)
        .map(|(_, trigger)| trigger)
        .filter(|t| !t.is_empty())
}

/// Whether recovery `r`'s lost generation ended for a move to Docker: `moved`, or
/// `move_ended` when the thread came back in the sandbox it had, so the move did not
/// take place (no machine for it was free, or the thread was stopped meanwhile).
const MOVED: &str = "(NOT r.restarted AND EXISTS(SELECT 1 FROM team_delivery_bindings b WHERE b.thread_id=r.thread_id AND b.generation=r.lost_generation AND b.revoke_reason='moved_to_docker')) AS moved,(r.restarted AND EXISTS(SELECT 1 FROM team_delivery_bindings b WHERE b.thread_id=r.thread_id AND b.generation=r.lost_generation AND b.revoke_reason='moved_to_docker')) AS move_ended";

/// One recovery a continuation reports.
pub(super) struct Reported {
    pub lost_generation: i64,
    /// The lost generation ended in a planned move to Docker (`MOVED_TO_DOCKER`).
    pub moved: bool,
    /// It ended for such a move, which then did not take place.
    pub move_ended: bool,
    pub lost_sandbox: Option<String>,
    pub restarted: bool,
    pub files: Files,
    pub lost_reason: Option<String>,
    pub checkpoint_id: Option<Uuid>,
    pub checkpoint_saved_at: Option<At>,
    pub checkpoint_generation: Option<i64>,
    pub lost_at: At,
    pub window: Option<i64>,
}

/// The code checkpoint a fold's latest replacement restored, and when the environment
/// it replaced was lost: work after the checkpoint and before that loss is gone.
pub(super) struct Restore {
    pub id: Option<Uuid>,
    pub saved_at: At,
    pub generation: Option<i64>,
    pub lost_at: At,
}

/// What one continuation reports: the newest recovery, and every earlier one whose
/// continuation was superseded since the last one sent or being sent (a retry's copy
/// of a notice the agent already received counts too). The notice also covers them:
/// each file loss or restore still applies, and the capture window is the worst of
/// them. The notice the agent receives, the thread's progress line and `team.get`'s
/// recovery all read this one fold.
pub(super) struct Fold {
    newest: Reported,
    /// The lost generations of the earlier recoveries, oldest first.
    earlier: Vec<i64>,
    /// A sandbox started empty with no code checkpoint to restore, so the files are gone.
    unrecovered: bool,
    /// Nobody knows whether the files came along into one of the sandboxes.
    unknown: bool,
    restored: Option<Restore>,
    window: Recovery,
}

impl Fold {
    /// `reported` oldest first; `None` when there is nothing to report.
    pub(super) fn new(mut reported: Vec<Reported>) -> Option<Self> {
        let window = Recovery::worst(&reported.iter().map(|r| r.window).collect::<Vec<_>>());
        // An empty sandbox restored the checkpoint it names, or none existed to restore.
        // One with the files of the sandbox before it lost and restored nothing.
        let replacements = reported.iter().filter(|r| r.files == Files::Fresh);
        let unknown = reported.iter().any(|r| r.files == Files::Unknown);
        let unrecovered = replacements
            .clone()
            .any(|r| r.checkpoint_saved_at.is_none());
        let restored = replacements.rev().find_map(|r| {
            r.checkpoint_saved_at.map(|saved_at| Restore {
                id: r.checkpoint_id,
                saved_at,
                generation: r.checkpoint_generation,
                lost_at: r.lost_at,
            })
        });
        let newest = reported.pop()?;
        Some(Self {
            earlier: reported.iter().map(|r| r.lost_generation).collect(),
            newest,
            unrecovered,
            unknown,
            restored,
            window,
        })
    }

    pub(super) fn window(&self) -> &Recovery {
        &self.window
    }
    pub(super) fn unrecovered(&self) -> bool {
        self.unrecovered
    }
    pub(super) fn unknown(&self) -> bool {
        self.unknown
    }
    /// The newest sandbox is another one that holds a copy of the files.
    pub(super) fn copied(&self) -> bool {
        self.newest.files == Files::Copied
    }
    /// The capture window as the agent and progress read it.
    fn describe_window(&self) -> String {
        if self.window.window.is_none() && !self.unrecovered {
            return format!(
                "Capture window: unknown, because System does not know if the files came along; that does not meet the agreed {CAPTURE_BOUND_SECONDS}s bound."
            );
        }
        self.window.describe()
    }
    pub(super) fn restored(&self) -> Option<&Restore> {
        self.restored.as_ref()
    }
    pub(super) fn earlier(&self) -> &[i64] {
        &self.earlier
    }

    /// The earlier generations as one phrase: `{one}` or `{many}` with the list.
    fn earlier_phrase(&self, one: &str, many: &str) -> String {
        match self.earlier.as_slice() {
            [] => String::new(),
            [generation] => format!("{one} {generation}"),
            generations => format!(
                "{many} {}",
                generations
                    .iter()
                    .map(i64::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }

    /// The continuation the new generation is sent first, with the thread's open
    /// `questions` (already listed, or "none") and its last recorded `progress`.
    pub(super) fn notice(&self, questions: &str, progress: &str) -> String {
        let newest = &self.newest;
        let covers = match self.earlier.as_slice() {
            [] => String::new(),
            _ => format!(
                " This notice also covers the earlier {}.",
                self.earlier_phrase("loss of generation", "losses of generations")
            ),
        };
        let mut files = Vec::new();
        if self.unrecovered {
            files.push("No code checkpoint was saved from the lost sandbox, so its files are not recovered: re-establish them, rerun validation, and record any loss with team_progress before completing.".to_owned());
        }
        if let Some(restore) = &self.restored {
            files.push(format!(
                "The repositories were restored from the code checkpoint saved at {} (generation {}): branches, commits and uncommitted changes as they were then. Read /sandbox/.coding/restore.json for what was restored and anything that was not, run git status in each repository, redo work done after that checkpoint, and rerun validation before completing. Coding sessions from the lost sandbox are gone: start new ones with new operation IDs.",
                saved(restore.saved_at),
                restore
                    .generation
                    .map_or_else(|| "unknown".to_owned(), |g| g.to_string()),
            ));
        }
        if self.unknown {
            files.push("System does not know if the files of the earlier sandbox are in this one. Look first: run git status and git log in each repository under /sandbox/repos, and read /sandbox/.coding/restore.json if it exists. Keep the work that you find and do only the missing work again. Record any loss with team_progress, and rerun validation before completing.".to_owned());
        }
        if newest.files == Files::Kept {
            files.push("The sandbox restarted in place, so its files are kept, but the turn in progress when it stopped was interrupted: check the state of your work on disk and rerun validation before completing.".to_owned());
        }
        if self.copied() {
            files.push("The files under /sandbox were copied from the earlier sandbox to this one, with branches, commits and uncommitted changes as they were when it stopped. Do not do finished work again. The turn in progress when it stopped was interrupted: check the state of your work on disk and rerun validation before completing.".to_owned());
        }
        if newest.lost_reason.as_deref() == Some(stall::REASON) {
            files.push("Check the last command's output before continuing. Do not repeat a long silent command unchanged. Split the work into shorter steps and check each result. If the sandbox ran out of memory, run fewer jobs at once.".to_owned());
        }
        if newest.move_ended {
            files.push("The planned move to a sandbox that can run Docker did not take place, so docker commands cannot run here for now. Do what you can without Docker, and record with team_progress what you could not check because of it.".to_owned());
        }
        let what = if newest.moved {
            "moved this thread's environment to a Docker-capable sandbox after generation"
        } else if newest.restarted {
            "restarted this thread's environment after generation"
        } else if self.copied() {
            "moved this thread's environment to a new sandbox after generation"
        } else {
            "replaced this thread's environment after generation"
        };
        let why = if newest.moved {
            "as planned"
        } else if newest.move_ended {
            "paused for a planned move"
        } else {
            "stopped serving"
        };
        format!(
            "System {what} {} ({}) {why}: {}.{covers} Continue the same accepted scope from the bound knowledge baseline on disk and this conversation's history. {} {} Completion must cite a passing validation run recorded in this generation or later; earlier runs remain evidence of what was validated before. Open shared questions still awaiting an answer (do not ask them again; answers arrive as messages): {questions}. Last recorded progress: {}",
            newest.lost_generation,
            newest.lost_sandbox.as_deref().unwrap_or_default(),
            newest.lost_reason.as_deref().unwrap_or_default(),
            files.join(" "),
            self.describe_window(),
            if progress.is_empty() {
                "none"
            } else {
                progress
            },
        )
    }

    /// The thread's progress line while the continuation is pending. Studio web recognises it by its
    /// whole form, from the opening through the capture window (`isRecoveryProgress` in
    /// `web/src/recovery-notice.mjs`): keep the two in step.
    pub(super) fn progress(&self) -> String {
        let newest = &self.newest;
        let mut outcome = Vec::new();
        if newest.moved {
            return self.move_progress();
        }
        if self.unrecovered {
            outcome.push(
                "a lost sandbox had no code checkpoint, so its files were not recovered".to_owned(),
            );
        }
        if let Some(restore) = &self.restored {
            outcome.push(format!(
                "repositories were restored from the code checkpoint saved at {}, and work after it was not recovered",
                saved(restore.saved_at)
            ));
        }
        if self.unknown {
            outcome.push(UNKNOWN.to_owned());
        }
        if newest.files == Files::Kept {
            outcome.push("the restarted sandbox's files were kept".to_owned());
        }
        if self.copied() {
            outcome.push(COPIED.to_owned());
        }
        if newest.move_ended {
            outcome.push("its move to a sandbox that can run Docker did not take place".to_owned());
        }
        let head = if newest.restarted {
            format!(
                "Delivery sandbox restarted in place after generation {} stopped serving",
                newest.lost_generation
            )
        } else if self.copied() {
            format!(
                "Delivery sandbox moved to a new sandbox after generation {}",
                newest.lost_generation
            )
        } else {
            format!(
                "Delivery sandbox replaced after provider-confirmed loss of generation {}",
                newest.lost_generation
            )
        };
        let since = match self.earlier.as_slice() {
            [] => String::new(),
            _ => format!(
                ", following the earlier {}",
                self.earlier_phrase("loss of generation", "losses of generations")
            ),
        };
        format!(
            "{head}{since}; {}. {}",
            outcome.join("; "),
            self.describe_window()
        )
    }
}

impl Fold {
    /// The progress line of a planned move to Docker: a move, not a loss. The capture
    /// window is said only when an earlier loss it folds in has one to report.
    fn move_progress(&self) -> String {
        let mut carried = Vec::new();
        if self.unrecovered {
            carried.push(
                "a lost sandbox had no code checkpoint, so its files were not recovered".to_owned(),
            );
        }
        if let Some(restore) = &self.restored {
            carried.push(format!(
                "the code continues from the code checkpoint saved at {}",
                saved(restore.saved_at)
            ));
        }
        if self.unknown {
            carried.push(UNKNOWN.to_owned());
        }
        if self.copied() {
            carried.push(COPIED.to_owned());
        }
        let head = format!(
            "Delivery sandbox moved to Docker after generation {}",
            self.newest.lost_generation
        );
        let carried = carried.join("; ");
        match self.earlier.as_slice() {
            [] => format!("{head}; {carried}."),
            _ => format!(
                "{head}, following the earlier {}; {carried}. {}",
                self.earlier_phrase("loss of generation", "losses of generations"),
                self.describe_window()
            ),
        }
    }
}

/// How a progress line says that the files came along, and that nobody knows it.
const COPIED: &str = "its files were copied to the new sandbox";
const UNKNOWN: &str = "it is not known if the files of an earlier sandbox came along";

/// A checkpoint time as the agent and progress read it (RFC 3339, UTC `Z`).
fn saved(at: At) -> String {
    at.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)
}

/// The fold `generation`'s continuation reports: that recovery, and every one whose
/// continuation was superseded after the last continuation sent or being sent (not
/// withdrawn) before it. While that continuation is being written it does not exist
/// yet, and every superseded one since the last continuation not withdrawn counts.
pub(super) async fn folded<'e>(
    db: impl sqlx::PgExecutor<'e>,
    thread: Uuid,
    generation: i64,
) -> AppResult<Option<Fold>> {
    let rows = sqlx::query(&format!("WITH own AS (SELECT min(sequence) AS seq FROM team_deliveries WHERE thread_id=$1 AND recovery_generation=$2), told AS (SELECT COALESCE(max(d.sequence),0) AS seq FROM team_deliveries d,own WHERE d.thread_id=$1 AND d.recovery_generation IS NOT NULL AND d.state<>'withdrawn' AND (own.seq IS NULL OR d.sequence<own.seq)) SELECT r.generation,r.lost_generation,r.lost_sandbox_id,r.restarted,r.lost_reason,r.lost_at,r.checkpoint_id,r.checkpoint_saved_at,c.generation AS checkpoint_generation,r.capture_window_seconds,r.files,{MOVED} FROM team_delivery_recoveries r LEFT JOIN team_code_checkpoints c ON c.id=r.checkpoint_id WHERE r.thread_id=$1 AND (r.generation=$2 OR r.generation IN (SELECT d.recovery_generation FROM team_deliveries d,own,told WHERE d.thread_id=$1 AND d.failure_code='superseded' AND d.sequence>told.seq AND (own.seq IS NULL OR d.sequence<own.seq))) ORDER BY r.generation"))
        .bind(thread)
        .bind(generation)
        .fetch_all(db)
        .await?;
    Ok(Fold::new(
        rows.iter()
            .map(|r| Reported {
                lost_generation: r.get("lost_generation"),
                moved: r.get("moved"),
                move_ended: r.get("move_ended"),
                lost_sandbox: r.get("lost_sandbox_id"),
                restarted: r.get("restarted"),
                files: Files::recorded(
                    r.get::<Option<String>, _>("files").as_deref(),
                    r.get("restarted"),
                ),
                lost_reason: r.get("lost_reason"),
                checkpoint_id: r.get("checkpoint_id"),
                checkpoint_saved_at: r.get("checkpoint_saved_at"),
                checkpoint_generation: r.get("checkpoint_generation"),
                lost_at: r.get("lost_at"),
                window: r.get("capture_window_seconds"),
            })
            .collect(),
    ))
}

/// Inputs from the lifecycle owner's replacement of one generation.
pub(super) struct Replacement<'a> {
    pub thread: Uuid,
    pub lost_generation: i64,
    pub generation: i64,
    pub lost_sandbox: &'a str,
    pub sandbox: &'a str,
    pub restarted: bool,
    pub files: Files,
    pub lost_reason: Option<&'a str>,
    pub lost_at: chrono::DateTime<chrono::Utc>,
    /// The checkpoint a new generation that starts empty restores
    /// (`code_checkpoint::for_sandbox`).
    pub checkpoint: &'a Value,
}

/// Record a recovery inside the activation transaction.
pub(super) async fn record(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    replacement: &Replacement<'_>,
) -> AppResult<()> {
    let latest: Option<At> = serde_json::from_value(replacement.checkpoint["savedAt"].clone()).ok();
    // Only an empty sandbox is known to restore the checkpoint: the owner places none over
    // files that were kept or copied.
    let restores = replacement.files == Files::Fresh;
    let saved_at = latest.filter(|_| restores);
    let checkpoint_id: Option<Uuid> = serde_json::from_value(replacement.checkpoint["id"].clone())
        .ok()
        .filter(|_| restores);
    // Work was at risk if the lost generation last reported a session writing
    // (the runtime reports each one that ends, then saves), or coded at all
    // without any checkpoint.
    let writing: bool = sqlx::query_scalar(&format!(
        "SELECT EXISTS(SELECT 1 FROM team_coding_attempts WHERE thread_id=$1 AND generation=$2 AND (state IN {WRITING} OR $3::timestamptz IS NULL))"
    ))
    .bind(replacement.thread)
    .bind(replacement.lost_generation)
    .bind(latest)
    .fetch_one(&mut **tx)
    .await?;
    let window = capture_window(replacement.files, writing, replacement.lost_at, saved_at);
    // The row keeps this one recovery's own verdict against the bound (a CHECK ties
    // it to the window); what the agent and `team.get` report is the fold's.
    let within_bound = Recovery { window }.within_bound();
    sqlx::query("INSERT INTO team_delivery_recoveries(thread_id,generation,lost_generation,lost_sandbox_id,sandbox_id,restarted,lost_reason,lost_at,checkpoint_id,checkpoint_saved_at,capture_window_seconds,capture_bound_seconds,within_bound,files) VALUES($1,$2,$3,NULLIF($4,''),$5,$6,$7,$8,$9,$10,$11,$12,$13,$14) ON CONFLICT (thread_id,generation) DO NOTHING")
        .bind(replacement.thread)
        .bind(replacement.generation)
        .bind(replacement.lost_generation)
        .bind(replacement.lost_sandbox)
        .bind(replacement.sandbox)
        .bind(replacement.restarted)
        .bind(replacement.lost_reason)
        .bind(replacement.lost_at)
        .bind(checkpoint_id)
        .bind(saved_at)
        .bind(window)
        .bind(CAPTURE_BOUND_SECONDS)
        .bind(within_bound)
        .bind(replacement.files.as_str())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The thread's latest recovery, for status; `null` when it never recovered. Its
/// window, bound and checkpoint are the fold its continuation reports, as the
/// notice and progress state them: `replaces` lists the earlier lost generations
/// folded in, and `filesLost` says a lost sandbox in the fold had no checkpoint.
/// `filesCopied` says the new sandbox holds a copy of the files, and `filesUnknown` that
/// nobody knows whether they came along.
pub(super) async fn latest(state: &AppState, thread: Uuid) -> AppResult<Value> {
    let row = sqlx::query(&format!("SELECT r.generation,r.lost_generation,r.lost_sandbox_id,r.sandbox_id,r.restarted,r.lost_reason,r.lost_at,r.recovered_at,r.capture_bound_seconds,r.reconciled_at,{MOVED} FROM team_delivery_recoveries r WHERE r.thread_id=$1 ORDER BY r.generation DESC LIMIT 1"))
        .bind(thread)
        .fetch_optional(&state.pool)
        .await?;
    let Some(r) = row else {
        return Ok(Value::Null);
    };
    let generation: i64 = r.get("generation");
    let fold = Box::pin(folded(&state.pool, thread, generation))
        .await?
        .ok_or_else(|| AppError::Unavailable("The thread's recovery could not be read.".into()))?;
    let restored = fold.restored();
    Ok(json!({
        "generation": generation,
        "lostGeneration": r.get::<i64, _>("lost_generation"),
        "lostSandboxId": r.get::<Option<String>, _>("lost_sandbox_id"),
        "sandboxId": r.get::<String, _>("sandbox_id"),
        "restarted": r.get::<bool, _>("restarted"),
        "moved": r.get::<bool, _>("moved"),
        // What asked for the move, as the sandbox recorded it.
        "trigger": r
            .get::<bool, _>("moved")
            .then(|| r.get::<Option<String>, _>("lost_reason"))
            .flatten()
            .as_deref()
            .and_then(trigger),
        "lostReason": r.get::<Option<String>, _>("lost_reason"),
        "lostAt": r.get::<At, _>("lost_at"),
        "recoveredAt": r.get::<At, _>("recovered_at"),
        "replaces": fold.earlier(),
        "filesLost": fold.unrecovered(),
        "filesCopied": fold.copied(),
        "filesUnknown": fold.unknown(),
        "checkpointId": restored.and_then(|c| c.id),
        "checkpointSavedAt": restored.map(|c| c.saved_at),
        "restoreLostAt": restored.map(|c| c.lost_at),
        "captureWindowSeconds": fold.window().window,
        "captureBoundSeconds": r.get::<i64, _>("capture_bound_seconds"),
        "withinBound": fold.window().within_bound(),
        "reconciledAt": r.get::<Option<At>, _>("reconciled_at"),
    }))
}

/// One pass of linking continuations from before migration 0117: threads it linked
/// continuations on, the continuations it linked, and those it left because a dispatch
/// was sending them (`held`; the next pass links them).
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct ContinuationLinks {
    pub(super) threads: u64,
    pub(super) linked: u64,
    pub(super) held: u64,
}

/// A System delivery from before migration 0117 written as a continuation: its key was
/// `replacement:<lost generation>:<sandbox>`, and it names no recovery yet. Migration
/// 0119's partial index `team_delivery_unlinked_continuation` holds exactly these rows.
const UNLINKED: &str = "d.recovery_generation IS NULL AND d.origin_actor_id IS NULL AND d.operation_id LIKE 'replacement:%'";
/// The recovery an unlinked continuation's key names is recorded, so it can be linked.
/// One whose recovery was never recorded is never linked and stays inert.
const RECORDED: &str = "EXISTS(SELECT 1 FROM team_delivery_recoveries r WHERE r.thread_id=d.thread_id AND d.operation_id='replacement:'||r.lost_generation||':'||r.sandbox_id)";
/// How long a pass waits before linking continuations a dispatch was sending.
const LINK_RETRY: std::time::Duration = std::time::Duration::from_secs(10);

/// Links continuations from before migration 0117, and retry copies of them, to the
/// recovery they report, so a later replacement supersedes and folds them. Studio runs
/// this after it starts, beside its other work, until a pass leaves nothing held; then
/// it stops, because nothing can become linkable again: `team.retry` copies an old key
/// only from an unlinked continuation, and Studio writes no others. Once every
/// continuation is linked, a start costs one `SELECT DISTINCT` query over the rows the
/// partial index holds, which finds no thread. A pass logs only when it links or holds a
/// continuation (a failed one warns and runs again), so a start that logs neither found
/// none left to link.
pub async fn link_continuations(state: AppState) {
    let mut interval = tokio::time::interval(LINK_RETRY);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        match link_pass(&state.pool).await {
            Ok(pass) => {
                if pass.linked > 0 || pass.held > 0 {
                    tracing::info!(
                        threads = pass.threads,
                        linked = pass.linked,
                        held = pass.held,
                        "Linked recovery continuations from before migration 0117"
                    );
                }
                if pass.held == 0 {
                    return;
                }
            }
            Err(error) => {
                tracing::warn!(%error, "Linking recovery continuations from before migration 0117 pending");
            }
        }
    }
}

/// One pass, one thread per transaction. It runs beside a live Studio: each thread's
/// work row is locked first, as a replacement locks it before superseding and folding,
/// and a delivery a dispatch holds is skipped (dispatch locks the delivery, then the
/// work row) and counted held. Member deliveries are never touched, and only unlinked
/// rows change, so a pass with nothing held left links nothing new.
pub(super) async fn link_pass(pool: &sqlx::PgPool) -> AppResult<ContinuationLinks> {
    let threads: Vec<Uuid> = sqlx::query_scalar(&format!(
        "SELECT DISTINCT d.thread_id FROM team_deliveries d WHERE {UNLINKED} AND {RECORDED}"
    ))
    .fetch_all(pool)
    .await?;
    let mut pass = ContinuationLinks::default();
    for thread in threads {
        let mut tx = pool.begin().await?;
        sqlx::query("SELECT 1 FROM team_work WHERE thread_id=$1 FOR UPDATE")
            .bind(thread)
            .execute(&mut *tx)
            .await?;
        let linked = sqlx::query(&format!("UPDATE team_deliveries d SET recovery_generation=r.generation FROM team_delivery_recoveries r WHERE d.id IN (SELECT d.id FROM team_deliveries d WHERE d.thread_id=$1 AND {UNLINKED} FOR UPDATE SKIP LOCKED) AND r.thread_id=d.thread_id AND d.operation_id='replacement:'||r.lost_generation||':'||r.sandbox_id"))
            .bind(thread)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        let held: i64 = sqlx::query_scalar(&format!(
            "SELECT count(*) FROM team_deliveries d WHERE d.thread_id=$1 AND {UNLINKED} AND {RECORDED}"
        ))
        .bind(thread)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        pass.threads += u64::from(linked > 0);
        pass.linked += linked;
        pass.held += held.unsigned_abs();
    }
    Ok(pass)
}

/// After a recovery, a completion must cite at least one passing run recorded
/// in the recovered environment; earlier runs stay citable evidence alongside.
/// Marks the recovery reconciled inside the completion's transaction.
pub(super) async fn reconcile(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    thread: Uuid,
    runs: &[Value],
) -> AppResult<()> {
    let recovered: Option<i64> = sqlx::query_scalar(
        "SELECT generation FROM team_delivery_recoveries WHERE thread_id=$1 ORDER BY generation DESC LIMIT 1 FOR UPDATE",
    )
    .bind(thread)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(recovered) = recovered else {
        return Ok(());
    };
    // `validation::cited` already refused every failed or unrun citation.
    if !runs
        .iter()
        .any(|run| run["generation"].as_i64().is_some_and(|g| g >= recovered))
    {
        return Err(AppError::Conflict(format!(
            "This thread's delivery sandbox was recovered as generation {recovered}; validation recorded before the recovery does not show the recovered code works. Rerun validation in the recovered delivery sandbox and cite that run."
        )));
    }
    sqlx::query("UPDATE team_delivery_recoveries SET reconciled_at=COALESCE(reconciled_at,now()) WHERE thread_id=$1 AND generation<=$2")
        .bind(thread)
        .bind(recovered)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_window_is_zero_unknown_or_rounded_up() {
        let lost = chrono::Utc::now();
        let saved = lost - chrono::Duration::milliseconds(60_200);
        for kept in [Files::Kept, Files::Copied] {
            assert_eq!(capture_window(kept, true, lost, None), Some(0));
        }
        for files in [Files::Fresh, Files::Unknown] {
            assert_eq!(capture_window(files, false, lost, None), Some(0));
            assert_eq!(capture_window(files, true, lost, None), None);
        }
        // A checkpoint measures a loss only when it was restored.
        assert_eq!(
            capture_window(Files::Unknown, true, lost, Some(saved)),
            None
        );
        assert_eq!(
            capture_window(Files::Fresh, true, lost, Some(saved)),
            Some(61)
        );
        assert_eq!(
            capture_window(Files::Fresh, true, saved, Some(lost)),
            Some(0),
            "a checkpoint after the loss leaves nothing uncaptured"
        );
    }

    #[test]
    fn the_worst_recovery_is_unknown_or_the_longest() {
        let worst = Recovery::worst(&[Some(0), Some(35), Some(12)]);
        assert_eq!((worst.window, worst.within_bound()), (Some(35), true));
        let over = Recovery::worst(&[Some(0), Some(600)]);
        assert_eq!((over.window, over.within_bound()), (Some(600), false));
        let unknown = Recovery::worst(&[Some(600), None, Some(0)]);
        assert_eq!((unknown.window, unknown.within_bound()), (None, false));
    }

    fn reported(
        lost_generation: i64,
        restarted: bool,
        saved: Option<At>,
        window: Option<i64>,
    ) -> Reported {
        Reported {
            lost_generation,
            moved: false,
            move_ended: false,
            lost_sandbox: Some(format!("sandbox-{lost_generation}")),
            restarted,
            files: if restarted { Files::Kept } else { Files::Fresh },
            lost_reason: Some("sandbox deleted".into()),
            checkpoint_id: saved.map(|_| Uuid::nil()),
            checkpoint_saved_at: saved,
            checkpoint_generation: saved.map(|_| lost_generation),
            lost_at: "2026-11-07T15:05:00Z".parse().unwrap(),
            window,
        }
    }

    /// Loss 1 had no checkpoint, loss 2 restored one, loss 3 restarted in place: the
    /// notice and progress state the same three facts and the worst window.
    #[test]
    fn a_fold_covers_every_earlier_recovery_in_notice_and_progress() {
        let saved: At = "2026-11-07T15:03:04.805757Z".parse().unwrap();
        let fold = Fold::new(vec![
            reported(1, false, None, None),
            reported(2, false, Some(saved), Some(30)),
            reported(3, true, None, Some(0)),
        ])
        .unwrap();
        let notice = fold.notice("none", "Editing");
        assert!(
            notice.starts_with("System restarted this thread's environment after generation 3 (sandbox-3) stopped serving: sandbox deleted. This notice also covers the earlier losses of generations 1, 2.")
                && notice.contains("No code checkpoint was saved from the lost sandbox")
                && notice.contains("restored from the code checkpoint saved at 2026-11-07T15:03:04.805757Z (generation 2)")
                && notice.contains("restarted in place, so its files are kept")
                && notice.contains("Capture window: unknown")
                && notice.ends_with("Last recorded progress: Editing"),
            "{notice}"
        );
        assert_eq!(
            fold.progress(),
            "Delivery sandbox restarted in place after generation 3 stopped serving, following the earlier losses of generations 1, 2; a lost sandbox had no code checkpoint, so its files were not recovered; repositories were restored from the code checkpoint saved at 2026-11-07T15:03:04.805757Z, and work after it was not recovered; the restarted sandbox's files were kept. Capture window: unknown, because coding ran in the lost sandbox and no code checkpoint was saved from it; that does not meet the agreed 120s bound."
        );
        assert_eq!((fold.earlier(), fold.unrecovered()), (&[1, 2][..], true));
        assert_eq!(fold.restored().map(|r| r.saved_at), Some(saved));
    }

    #[test]
    fn a_silent_turn_does_not_ask_for_the_same_long_command_again() {
        let mut loss = reported(1, true, None, Some(0));
        loss.lost_reason = Some(stall::REASON.into());
        let notice = Fold::new(vec![loss]).unwrap().notice("none", "");
        assert!(notice.contains("Do not repeat a long silent command unchanged"));
        assert!(notice.contains("passing validation run recorded in this generation"));
    }

    #[test]
    fn a_single_recovery_covers_nothing_earlier() {
        let fold = Fold::new(vec![reported(4, false, None, Some(0))]).unwrap();
        assert!(!fold.notice("none", "").contains("This notice also covers"));
        assert!(
            fold.notice("none", "")
                .ends_with("Last recorded progress: none")
        );
        assert_eq!(
            fold.progress(),
            "Delivery sandbox replaced after provider-confirmed loss of generation 4; a lost sandbox had no code checkpoint, so its files were not recovered. Capture window: 0s of work could have been lost, within the agreed 120s bound."
        );
        assert!(Fold::new(Vec::new()).is_none());
        let one = Fold::new(vec![
            reported(5, false, None, Some(0)),
            reported(6, false, None, Some(0)),
        ])
        .unwrap();
        assert!(
            one.notice("none", "")
                .contains("also covers the earlier loss of generation 5.")
        );
    }

    /// The owner's report decides, never the sandbox's name alone.
    #[test]
    fn the_files_are_what_the_owner_reported() {
        let of = |disk: Value, sandbox: &str| {
            Files::reported(&json!({ "disk": disk }), "sandbox-1", sandbox)
        };
        let copied = json!({"origin":"copied","from":"sandbox-1"});
        assert_eq!(of(copied.clone(), "sandbox-2"), Files::Copied);
        assert_eq!(of(json!({"origin":"empty"}), "sandbox-2"), Files::Fresh);
        // The same sandbox kept its disk, however that disk once came to be.
        for disk in [copied, json!({"origin":"empty"}), Value::Null] {
            assert_eq!(of(disk, "sandbox-1"), Files::Kept);
        }
        // An older owner, a copy of another sandbox, and a disk the owner saw gone.
        for (disk, sandbox) in [
            (Value::Null, "sandbox-2"),
            (json!({"origin":"copied","from":"sandbox-0"}), "sandbox-2"),
            (json!({"origin":"copied","from":null}), "sandbox-2"),
            (json!({"origin":"unknown"}), "sandbox-2"),
            (json!({"origin":"unknown"}), "sandbox-1"),
        ] {
            assert_eq!(of(disk.clone(), sandbox), Files::Unknown, "{disk}");
        }
        for files in [Files::Kept, Files::Copied, Files::Fresh, Files::Unknown] {
            assert_eq!(Files::recorded(Some(files.as_str()), false), files);
        }
        assert_eq!(Files::recorded(None, true), Files::Kept);
        assert_eq!(Files::recorded(None, false), Files::Unknown);
    }

    /// Test cluster, 24 December 2026: a sandbox that ran out of memory moved up to Large
    /// with its files, and the agent was told that its files were not recovered.
    #[test]
    fn a_move_that_copied_the_files_says_that_they_are_there() {
        let copied = |moved| Reported {
            moved,
            files: Files::Copied,
            ..reported(1, false, None, Some(0))
        };
        let up = Fold::new(vec![Reported {
            lost_reason: Some("The sandbox ran out of memory and moves up to Large".into()),
            ..copied(false)
        }])
        .unwrap();
        let docker = Fold::new(vec![copied(true)]).unwrap();
        for fold in [&up, &docker] {
            let notice = fold.notice("none", "");
            assert!(
                notice.contains("The files under /sandbox were copied from the earlier sandbox")
                    && notice.contains("Do not do finished work again")
                    && !notice.contains("not recovered")
                    && !notice.contains("re-establish")
                    && !notice.contains("code checkpoint"),
                "{notice}"
            );
            assert_eq!(
                (fold.copied(), fold.unrecovered(), fold.unknown()),
                (true, false, false)
            );
        }
        assert!(up.notice("none", "").starts_with(
            "System moved this thread's environment to a new sandbox after generation 1 (sandbox-1) stopped serving: The sandbox ran out of memory and moves up to Large."
        ));
        assert_eq!(
            up.progress(),
            "Delivery sandbox moved to a new sandbox after generation 1; its files were copied to the new sandbox. Capture window: 0s of work could have been lost, within the agreed 120s bound."
        );
        assert_eq!(
            docker.progress(),
            "Delivery sandbox moved to Docker after generation 1; its files were copied to the new sandbox."
        );
    }

    /// Nobody told Studio what is on the disk: the agent looks before it does work again.
    #[test]
    fn files_nobody_knows_about_are_neither_lost_nor_kept() {
        let unknown = |restarted, window| Reported {
            files: Files::Unknown,
            ..reported(1, restarted, None, window)
        };
        for (restarted, window) in [(false, None), (true, None), (false, Some(0))] {
            let fold = Fold::new(vec![unknown(restarted, window)]).unwrap();
            let notice = fold.notice("none", "");
            assert!(
                notice.contains("System does not know if the files of the earlier sandbox are in this one. Look first:")
                    && !notice.contains("not recovered")
                    && !notice.contains("are kept")
                    && !notice.contains("were copied")
                    && !notice.contains("no code checkpoint was saved"),
                "{notice}"
            );
            assert!(
                fold.progress()
                    .contains("it is not known if the files of an earlier sandbox came along"),
                "{}",
                fold.progress()
            );
            assert_eq!((fold.unknown(), fold.unrecovered()), (true, false));
        }
    }

    /// A planned move to Docker by replacement is said as a move: the agent is still told
    /// its code continues from the checkpoint, but nothing calls it a loss.
    #[test]
    fn a_move_to_docker_is_said_as_a_move() {
        let saved: At = "2026-12-01T19:29:10Z".parse().unwrap();
        let moved = Reported {
            moved: true,
            lost_reason: Some("Docker requested; this sandbox cannot copy its workspace".into()),
            ..reported(1, false, Some(saved), Some(40))
        };
        let fold = Fold::new(vec![moved]).unwrap();
        assert_eq!(
            fold.progress(),
            "Delivery sandbox moved to Docker after generation 1; the code continues from the code checkpoint saved at 2026-12-01T19:29:10Z."
        );
        let notice = fold.notice("none", "");
        assert!(
            notice.starts_with("System moved this thread's environment to a Docker-capable sandbox after generation 1 (sandbox-1) as planned: Docker requested;")
                && notice.contains("restored from the code checkpoint saved at 2026-12-01T19:29:10Z (generation 1)"),
            "{notice}"
        );
        // A move that follows a real loss still reports that loss's window.
        let after_loss = Fold::new(vec![
            reported(1, false, None, None),
            Reported {
                moved: true,
                ..reported(2, false, Some(saved), Some(40))
            },
        ])
        .unwrap();
        assert_eq!(
            after_loss.progress(),
            "Delivery sandbox moved to Docker after generation 2, following the earlier loss of generation 1; a lost sandbox had no code checkpoint, so its files were not recovered; the code continues from the code checkpoint saved at 2026-12-01T19:29:10Z. Capture window: unknown, because coding ran in the lost sandbox and no code checkpoint was saved from it; that does not meet the agreed 120s bound."
        );
    }

    /// A move whose new sandbox found no machine ends, and the thread goes on in the
    /// sandbox it had: nothing says it moved, and the agent hears that Docker is not there.
    #[test]
    fn a_move_that_did_not_take_place_is_said_as_a_restart() {
        let back = Reported {
            move_ended: true,
            lost_reason: Some("Docker capability requested".into()),
            ..reported(4, true, None, Some(0))
        };
        let fold = Fold::new(vec![back]).unwrap();
        let notice = fold.notice("none", "");
        assert!(
            notice.starts_with("System restarted this thread's environment after generation 4 (sandbox-4) paused for a planned move: Docker capability requested.")
                && notice.contains("restarted in place, so its files are kept")
                && notice.contains("Do what you can without Docker")
                && !notice.contains("moved this thread's environment"),
            "{notice}"
        );
        assert_eq!(
            fold.progress(),
            "Delivery sandbox restarted in place after generation 4 stopped serving; the restarted sandbox's files were kept; its move to a sandbox that can run Docker did not take place. Capture window: 0s of work could have been lost, within the agreed 120s bound."
        );
    }

    #[test]
    fn a_move_keeps_its_trigger_in_one_bounded_line() {
        let reason = "Docker capability requested";
        let kept = with_trigger(reason, &json!({"trigger":"docker compose\nup  -d"}));
        assert_eq!(
            kept,
            "Docker capability requested Triggered by: docker compose up -d"
        );
        assert_eq!(trigger(&kept), Some("docker compose up -d"));
        assert_eq!(with_trigger(reason, &json!({})), reason);
        assert_eq!(with_trigger(reason, &json!({"trigger":"  "})), reason);
        assert_eq!(trigger(reason), None);
        let long = with_trigger(reason, &json!({"trigger":"x".repeat(500)}));
        assert_eq!(trigger(&long).unwrap().chars().count(), TRIGGER_CHARS);
    }

    #[test]
    fn only_a_docker_move_field_marks_a_move() {
        assert!(!moves_to_docker(&json!({"reason":"sandbox deleted"})).unwrap());
        assert!(!moves_to_docker(&json!({"move":null})).unwrap());
        assert!(moves_to_docker(&json!({"move":"docker"})).unwrap());
        assert!(moves_to_docker(&json!({"move":"kata"})).is_err());
        assert!(moves_to_docker(&json!({"move":true})).is_err());
    }
}
