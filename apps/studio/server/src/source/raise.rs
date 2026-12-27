//! A member raises a branch they pushed to Our Git as a change on a thread: a submission like
//! any other, recorded at the exact head, base and tree, that also names the branch. From
//! then on the change follows the branch (`source::follow`): each push moves it to the new
//! head. The branch stays the member's: Studio fetches it to review and merge the change, and
//! never writes to it or deletes it. When its base moves, approving it still merges the
//! approved head into the base as it is now, with a merge commit. Only a conflict with the
//! base holds it, until the member merges the base, resolves the conflicts and pushes.
use super::{
    RepositoryBinding, config::valid_branch, git::Checkout, landing::Landing, submissions,
};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;

/// What a member asks to raise: `branch` in `repository` at exactly `head_sha`, on `thread`.
/// `operation_id` names the raise, so a retry returns the same change. `title` is the change's
/// one-line summary, when the member gives one; without it the change is named by its commits.
/// `description` is its short Markdown description: given, it replaces the change's; absent,
/// the change keeps the one it has.
pub(super) struct Raise {
    pub(super) operation_id: Uuid,
    pub(super) thread_id: Uuid,
    pub(super) repository_id: Uuid,
    pub(super) branch: String,
    pub(super) head_sha: String,
    pub(super) title: Option<String>,
    pub(super) description: Option<String>,
    /// Media already on the thread to show on the change as its evidence, in this raise.
    pub(super) media: Vec<Uuid>,
}

/// The most media a raise shows on its change.
const MEDIA_MAX: usize = 16;

/// The longest title a change keeps, as its commit subject is kept.
const TITLE_MAX: usize = 200;

/// The member's title as the change keeps it: one trimmed line of at most [`TITLE_MAX`]
/// characters, with an isolated `+` read as a space. None when they gave none.
pub(super) fn title(title: Option<&str>) -> AppResult<Option<String>> {
    let Some(title) = title.map(str::trim).filter(|title| !title.is_empty()) else {
        return Ok(None);
    };
    if title.chars().count() > TITLE_MAX || title.chars().any(char::is_control) {
        return Err(AppError::Invalid(format!(
            "Give title as one line of up to {TITLE_MAX} characters."
        )));
    }
    let title = super::change_title::raiser_words(title);
    Ok((!title.is_empty()).then_some(title))
}

/// The longest description a change keeps.
pub(crate) const DESCRIPTION_MAX: usize = 1000;

/// The member's description as the change keeps it: trimmed Markdown of at most
/// [`DESCRIPTION_MAX`] characters. None when they gave none.
pub(crate) fn description(description: Option<&str>) -> AppResult<Option<String>> {
    let Some(description) = description.map(str::trim).filter(|text| !text.is_empty()) else {
        return Ok(None);
    };
    if description.chars().count() > DESCRIPTION_MAX || description.contains('\0') {
        return Err(AppError::Invalid(format!(
            "Give the description as text of up to {DESCRIPTION_MAX} characters: what changed, why, and how it was checked."
        )));
    }
    Ok(Some(description.to_owned()))
}

/// The blocker of a raised change that conflicts with its base: Studio does not write to the
/// branch (decision ee25dd77, rule 3.5), so the member resolves the conflicts. `paths` are the
/// conflicting files when the read found them.
pub(crate) fn held_blocker(branch: &str, base_branch: &str, paths: &[String]) -> String {
    let conflicts = match paths.is_empty() {
        true => format!("{branch} conflicts with {base_branch}."),
        false => format!(
            "{branch} conflicts with {base_branch} in {}.",
            super::landing::listed(paths)
        ),
    };
    format!(
        "{conflicts} Merge {base_branch} into {branch}, resolve the conflicts, and push: the change follows the branch."
    )
}

/// The blocker of a raised change whose branch is gone, or moved to a head the change could
/// not follow (one with no commits beyond its base): a change follows its branch otherwise.
pub(crate) fn moved_blocker(branch: &str) -> String {
    format!(
        "{branch} is not at the head this change was raised at. Push {branch} again, then raise it again."
    )
}

/// The refusal to approve a raised change that is held.
pub(super) fn held(branch: &str, base_branch: &str) -> AppError {
    refused(
        format!("{branch} conflicts with {base_branch}, so this change is held."),
        held_blocker(branch, base_branch, &[]),
    )
}

fn refused(message: String, recovery: String) -> AppError {
    AppError::ConflictWithRecovery { message, recovery }
}

/// Why the branch can't be raised as it is named, if it can't: each refusal names the one
/// next step.
fn check_branch(branch: &str, base_branch: Option<&str>) -> Option<AppError> {
    if branch.starts_with("threads/") {
        return Some(refused(
            format!("{branch} is a delivery sandbox’s branch, so it can’t be raised as your change."),
            "Push your work to a branch of your own, such as <your-name>/<topic>, and raise that branch.".into(),
        ));
    }
    if !valid_branch(branch) {
        return Some(refused(
            format!("{branch} is not a branch name Studio can raise."),
            "Push your work to a branch named with letters, digits, '-', '_', '.' and '/', then raise that branch.".into(),
        ));
    }
    if Some(branch) == base_branch {
        return Some(refused(
            format!("{branch} is the base branch, so it can’t be raised as a change to itself."),
            "Push your work to a branch of your own and raise that branch.".into(),
        ));
    }
    None
}

/// Raise `raise.branch` at `raise.head_sha` as a change on `raise.thread_id`, as `actor`, who
/// needs to read the thread and to hold Write Git on the project and on the repository.
/// Returns the submission's id. Raising the same branch again on the same thread, while its
/// change is open, freezes that change again at the new head and drops an approval of the
/// earlier head.
pub(super) async fn raise_as(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    raise: Raise,
) -> AppResult<Uuid> {
    state.authz.check(actor, org, project, "git_write").await?;
    state
        .authz
        .check(actor, org, raise.thread_id, "read")
        .await?;
    let thread: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM resources WHERE id=$1 AND project_id=$2 AND org_id=$3 AND kind='thread'",
    )
    .bind(raise.thread_id)
    .bind(project)
    .bind(org)
    .fetch_optional(&state.pool)
    .await?;
    thread.ok_or(AppError::NotFound)?;
    if !matches!(raise.head_sha.len(), 40 | 64)
        || !raise.head_sha.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(AppError::Invalid(
            "Give head as the full commit id of the branch you pushed.".into(),
        ));
    }
    if let Some(refusal) = check_branch(&raise.branch, None) {
        return Err(refusal);
    }
    let title = title(raise.title.as_deref())?;
    let description = description(raise.description.as_deref())?;
    let binding = submissions::project_repository(state, org, project, raise.repository_id)
        .await?
        .ok_or_else(|| {
            refused(
                "This project has no Our Git repository with that id.".into(),
                "Read source for the project's repositories, and raise the branch with the repositoryId of the one you pushed to.".into(),
            )
        })?;
    if let Some(refusal) = check_branch(&raise.branch, Some(&binding.base_branch)) {
        return Err(refusal);
    }
    super::require_repository_access(state, actor, org, project, &binding, "git_write").await?;
    if let Some(id) = replayed(state, project, &raise).await? {
        return Ok(id);
    }
    let others =
        super::changes::our_git::others(state, raise.thread_id, raise.repository_id, &raise.branch)
            .await?;
    let frozen = freeze(state, &binding, &raise, &others, title.as_deref()).await?;
    evidence_refusal(state, project, &raise, &frozen, description.as_deref()).await?;
    let id = record(
        state,
        actor,
        org,
        project,
        &binding,
        &raise,
        title.is_some(),
        description.as_deref(),
        frozen,
    )
    .await?;
    // The thread's walkthrough is the change's evidence too.
    crate::team_work::screenshot::to_submission(state, actor, id).await;
    show_evidence(
        state,
        actor,
        &format!("submission:{id}"),
        None,
        &raise.media,
    )
    .await?;
    Ok(id)
}

/// Refuses the one raise the evidence check refuses (`evidence_check::refusal`): screens
/// changed, and neither this raise, the branch's open change nor its description brings
/// evidence.
async fn evidence_refusal(
    state: &AppState,
    project: Uuid,
    raise: &Raise,
    frozen: &Frozen,
    description: Option<&str>,
) -> AppResult<()> {
    let files = frozen
        .file_stats
        .as_ref()
        .and_then(|stats| stats["files"].as_array().cloned())
        .unwrap_or_default();
    let paths: Vec<&str> = files
        .iter()
        .filter_map(|file| file["path"].as_str())
        .collect();
    let open: Option<(Uuid, Option<String>)> = sqlx::query_as("SELECT id,description FROM source_submissions WHERE thread_id=$1 AND project_id=$2 AND repository_id=$3 AND source_branch=$4 AND state IN ('pending','held','approved') ORDER BY created_at DESC LIMIT 1")
        .bind(raise.thread_id).bind(project).bind(raise.repository_id).bind(&raise.branch)
        .fetch_optional(&state.pool).await?;
    let items = match &open {
        Some((id, _)) => super::evidence_check::items_on(state, &format!("submission:{id}")).await,
        None => 0,
    };
    // A raise without a description keeps the change's own.
    let kept = open.and_then(|(_, kept)| kept);
    let description = description.or(kept.as_deref());
    super::evidence_check::refusal(&paths, raise.media.len(), items, description)
}

/// Shows each of `media` on the raised change `change_id` as `actor`. An item they cannot show is
/// refused with its reason; the change is already raised, so raising again shows the rest.
pub(crate) async fn show_evidence(
    state: &AppState,
    actor: Uuid,
    change_id: &str,
    head_sha: Option<&str>,
    media: &[Uuid],
) -> AppResult<()> {
    for item in media.iter().take(MEDIA_MAX) {
        let mut target = crate::media::Target::new(
            crate::media::TargetRef::Change(change_id.to_owned()),
            crate::media::Source::Upload,
        );
        target.head_sha = head_sha.map(str::to_owned);
        crate::media::attach(state, actor, *item, target)
            .await
            .map_err(|error| match error {
                AppError::NotFound => AppError::Invalid(format!(
                    "The change was raised, but media {item} is not one you can show on it. Use ids from the thread's media, then raise again."
                )),
                other => other,
            })?;
    }
    Ok(())
}

/// The change this raise already made, when its operation was recorded before.
async fn replayed(state: &AppState, project: Uuid, raise: &Raise) -> AppResult<Option<Uuid>> {
    let row = sqlx::query(
        "SELECT project_id,thread_id,repository_id,source_branch FROM source_submissions WHERE id=$1",
    )
    .bind(raise.operation_id)
    .fetch_optional(&state.pool)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let same = row.get::<Uuid, _>("project_id") == project
        && row.get::<Uuid, _>("thread_id") == raise.thread_id
        && row.get::<Uuid, _>("repository_id") == raise.repository_id
        && row.get::<Option<String>, _>("source_branch").as_deref() == Some(&raise.branch);
    match same {
        true => Ok(Some(raise.operation_id)),
        false => Err(AppError::Conflict(
            "This key was used for another change. Use a new key.".into(),
        )),
    }
}

/// The exact commits a raise freezes.
pub(super) struct Frozen {
    pub(super) base: String,
    pub(super) head: String,
    pub(super) tree: String,
    pub(super) state: &'static str,
    pub(super) file_stats: Option<serde_json::Value>,
}

/// Read the branch and its base from Our Git, and check the branch is still at the head the
/// member named and holds commits beyond the base. `others` is what the thread's other raised
/// changes hold, so the change is named by its own commits (`kept_stats`).
async fn freeze(
    app: &AppState,
    binding: &RepositoryBinding,
    raise: &Raise,
    others: &super::changes::our_git::Others,
    title: Option<&str>,
) -> AppResult<Frozen> {
    let branch = &raise.branch;
    let checkout = Checkout::fetch_if_exists(
        binding.remote.as_deref().ok_or(AppError::Forbidden)?,
        &binding.base_branch,
        branch,
    )
    .await?
    .ok_or_else(|| {
        refused(
            format!("{branch} is not in {} on Our Git.", binding.full_name),
            format!("Push {branch} to Our Git, then raise it again."),
        )
    })?;
    let base = checkout
        .run(&["rev-parse", "refs/heads/base"], None, None)
        .await?;
    let head = checkout
        .run(&["rev-parse", "refs/heads/submission"], None, None)
        .await?;
    if head != raise.head_sha {
        return Err(refused(
            format!("{branch} is now at {head}, not at the commit you named."),
            format!("Read the head of {branch} again, and raise it at that commit."),
        ));
    }
    freeze_in(app, binding, branch, &checkout, (base, head), others, title).await
}

/// Freeze `branch` at `head` against its base at `base`, from a `checkout` of both: the state
/// the change takes (pending, or held on a conflict), its tree, counts and kept patch. A head
/// the base already contains, or that is the base, is refused: there is nothing to merge.
pub(super) async fn freeze_in(
    app: &AppState,
    binding: &RepositoryBinding,
    branch: &str,
    checkout: &Checkout,
    (base, head): (String, String),
    others: &super::changes::our_git::Others,
    title: Option<&str>,
) -> AppResult<Frozen> {
    let no_commits = || {
        refused(
            format!("{branch} has no commits beyond {}.", binding.base_branch),
            format!("Commit your change on {branch}, push it, and raise it again."),
        )
    };
    if head == base {
        return Err(no_commits());
    }
    // A branch behind its base is pending all the same when the two merge cleanly: approving
    // it merges the head into the base as it is then. Only a conflict holds it.
    let landed = super::landing::landing(checkout, &base, &head).await;
    let kept_landing = landed.as_ref().ok().cloned();
    let (state, conflicts) = match landed {
        Ok(Landing::Tree(_)) => ("pending", Vec::new()),
        Ok(Landing::Conflict(paths)) => ("held", paths),
        // The base already contains the whole branch: there is nothing to merge.
        Ok(Landing::Merged) => return Err(no_commits()),
        Err(_) => {
            return Err(AppError::Conflict(
                "Our Git could not be read. Raise the branch again.".into(),
            ));
        }
    };
    let tree = checkout
        .run(&["rev-parse", &format!("{head}^{{tree}}")], None, None)
        .await?;
    // The counts and the summary the thread page shows, kept now for a held change too: it
    // waits for its member, so nothing reads it again. A count that fails is read later.
    // A held change keeps its conflicting files, so its reads name them (`file_stats.conflicts`).
    let file_stats = super::changes::our_git::kept_stats(checkout, &base, &head, others, title)
        .await
        .ok()
        .map(|mut stats| {
            if !conflicts.is_empty() {
                stats["conflicts"] = serde_json::json!(conflicts);
            }
            stats
        });
    // The review's patch and merge check too, so opening the change downloads nothing.
    let files = file_stats.as_ref().and_then(|stats| {
        serde_json::from_value::<Vec<serde_json::Value>>(stats["files"].clone()).ok()
    });
    super::changes::our_git::patch::keep_from(
        app,
        checkout,
        &binding.repository_id,
        (&base, &head),
        files,
        kept_landing.as_ref(),
    )
    .await;
    Ok(Frozen {
        base,
        head,
        tree,
        state,
        file_stats,
    })
}

/// Record the frozen change: the open change of this branch frozen again, or a new one.
/// `titled` says the member gave the change a title in this raise; `description` replaces the
/// change's description when given.
#[allow(clippy::too_many_arguments)]
async fn record(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    binding: &RepositoryBinding,
    raise: &Raise,
    titled: bool,
    description: Option<&str>,
    frozen: Frozen,
) -> AppResult<Uuid> {
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, actor, org, project, "git_write")
        .await?;
    super::require_repository_access_in(state, &mut tx, actor, org, project, binding, "git_write")
        .await?;
    submissions::require_live(&mut tx, org, project, binding).await?;
    // An approved change that has no merge commit yet is still this branch's open change: the
    // merge worker locks it the same way, so a new head reaches it before or after its merge.
    let open: Option<(Uuid, String, String, bool)> = sqlx::query_as("SELECT id,state,head_sha,merge_sha IS NOT NULL FROM source_submissions WHERE thread_id=$1 AND project_id=$2 AND repository_id=$3 AND source_branch=$4 AND state IN ('pending','held','approved') ORDER BY created_at DESC LIMIT 1 FOR UPDATE")
        .bind(raise.thread_id).bind(project).bind(raise.repository_id).bind(&raise.branch)
        .fetch_optional(&mut *tx).await?;
    let id = match open {
        // The same head again keeps the change and an approval of it. It names the change again:
        // by the title given now, else by its commits unless a member titled it before.
        Some((id, _, head, _)) if head == frozen.head => {
            if frozen.file_stats.is_some() {
                sqlx::query("UPDATE source_submissions SET file_stats=$2 WHERE id=$1 AND ($3 OR file_stats IS NULL OR COALESCE(file_stats->>'subjectFrom','')<>$4)")
                    .bind(id).bind(&frozen.file_stats).bind(titled)
                    .bind(super::changes::our_git::RAISER)
                    .execute(&mut *tx).await?;
            }
            if let Some(description) = description {
                sqlx::query(
                    "UPDATE source_submissions SET description=$2,updated_at=now() WHERE id=$1",
                )
                .bind(id)
                .bind(description)
                .execute(&mut *tx)
                .await?;
            }
            id
        }
        Some((_, recorded, _, true)) if recorded == "approved" => {
            return Err(refused(
                format!("The change of {} is merging now.", raise.branch),
                "Read the change again. Once it is merged, raise the new commits as a new change."
                    .into(),
            ));
        }
        Some((id, _, _, _)) => {
            sqlx::query("UPDATE source_submissions SET head_pushed_at=CASE WHEN head_sha<>$3 THEN now() ELSE head_pushed_at END,base_sha=$2,head_sha=$3,tree_sha=$4,state=$5,file_stats=$6,merge_sha=NULL,approved_by=NULL,approved_at=NULL,requested_by=$7,description=COALESCE($8,description),updated_at=now() WHERE id=$1")
                .bind(id).bind(&frozen.base).bind(&frozen.head).bind(&frozen.tree)
                .bind(frozen.state).bind(&frozen.file_stats).bind(actor).bind(description)
                .execute(&mut *tx).await?;
            id
        }
        None => {
            let inserted = sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by,state,file_stats,source_branch,description) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) ON CONFLICT DO NOTHING")
                .bind(raise.operation_id).bind(project).bind(raise.thread_id).bind(raise.repository_id)
                .bind(&frozen.base).bind(&frozen.head).bind(&frozen.tree).bind(actor)
                .bind(frozen.state).bind(&frozen.file_stats).bind(&raise.branch).bind(description)
                .execute(&mut *tx).await?;
            if inserted.rows_affected() == 0 {
                // Another raise of this branch, or of this key, won the race.
                return Err(AppError::Conflict(
                    "This branch was raised at the same time. Read the thread's changes, then raise it again if it is still needed.".into(),
                ));
            }
            raise.operation_id
        }
    };
    // Once per head: raising the same head again records nothing new.
    crate::thread_conversation::record_change(&mut tx, id, "raised", Some(actor)).await?;
    crate::authz::Authorization::audit_in_tx(
        &mut tx,
        org,
        actor,
        project,
        "source.raise",
        json!({"submissionId":id,"threadId":raise.thread_id,"repositoryId":raise.repository_id,"branch":raise.branch,"headSha":frozen.head}),
    )
    .await?;
    tx.commit().await?;
    super::export::wake();
    crate::chat::unfurl::mark_dirty(&state.pool, "change", id).await;
    crate::chat::unfurl::mark_dirty(&state.pool, "thread", raise.thread_id).await;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each refusal of a branch name says what to push instead.
    #[test]
    fn a_branch_that_cannot_be_raised_names_the_next_step() {
        let recovery = |branch: &str, base: Option<&str>| match check_branch(branch, base) {
            Some(AppError::ConflictWithRecovery { recovery, .. }) => Some(recovery),
            _ => None,
        };
        assert!(recovery("threads/7f1c", None).is_some_and(|r| r.contains("branch of your own")));
        assert!(recovery("-x", None).is_some_and(|r| r.contains("Push your work")));
        assert!(recovery("main", Some("main")).is_some_and(|r| r.contains("branch of your own")));
        assert!(recovery("max/pc1", Some("main")).is_none());
    }

    #[test]
    fn a_title_is_one_line_of_up_to_200_characters() {
        assert_eq!(title(None).unwrap(), None);
        assert_eq!(title(Some("  ")).unwrap(), None);
        assert_eq!(
            title(Some("  Media upload links \t")).unwrap().as_deref(),
            Some("Media upload links")
        );
        assert!(title(Some(&"a".repeat(200))).unwrap().is_some());
        assert!(title(Some(&"a".repeat(201))).is_err());
        assert!(title(Some("first\nsecond")).is_err());
    }

    #[test]
    fn a_raisers_title_keeps_spaces_where_an_isolated_plus_was() {
        assert_eq!(
            title(Some("Claim+page+goes")).unwrap().as_deref(),
            Some("Claim page goes")
        );
        assert_eq!(title(Some("C++")).unwrap().as_deref(), Some("C++"));
        assert_eq!(title(Some("+")).unwrap(), None);
    }

    #[test]
    fn a_description_is_markdown_of_up_to_1000_characters() {
        assert_eq!(description(None).unwrap(), None);
        assert_eq!(description(Some(" \n ")).unwrap(), None);
        assert_eq!(
            description(Some("  What changed.\n\nWhy.  "))
                .unwrap()
                .as_deref(),
            Some("What changed.\n\nWhy.")
        );
        assert!(description(Some(&"é".repeat(1000))).unwrap().is_some());
        assert!(description(Some(&"a".repeat(1001))).is_err());
    }

    #[test]
    fn a_held_raised_change_names_the_conflicts_and_the_merge_to_do() {
        assert_eq!(
            held_blocker("max/pc1", "main", &[]),
            "max/pc1 conflicts with main. Merge main into max/pc1, resolve the conflicts, and push: the change follows the branch."
        );
        assert_eq!(
            held_blocker("max/pc1", "main", &["a.rs".into(), "b.rs".into()]),
            "max/pc1 conflicts with main in a.rs, b.rs. Merge main into max/pc1, resolve the conflicts, and push: the change follows the branch."
        );
    }
}
