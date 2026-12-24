//! `read source`, and `read`/`update source/repositories`: the person picks their
//! project's GitHub repositories and base branches from their agent. Choosing repositories
//! takes Merge Git on the project, like the Source settings page, so, like a person's own
//! decision, it runs under the member's own authority rather than the grant's project
//! ceiling, and only ever for the grant's own project. Connecting GitHub installations and
//! exporting stay with an organization admin (`manage_org`).
use crate::{
    AppState,
    agent_access::Grant,
    error::{AppError, AppResult},
    github::{
        GitHubApp,
        app::Repository,
        repositories::{Reachable, UnreachableAccount, reachable},
    },
    source::github::{MAX_PROJECT_REPOSITORIES, Selected, save},
};
use serde_json::{Value, json};
use studio_core::PRODUCT_NAME;

pub const READINESS_OPERATION: &str = "source.get";
pub const LIST_OPERATION: &str = "source.repositories";
pub const SELECT_OPERATION: &str = "source.select";

/// Whose Source a read or save is for: the member, their organization and the project.
/// System MCP takes it from the grant; Chief from its conversation (`intelligence::source`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Member {
    pub actor_id: uuid::Uuid,
    pub org_id: uuid::Uuid,
    pub project_id: uuid::Uuid,
}

impl From<&Grant> for Member {
    fn from(grant: &Grant) -> Self {
        Self {
            actor_id: grant.actor_id,
            org_id: grant.org_id,
            project_id: grant.project_id,
        }
    }
}

/// After the grant guard closes, re-read `manage_org` only to choose recovery for a
/// GitHub-reach refusal. If the role read fails, use non-admin recovery.
pub(super) async fn settled<Read, Admin>(
    call: &super::tools::Call,
    outcome: AppResult<Value>,
    pool: &sqlx::PgPool,
    member: (uuid::Uuid, uuid::Uuid),
    read_admin: Read,
) -> Result<Value, Value>
where
    Read: FnOnce() -> Admin + Send,
    Admin: Future<Output = AppResult<bool>> + Send,
{
    let admin = if matches!(&outcome, Err(AppError::SourceGitHubReach(_))) {
        read_admin().await.unwrap_or(false)
    } else {
        false
    };
    with_recovery(call, outcome, pool, member, admin)
        .await
        .unwrap_or_else(|error| super::tools::settle(call, Err(error)))
}

/// Observe the same browser and device authorization owner as Source reads. `admin` is the
/// caller's own `manage_org`, as in [`readiness_as`]: a member who is not an admin is given
/// their own steps, never an admin's.
pub(super) async fn with_recovery(
    call: &super::tools::Call,
    outcome: AppResult<Value>,
    pool: &sqlx::PgPool,
    member: (uuid::Uuid, uuid::Uuid),
    admin: bool,
) -> AppResult<Result<Value, Value>> {
    let mut progress = json!({});
    if matches!(&outcome, Err(AppError::SourceGitHubReach(_))) {
        let connected: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM github_installations WHERE org_id=$1)")
                .bind(member.0)
                .fetch_one(pool)
                .await?;
        progress = json!({"provider": "github", "githubConnected": connected});
        if admin {
            crate::source::readiness::with_connect_link(pool, member.0, member.1, &mut progress)
                .await?;
        } else {
            crate::source::readiness::with_device_progress(pool, member.0, member.1, &mut progress)
                .await?;
        }
    }
    Ok(settle_with_recovery(call, outcome, &progress, admin))
}

/// Settle the Source result before its typed refusal cause is lost to serialization.
fn settle_with_recovery(
    call: &super::tools::Call,
    outcome: AppResult<Value>,
    progress: &Value,
    admin: bool,
) -> Result<Value, Value> {
    let reach_reason = match &outcome {
        Err(AppError::SourceGitHubReach(reason)) => Some(reason.clone()),
        _ => None,
    };
    super::tools::settle(call, outcome).map_err(|mut refused| {
        if refused["error"]["status"] == 400 {
            refused["error"]["nextStep"] = json!({
                "actor": "bot", "tool": "read", "path": "source/repositories",
            });
            if let Some(reason) = &reach_reason {
                let recovery =
                    crate::source::readiness::github_pending_step(progress, admin, reason);
                refused["error"]["refreshStep"] = recovery.step;
                refused["error"]["message"] = json!(recovery.advice);
                for field in [
                    "githubConnectLink",
                    "githubDeviceCode",
                    "githubDeviceDetail",
                    "codeExpiresAt",
                ] {
                    if let Some(value) = progress.get(field) {
                        refused["error"][field] = value.clone();
                    }
                }
            }
        }
        refused
    })
}

pub(super) async fn execute(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    args: &Value,
) -> AppResult<Value> {
    match GitHubApp::current().await {
        Ok(app) => execute_with(state, Ok(&app), grant, operation, args).await,
        Err(error) => execute_with(state, Err(error), grant, operation, args).await,
    }
}

/// [`execute`] against `app`, the App configured for this Studio, or why there is none.
async fn execute_with(
    state: &AppState,
    app: AppResult<&GitHubApp>,
    grant: &Grant,
    operation: &str,
    args: &Value,
) -> AppResult<Value> {
    let admin = is_admin(state, grant).await?;
    let manages = manages_source(state, grant).await?;
    if operation == READINESS_OPERATION {
        // The account linked before waiting, so a link that lands meanwhile names the
        // account it replaced: another GitHub user, not a renamed login.
        let mut before = None;
        if args["wait"] == "github" {
            before = crate::github::linked_account(&state.pool, grant.actor_id).await?;
            crate::github::device::until_settled(state, grant.org_id, grant.actor_id).await?;
        }
        // Only an administrator can read exports, so only an administrator can wait for one.
        if args["wait"] == "export" && admin {
            super::source_export::wait(state, grant, args).await?;
        }
        let mut result = readiness_as(
            state,
            Member::from(grant),
            admin,
            manages,
            &app,
            None,
            args[crate::source::readiness::SIGN_IN_BY_CARD] == true,
        )
        .await?;
        if let Some((previous_id, previous)) = before {
            let now = crate::github::linked_account(&state.pool, grant.actor_id).await?;
            if now.is_some_and(|(id, _)| id != previous_id) {
                result["githubPreviousLogin"] = json!(previous);
            }
        }
        return Ok(result);
    }
    repositories_as(
        state,
        app,
        Member::from(grant),
        admin,
        manages,
        operation,
        args,
    )
    .await
}

/// Chief's `read source`, `read source/repositories` and `update source/repositories` for
/// `member`, with the same checks as System MCP. It never waits for GitHub or an export.
pub(crate) async fn for_member(
    state: &AppState,
    member: Member,
    operation: &str,
    args: &Value,
) -> AppResult<Value> {
    let admin = is_admin_member(state, member).await?;
    let manages = manages_member_source(state, member).await?;
    match GitHubApp::current().await {
        Ok(app) if operation == READINESS_OPERATION => {
            readiness_as(state, member, admin, manages, &Ok(&app), None, false).await
        }
        Err(error) if operation == READINESS_OPERATION => {
            readiness_as(state, member, admin, manages, &Err(error), None, false).await
        }
        Ok(app) => repositories_as(state, Ok(&app), member, admin, manages, operation, args).await,
        Err(error) => {
            repositories_as(state, Err(error), member, admin, manages, operation, args).await
        }
    }
}

/// `read source/repositories` (`LIST_OPERATION`) or `update source/repositories`
/// (`SELECT_OPERATION`) for `member`. Both take their own Merge Git on the project.
async fn repositories_as(
    state: &AppState,
    app: AppResult<&GitHubApp>,
    member: Member,
    admin: bool,
    manages: bool,
    operation: &str,
    args: &Value,
) -> AppResult<Value> {
    if !manages {
        return Err(AppError::Forbidden);
    }
    let reached = granted(state, &app, member).await?;
    let available = &reached.all;
    let unreachable = &reached.unreachable;
    let must_link = reached.must_link;
    if operation == SELECT_OPERATION {
        // GitHub only: choosing GitHub repositories here would silently switch a project off
        // its Our Git source, so that switch stays a deliberate step in Studio.
        let current =
            readiness_as(state, member, admin, manages, &app, Some(&reached), false).await?;
        if current["provider"] == "our_git" {
            return Err(AppError::Conflict(format!(
                "This project uses Our Git. Switching it to GitHub is done in {PRODUCT_NAME} at {}, not here.",
                current["studioUrl"].as_str().unwrap_or_default()
            )));
        }
        let picks = parse(args["body"].as_str().unwrap_or_default())?;
        // Existing binders stay; naming a row whose binder is gone claims it after push checks.
        let current: Vec<Selection> = sqlx::query_as(
            "SELECT repository_id,COALESCE(base_branch,default_branch),full_name,installation_id FROM project_repositories WHERE project_id=$1 AND org_id=$2",
        )
        .bind(member.project_id)
        .bind(member.org_id)
        .fetch_all(&state.pool)
        .await?;
        let kept = current
            .iter()
            .filter(|(id, ..)| !available.iter().any(|(_, _, repo)| repo.id as i64 == *id))
            .map(|(id, branch, name, installation)| {
                let repo = Repository {
                    id: *id as u64,
                    full_name: name.clone(),
                    default_branch: branch.clone(),
                    private: true,
                };
                (*installation, String::new(), repo)
            });
        let candidates: Vec<_> = available.iter().cloned().chain(kept).collect();
        let chosen = resolve(&picks, &candidates, must_link, unreachable)?;
        save(
            state,
            member.actor_id,
            member.org_id,
            member.project_id,
            chosen,
        )
        .await?;
    }
    let selected: Vec<Selection> = sqlx::query_as(
        "SELECT repository_id,COALESCE(base_branch,default_branch),full_name,installation_id FROM project_repositories WHERE project_id=$1 AND org_id=$2",
    )
    .bind(member.project_id)
    .bind(member.org_id)
    .fetch_all(&state.pool)
    .await?;
    let repositories: Vec<Value> = available
        .iter()
        .map(|(installation, account, repo)| {
            let base = selected
                .iter()
                .find(|(id, ..)| *id == repo.id as i64)
                .map(|(_, branch, ..)| branch);
            json!({
                "fullName": repo.full_name,
                "account": account,
                "installationId": installation,
                "defaultBranch": repo.default_branch,
                "private": repo.private,
                "selected": base.is_some(),
                "baseBranch": base,
            })
        })
        .collect();
    let mut result =
        readiness_as(state, member, admin, manages, &app, Some(&reached), false).await?;
    result["available"] = json!(repositories);
    // Reach is what GitHub listed for the member when they last connected.
    let recovery = crate::source::readiness::github_pending_step(
        &result,
        admin,
        if must_link {
            "member_not_authorized"
        } else {
            "refresh"
        },
    );
    result["availableNote"] = json!(recovery.advice);
    result["refreshStep"] = recovery.step;
    if must_link {
        result["mustConnectGitHub"] = json!(true);
        result["connectStep"] = result["availableNote"].clone();
    }
    result["unreachableAccounts"] = json!(
        unreachable
            .iter()
            .map(|account| json!({
                "installationId": account.installation_id,
                "account": account.account,
                "reason": account.reason,
                "retryable": account.retryable,
                "nextStep": if account.retryable || account.reason == "installation_not_connected" || account.reason == "installation_gone" {
                    crate::source::readiness::github_pending_step(&result, admin, account.reason).step
                } else if account.reason == "sandbox_contract_mismatch" {
                    json!({"actor": "operator", "action": "check_studio_sandbox_access_compatibility", "readAfter": "source/repositories"})
                } else {
                    json!({"actor": "installation_admin", "action": "check_github_access", "readAfter": "source/repositories"})
                },
            }))
            .collect::<Vec<_>>()
    );
    result["repositoriesComplete"] = json!(unreachable.is_empty());
    // Starting fresh: where the person creates an empty repository on each connected
    // account, and where they share it with the App when the App sees chosen repositories only.
    let mut connected = crate::github::repositories::installations(state, member.org_id).await?;
    // An account installed again keeps its old row too; one link per account is enough.
    connected.dedup_by(|a, b| a.1.eq_ignore_ascii_case(&b.1));
    result["newRepository"] = json!(match &app {
        Ok(app) => connected
            .iter()
            .map(|(id, login, _)| json!({
                "account": login,
                "installationId": id,
                "createUrl": app.new_repository_url(login),
                "shareWithAppUrl": app.install_url(),
            }))
            .collect::<Vec<_>>(),
        Err(_) => Vec::new(),
    });
    // Sandbox access lists what the member reached at their last authorization, plus
    // repositories added since where GitHub confirms they can push. Older sandbox access,
    // or a repository past its check limit, still needs this new authorization.
    // Only for a member already authorized with nothing pending: never restart an attempt.
    result["newRepositoryRefresh"] = if admin
        && result["githubMemberAuthorized"] == true
        && result["githubDeviceCode"] != "waiting"
        && !must_link
    {
        json!({
            "actor": "organization_admin", "tool": "update", "path": "github/installations",
            "browserAction": "userCode_with_verificationUri_if_returned_otherwise_redirectUrl",
            "readAfter": "source/repositories",
        })
    } else {
        Value::Null
    };
    Ok(result)
}

/// `read source` for the grant's member, as `read /` also shows it.
pub(super) async fn readiness(state: &AppState, grant: &Grant) -> AppResult<Value> {
    for_member(
        state,
        Member::from(grant),
        READINESS_OPERATION,
        &Value::Null,
    )
    .await
}

/// A repository the member reads, with its `provider`, `repositoryId` and `cloneUrl`.
fn member_repository(
    origin: &str,
    github_web: &str,
    source: &crate::source::ProjectSource,
) -> Value {
    let binding = &source.binding;
    let (provider, clone_url) = match binding.provider {
        crate::source::Provider::OurGit => (
            "our_git",
            crate::source::readiness::clone_url(origin, &binding.full_name),
        ),
        crate::source::Provider::Github => (
            "github",
            crate::source::readiness::external_clone_url(github_web, &binding.full_name),
        ),
    };
    json!({
        "fullName": binding.full_name,
        "baseBranch": binding.base_branch,
        "provider": provider,
        "repositoryId": binding.repository_id,
        "cloneUrl": clone_url,
    })
}

/// The member's own `manage_org`, not the grant's project ceiling.
pub(super) async fn is_admin(state: &AppState, grant: &Grant) -> AppResult<bool> {
    is_admin_member(state, Member::from(grant)).await
}

async fn is_admin_member(state: &AppState, member: Member) -> AppResult<bool> {
    match state
        .authz
        .check(member.actor_id, member.org_id, member.org_id, "manage_org")
        .await
    {
        Ok(_) => Ok(true),
        Err(AppError::Forbidden | AppError::NotFound) => Ok(false),
        Err(other) => Err(other),
    }
}

/// The member's own Merge Git on the grant's project: whether they choose and create its
/// repositories, as the Source settings page allows. Not the grant's project ceiling.
pub(super) async fn manages_source(state: &AppState, grant: &Grant) -> AppResult<bool> {
    manages_member_source(state, Member::from(grant)).await
}

async fn manages_member_source(state: &AppState, member: Member) -> AppResult<bool> {
    match state
        .authz
        .check(
            member.actor_id,
            member.org_id,
            member.project_id,
            "git_merge",
        )
        .await
    {
        Ok(_) => Ok(true),
        Err(AppError::Forbidden | AppError::NotFound) => Ok(false),
        Err(other) => Err(other),
    }
}

/// `admin`: the member's own `manage_org`, which also shows exports, connect links and
/// installation steps. `manages`: their Merge Git on the project, which is `canConfigure`.
async fn readiness_as(
    state: &AppState,
    member: Member,
    admin: bool,
    manages: bool,
    app: &AppResult<&GitHubApp>,
    reached: Option<&Reachable>,
    card: bool,
) -> AppResult<Value> {
    let mut result = crate::source::readiness::delivery(
        &state.pool,
        state.config.origin(),
        member.org_id,
        member.project_id,
        app,
    )
    .await?;
    // The routes an agent offers must work here: creating in Our Git needs its setup, and a
    // copy on another Git host needs a place to keep the access token.
    result["ourGitCreationAvailable"] = json!(crate::source::agent::creation_available());
    result["exportAvailable"] = json!(crate::variables::secret_store::available());
    if !admin {
        let github_web = app
            .as_ref()
            .ok()
            .map(|app| app.web())
            .unwrap_or(crate::github::app::DEFAULT_WEB);
        let sharing = state.sharing_revision();
        let mut tx = state.pool.begin().await?;
        let mut repositories = Vec::new();
        for source in
            crate::source::project_sources_in(&mut tx, member.project_id, member.org_id).await?
        {
            match crate::source::require_repository_access_in(
                &sharing,
                &mut tx,
                member.actor_id,
                member.org_id,
                member.project_id,
                &source.binding,
                "git_read",
            )
            .await
            {
                Ok(()) => repositories.push(member_repository(
                    state.config.origin(),
                    github_web,
                    &source,
                )),
                Err(AppError::Forbidden | AppError::NotFound) => {}
                Err(error) => return Err(error),
            }
        }
        tx.commit().await?;
        result["repositories"] = json!(repositories);
        // Export targets name every repository of the project, so only an administrator reads them.
        if let Some(fields) = result.as_object_mut() {
            fields.remove("exports");
        }
    }
    if result["provider"] == "github" {
        let authorized = match reached {
            Some(reached) => reached.member_authorized,
            None => {
                crate::github::repositories::member_authorized(
                    &state.pool,
                    app.as_ref().ok().copied(),
                    member.actor_id,
                )
                .await?
            }
        };
        result["githubMemberAuthorized"] = json!(authorized);
        result["mustConnectGitHub"] = json!(authorized == Some(false));
        // Branches and pull requests from threads they start use their GitHub account: name it.
        let linked = crate::github::linked_account(&state.pool, member.actor_id).await?;
        result["githubLogin"] = json!(linked.map(|(_, login)| login));
        if !admin {
            crate::source::readiness::with_device_progress(
                &state.pool,
                member.org_id,
                member.actor_id,
                &mut result,
            )
            .await?;
        }
    }
    crate::source::readiness::with_subscription(
        &state.pool,
        member.org_id,
        member.actor_id,
        &mut result,
    )
    .await?;
    if admin {
        crate::source::readiness::with_connect_link(
            &state.pool,
            member.org_id,
            member.actor_id,
            &mut result,
        )
        .await?;
    }
    let mut advices = Vec::new();
    if result["provider"] == "github" {
        let answer = crate::github::repositories::selected(
            &state.pool,
            app.as_ref().ok().copied(),
            member.org_id,
            Some(member.project_id),
        )
        .await?;
        let mut waiting = Vec::new();
        let mut missing = Vec::new();
        for row in &answer.repositories {
            if !admin
                && !result["repositories"]
                    .as_array()
                    .is_some_and(|repositories| {
                        repositories
                            .iter()
                            .any(|repository| repository["fullName"] == row.full_name)
                    })
            {
                continue;
            }
            let Some(why) = row.waiting else { continue };
            let recovery = crate::source::readiness::github_repository_recovery(
                why,
                row.binder_id,
                row.binder.as_deref(),
                member.actor_id,
                &result,
                admin,
            );
            missing.push(json!(waiting_line(&row.full_name, why)));
            advices.push(recovery.advice);
            waiting.push(json!({
                "fullName": row.full_name, "reason": why.code(), "nextStep": recovery.step,
            }));
        }
        if answer.unavailable {
            result["githubUnavailable"] = json!(true);
            missing.push(json!("GitHub source availability could not be checked."));
        }
        if !missing.is_empty() {
            result["sourceReady"] = json!(false);
            result["waiting"] = json!(waiting);
            if let Some(existing) = result["sourceMissing"].as_array_mut() {
                existing.extend(missing);
            }
        }
    }
    crate::source::readiness::for_manager(&mut result, admin, manages, card);
    append_recovery(&mut result, &advices);
    Ok(result)
}

/// What a waiting repository lacks, in one sentence. The how-to lives once, in `nextStep`.
fn waiting_line(full_name: &str, why: crate::github::repositories::Waiting) -> String {
    use crate::github::repositories::Waiting;
    let reason = match why {
        Waiting::InstallationNotConnected => "this GitHub installation is not connected.",
        Waiting::InstallationGone => "GitHub no longer has the App installed on this account.",
        Waiting::BinderGone => concat!(
            "the member who chose it is no longer in ",
            studio_core::product_name!(),
            "."
        ),
        Waiting::BinderNotLinked => "the member who chose it has not linked GitHub.",
        Waiting::BinderMustReconnect => {
            "the member who chose it is not authorized where the GitHub key is held."
        }
    };
    format!("{full_name} waits: {reason}")
}

/// Adds each waiting repository's recovery steps to `nextStep` unless it already carries them.
fn append_recovery(result: &mut Value, advices: &[String]) {
    let Some(mut next) = result["nextStep"].as_str().map(str::to_owned) else {
        return;
    };
    for advice in advices {
        // The first sentence only says why; the steps after it are what must not repeat.
        let steps = advice
            .split_once(". ")
            .map_or(advice.as_str(), |(_, rest)| rest);
        if !next.contains(steps) {
            next.push(' ');
            next.push_str(advice);
        }
    }
    result["nextStep"] = json!(next);
}

/// The repositories the member may choose in the organization's connected
/// GitHub installations: what GitHub listed them able to push to when they last
/// connected GitHub.
async fn granted(
    state: &AppState,
    app: &AppResult<&GitHubApp>,
    member: Member,
) -> AppResult<Reachable> {
    match app {
        Ok(app) => return reachable(&state.pool, app, member.org_id, member.actor_id).await,
        Err(AppError::NotConfigured(_)) => {}
        // Sandbox access can't say which App it holds yet: not "no App".
        Err(_) => return Err(crate::github::app::unavailable()),
    }
    let connected: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM github_installations WHERE org_id=$1)")
            .bind(member.org_id)
            .fetch_one(&state.pool)
            .await?;
    match connected {
        true => Err(AppError::NotConfigured(
            "This installation has no GitHub App configured.".into(),
        )),
        false => {
            let member_authorized =
                crate::github::repositories::member_authorized(&state.pool, None, member.actor_id)
                    .await?;
            Ok(Reachable {
                member_authorized,
                must_link: member_authorized == Some(false),
                ..Reachable::default()
            })
        }
    }
}

/// A project's selected repository: id, base branch, full name, installation.
type Selection = (i64, String, String, i64);

/// One repository per line, `owner/name` or `owner/name@branch` (or a space before the
/// branch); Markdown list markers are ignored.
fn parse(body: &str) -> AppResult<Vec<(String, Option<String>)>> {
    let picks: Vec<_> = body
        .lines()
        .map(|line| {
            line.trim()
                .trim_start_matches(['-', '*', '+'])
                .trim()
                .trim_matches('`')
        })
        .filter(|line| !line.is_empty())
        .map(|line| {
            let mut parts = line.split(['@', ' ', '\t']).filter(|part| !part.is_empty());
            let name = parts.next().unwrap_or_default().to_owned();
            (name, parts.next().map(str::to_owned))
        })
        .collect();
    let mut picks = picks;
    // The same repository named twice (in any case) is one pick; the first branch given wins.
    let mut seen = std::collections::HashSet::new();
    picks.retain(|(name, _)| seen.insert(name.to_ascii_lowercase()));
    if picks.len() > MAX_PROJECT_REPOSITORIES {
        return Err(AppError::Invalid(format!(
            "A project can work on at most {MAX_PROJECT_REPOSITORIES} repositories."
        )));
    }
    if picks.is_empty() {
        return Err(AppError::Invalid(
            "Name at least one repository, one per line as owner/name or owner/name@branch.".into(),
        ));
    }
    Ok(picks)
}

fn resolve(
    picks: &[(String, Option<String>)],
    available: &[(i64, String, Repository)],
    must_link: bool,
    unreachable: &[UnreachableAccount],
) -> AppResult<Vec<Selected>> {
    picks
        .iter()
        .map(|(name, branch)| {
            let (installation, _, repo) = available
                .iter()
                .find(|(_, _, repo)| repo.full_name.eq_ignore_ascii_case(name))
                .ok_or_else(|| match must_link {
                    true => {
                        AppError::SourceGitHubReach("This member has not authorized GitHub.".into())
                    }
                    false => unlisted(name, available, unreachable),
                })?;
            Ok(Selected {
                installation_id: *installation,
                repository_id: repo.id as i64,
                base_branch: branch.clone(),
            })
        })
        .collect()
}

/// Why `name` is not among the repositories just listed. Only a listing of its owner's
/// account shows it is outside the member's last authorization; when GitHub did not list
/// that account, it may hold it, and a new authorization lists that account no differently.
fn unlisted(
    name: &str,
    available: &[(i64, String, Repository)],
    unreachable: &[UnreachableAccount],
) -> AppError {
    let owner = name.split('/').next().unwrap_or_default();
    let unanswered: Vec<&UnreachableAccount> = unreachable
        .iter()
        .filter(|account| account.unanswered() && account.account.eq_ignore_ascii_case(owner))
        .collect();
    if unanswered.is_empty() {
        return AppError::SourceGitHubReach(not_shared(name, owner, available));
    }
    let accounts = unanswered
        .iter()
        .map(|account| account.account.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    match unanswered.iter().any(|account| account.retryable) {
        true => AppError::Unavailable(format!(
            "GitHub did not list the repositories of {accounts} just now, so {name} could not be checked."
        )),
        false => AppError::Invalid(format!(
            "GitHub did not list the repositories of {accounts}, so {name} could not be checked. unreachableAccounts in read source/repositories gives each account's next step."
        )),
    }
}

/// Why `name` is outside the member's last authorization, with the one GitHub step that
/// shares it. Naming the owner and the accounts Supabuild sees keeps an agent from saving
/// another account's repositories in its place.
fn not_shared(name: &str, owner: &str, available: &[(i64, String, Repository)]) -> String {
    let repo = name.split_once('/').map_or(name, |(_, repo)| repo);
    let mut accounts: Vec<&str> = available
        .iter()
        .map(|(_, account, _)| account.as_str())
        .filter(|account| !account.is_empty())
        .collect();
    accounts.sort_unstable_by_key(|account| account.to_ascii_lowercase());
    accounts.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    let seen = match accounts.as_slice() {
        [] => concat!(
            studio_core::product_name!(),
            " sees no repositories for you yet."
        )
        .to_owned(),
        accounts => format!(
            "{PRODUCT_NAME} sees repositories only on {}.",
            accounts.join(", ")
        ),
    };
    let step = match accounts
        .iter()
        .any(|account| account.eq_ignore_ascii_case(owner))
    {
        true => format!(
            "On GitHub, add {repo} to the App's repositories on {owner}, with push access for you."
        ),
        false => format!(
            "On GitHub, install the App on {owner}, or add {repo} to the App's repositories there."
        ),
    };
    format!(
        "{name} is not shared with {PRODUCT_NAME}. {seen} Nothing was saved. Do not save another repository in its place. Tell the person in one message: {step} Then authorize GitHub again:"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(id: u64, name: &str) -> Repository {
        Repository {
            id,
            full_name: name.into(),
            default_branch: "main".into(),
            private: true,
        }
    }

    fn assert_device_code_guidance_with_redirect_fallback(advice: &str) {
        let (device, fallback) = advice
            .split_once("Without userCode,")
            .unwrap_or_else(|| panic!("Missing no-code fallback: {advice}"));
        assert!(device.contains("When it returns userCode"), "{advice}");
        assert!(
            device.contains("enter userCode at verificationUri and click Authorize"),
            "{advice}"
        );
        assert!(
            fallback.contains("send installUrl first only if needed, then send only redirectUrl"),
            "{advice}"
        );
    }

    fn selection_refusal(outcome: AppResult<Value>) -> Value {
        selection_refusal_with_progress(outcome, &json!({}), true)
    }

    fn selection_refusal_with_progress(
        outcome: AppResult<Value>,
        progress: &Value,
        admin: bool,
    ) -> Value {
        use super::super::tools::{self, Resolved, Verb};
        let Ok(Resolved::Call(call)) = tools::route(
            Verb::Update,
            &json!({"path": "source/repositories", "body": "acme/two"}),
        ) else {
            panic!("Source selection route must exist");
        };
        settle_with_recovery(&call, outcome, progress, admin).unwrap_err()
    }

    async fn selection_refusal_for(
        pool: &sqlx::PgPool,
        outcome: AppResult<Value>,
        member: (uuid::Uuid, uuid::Uuid),
    ) -> AppResult<Value> {
        let mut progress = json!({});
        crate::source::readiness::with_device_progress(pool, member.0, member.1, &mut progress)
            .await?;
        Ok(selection_refusal_with_progress(outcome, &progress, true))
    }

    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
    async fn postgres_browser_authorization_refusal_matches_source_read() -> anyhow::Result<()> {
        use super::super::tools::{self, Resolved, Verb};
        use system_github_authority::fake::GitHub;
        use uuid::Uuid;
        studio_db::test_util::isolated("github_browser_recovery", |pool| async move {
            let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
            let member: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
            let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
            let project = Uuid::new_v4();
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Browser recovery','browser-recovery')")
                .bind(project).bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) SELECT $1,$2,$1,$2,'project',user_id FROM memberships WHERE org_id=$2 LIMIT 1 ON CONFLICT DO NOTHING").bind(project).bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO github_flows(state_hash,user_id,org_id,purpose,expires_at) VALUES($1,$2,$3,'install',now()+interval '5 minutes')")
                .bind("a".repeat(64)).bind(member).bind(org).execute(&pool).await?;
            let (_, api) = GitHub::serve().await?;
            let app = GitHubApp::fixture(&api);
            let grant = Grant {
                id: Uuid::new_v4(), actor_id: member, org_id: org,
                project_id: project, client_id: "fixture".into(),
            };
            let args = json!({"path": "source/repositories", "body": "acme/missing"});
            let Ok(Resolved::Call(call)) = tools::route(Verb::Update, &args) else {
                panic!("Source selection route must exist");
            };
            for status in ["unopened", "expired"] {
                if status == "expired" {
                    sqlx::query("UPDATE github_flows SET expires_at=now()-interval '1 minute' WHERE user_id=$1 AND org_id=$2")
                        .bind(member).bind(org).execute(&pool).await?;
                }
                let read = execute_with(&state, Ok(&app), &grant, READINESS_OPERATION, &Value::Null).await?;
                let outcome = execute_with(&state, Ok(&app), &grant, SELECT_OPERATION, &args).await;
                let refused = with_recovery(&call, outcome, &pool, (org, member), true).await?.unwrap_err();
                assert_eq!(read["githubConnectLink"], status);
                assert_eq!(refused["error"]["githubConnectLink"], status);
                assert_eq!(refused["error"]["refreshStep"], read["githubNextStep"]);
                if status == "unopened" {
                    assert_eq!(read["githubNextStep"]["action"], "open_existing_connect_link");
                    assert!(!refused.to_string().contains("github/installations"), "{refused}");
                } else {
                    assert_eq!(refused["error"]["refreshStep"]["path"], "github/installations");
                }
            }
            Ok(())
        }).await
    }

    /// A member who holds Merge Git on the project and is not an admin, with GitHub connected
    /// for the organization and no link of their own, is refused a save with the step
    /// `read source` gives them, and sees no install link: that is the admin's.
    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
    async fn postgres_a_contributor_refused_a_save_gets_the_step_read_source_gives_them()
    -> anyhow::Result<()> {
        use super::super::tools::{self, Resolved, Verb};
        use system_github_authority::fake::GitHub;
        use uuid::Uuid;
        studio_db::test_util::isolated("github_contributor_recovery", |pool| async move {
            let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
            let owner: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
            let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
            let project = Uuid::new_v4();
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Contributor recovery','contributor-recovery')")
                .bind(project).bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
                .bind(project).bind(org).bind(owner).execute(&pool).await?;
            sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type,connected_by) VALUES($1,7,'acme','Organization',$2)")
                .bind(org).bind(owner).execute(&pool).await?;
            let (member, role) = (Uuid::new_v4(), Uuid::new_v4());
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Fixture contributor')").bind(member).execute(&pool).await?;
            sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)").bind(org).bind(member).execute(&pool).await?;
            sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,$3,$4)")
                .bind(role).bind(org).bind(format!("Fixture {role}")).bind(vec!["git_read", "git_write", "git_merge"]).execute(&pool).await?;
            sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$2,'user',$3,$4,'allow')")
                .bind(Uuid::new_v4()).bind(org).bind(member).bind(role).execute(&pool).await?;
            // An install link the member opened would show on an admin's refusal.
            sqlx::query("INSERT INTO github_flows(state_hash,user_id,org_id,purpose,expires_at) VALUES($1,$2,$3,'install',now()+interval '5 minutes')")
                .bind("b".repeat(64)).bind(member).bind(org).execute(&pool).await?;
            let (_, api) = GitHub::serve().await?;
            let app = GitHubApp::fixture(&api);
            let grant = Grant {
                id: Uuid::new_v4(), actor_id: member, org_id: org,
                project_id: project, client_id: "fixture".into(),
            };
            assert!(!is_admin(&state, &grant).await?);
            assert!(manages_source(&state, &grant).await?);
            let args = json!({"path": "source/repositories", "body": "acme/missing"});
            let Ok(Resolved::Call(call)) = tools::route(Verb::Update, &args) else {
                panic!("Source selection route must exist");
            };
            let read = execute_with(&state, Ok(&app), &grant, READINESS_OPERATION, &Value::Null).await?;
            let outcome = execute_with(&state, Ok(&app), &grant, SELECT_OPERATION, &args).await;
            assert!(matches!(outcome, Err(AppError::SourceGitHubReach(_))), "{outcome:?}");
            let refused = with_recovery(&call, outcome, &pool, (org, member), false).await?.unwrap_err();
            assert_eq!(read["canConfigure"], true);
            assert_eq!(read["githubNextStep"]["action"], "link_own_github_identity", "{read}");
            assert_eq!(refused["error"]["refreshStep"], read["githubNextStep"], "{refused}");
            assert!(refused["error"].get("githubConnectLink").is_none(), "{refused}");
            assert!(!refused.to_string().contains("github/installations"), "{refused}");
            Ok(())
        }).await
    }

    #[test]
    fn picks_parse_names_and_branches_and_resolve_to_grants() {
        let picks = parse("- acme/web@release/1\n* `acme/api`\n\nacme/docs develop\n").unwrap();
        assert_eq!(
            picks,
            vec![
                ("acme/web".into(), Some("release/1".into())),
                ("acme/api".into(), None),
                ("acme/docs".into(), Some("develop".into())),
            ]
        );
        assert!(parse(" \n- \n").is_err());
        let available = vec![
            (7, "acme".to_owned(), repo(1, "acme/web")),
            (7, "acme".to_owned(), repo(2, "Acme/API")),
        ];
        let chosen = resolve(&picks[..2], &available, false, &[]).unwrap();
        assert_eq!(chosen[0].repository_id, 1);
        assert_eq!(chosen[0].base_branch.as_deref(), Some("release/1"));
        assert_eq!(chosen[1].repository_id, 2);
        assert!(
            resolve(&picks, &available, false, &[]).is_err(),
            "acme/docs isn't among them"
        );
    }

    #[test]
    fn a_member_with_nothing_listed_is_told_to_connect_github() {
        let picks = parse("acme/web\n").unwrap();
        let refused = resolve(&picks, &[], true, &[]).err();
        assert!(
            matches!(&refused, Some(AppError::SourceGitHubReach(message)) if message == "This member has not authorized GitHub."),
            "{refused:?}"
        );
    }

    #[test]
    fn installation_gone_instruction_is_in_next_step_once_and_not_in_source_missing() {
        use crate::github::repositories::Waiting;
        let instruction = "Call update github/installations to start a new authorization.";
        for (authorized, connected) in [(true, true), (true, false), (false, false)] {
            let mut result = json!({
                "ready": true, "sourceReady": false, "provider": "github",
                "githubConnected": connected, "githubMemberAuthorized": authorized,
                "appConfigured": true, "codingSubscription": true,
                "repositories": [], "studioUrl": "https://studio.test/#settings/projects/p/source",
                "sourceMissing": [waiting_line("acme/web", Waiting::InstallationGone)],
            });
            let advice = crate::source::readiness::github_repository_recovery(
                Waiting::InstallationGone,
                None,
                None,
                uuid::Uuid::new_v4(),
                &result,
                true,
            )
            .advice;
            crate::source::readiness::for_member(&mut result, true);
            append_recovery(&mut result, &[advice]);
            let next = result["nextStep"].as_str().unwrap();
            let missing = result["sourceMissing"][0].as_str().unwrap();
            assert_eq!(next.matches(instruction).count(), 1, "{next}");
            assert!(!missing.contains(instruction), "{missing}");
            assert!(
                missing.starts_with("acme/web waits: GitHub no longer has the App"),
                "{missing}"
            );
        }
    }

    #[test]
    fn reconnect_recovery_names_the_call_and_the_required_member() {
        use crate::github::repositories::Waiting;
        let caller = uuid::Uuid::new_v4();
        let binder = Some(uuid::Uuid::new_v4());
        for why in [Waiting::InstallationNotConnected, Waiting::InstallationGone] {
            let recovery = crate::source::readiness::github_repository_recovery(
                why,
                binder,
                None,
                caller,
                &json!({}),
                true,
            );
            assert!(recovery.advice.contains("update github/installations"));
            assert_device_code_guidance_with_redirect_fallback(&recovery.advice);
            assert_eq!(
                recovery.step["browserAction"],
                "installUrl_if_needed_then_userCode_with_verificationUri_if_returned_otherwise_redirectUrl"
            );
        }
        // Another member bound it: the reader's own call changes nothing, so none is offered.
        for why in [Waiting::BinderNotLinked, Waiting::BinderMustReconnect] {
            let recovery = crate::source::readiness::github_repository_recovery(
                why,
                binder,
                Some("Jay"),
                caller,
                &json!({}),
                true,
            );
            assert_eq!(
                recovery.advice,
                "The repository binder must act, not the member reading this response."
            );
            assert_eq!(
                recovery.step,
                json!({
                    "actor": "repository_binder", "action": "authorize_github",
                    "toolAvailable": false,
                    "binder": {"name": "Jay", "memberId": binder},
                })
            );
        }
        let binder = crate::source::readiness::github_repository_recovery(
            Waiting::BinderMustReconnect,
            binder,
            None,
            caller,
            &json!({}),
            true,
        )
        .step;
        assert_eq!(binder["actor"], "repository_binder");
        assert!(
            binder.get("tool").is_none() && binder.get("path").is_none(),
            "{binder}"
        );
        assert_eq!(binder["toolAvailable"], false);
        let gone = crate::source::readiness::github_repository_recovery(
            Waiting::BinderGone,
            None,
            None,
            caller,
            &json!({}),
            true,
        );
        assert!(gone.advice.contains("names the repository again"));
        assert!(gone.advice.contains("an authorized member names"));
        assert!(!gone.advice.contains("admin"), "{}", gone.advice);
        assert_eq!(gone.step["actor"], "member");
        assert_eq!(gone.step["tool"], "update");
        assert_eq!(gone.step["path"], "source/repositories");
        assert_eq!(gone.step["action"], "name_repository_again");
        assert!(!gone.advice.contains("remov"));
        assert!(
            parse("").is_err(),
            "Bot selections must never clear every repository"
        );
        let refused = resolve(&[("acme/missing".into(), None)], &[], false, &[]).err();
        assert!(
            matches!(&refused, Some(AppError::SourceGitHubReach(message)) if message.starts_with(concat!("acme/missing is not shared with ", studio_core::product_name!(), ". ", studio_core::product_name!(), " sees no repositories for you yet. Nothing was saved. Do not save another repository in its place.")) && message.contains("install the App on acme, or add missing to the App's repositories there."))
        );
        let result = selection_refusal(Err(refused.unwrap()));
        let advice = result["error"]["message"].as_str().unwrap();
        assert!(!advice.contains("Pick one from"), "{advice}");
        assert!(
            advice.contains("Then authorize GitHub again: Call update github/installations"),
            "{advice}"
        );
        assert!(advice.contains("update github/installations"), "{advice}");
        assert_device_code_guidance_with_redirect_fallback(advice);
        assert_eq!(result["error"]["status"], 400);
        assert_eq!(result["error"]["nextStep"]["path"], "source/repositories");
        assert_eq!(
            result["error"]["refreshStep"]["actor"],
            "organization_admin"
        );
        assert_eq!(
            result["error"]["refreshStep"]["path"],
            "github/installations"
        );
    }

    #[test]
    fn a_named_repository_outside_reach_names_its_owner_and_one_step() {
        let available = [
            (1, "accountA".to_owned(), repo(1, "accountA/web")),
            (1, "accountA".to_owned(), repo(2, "accountA/api")),
        ];
        let Err(AppError::SourceGitHubReach(other)) =
            resolve(&[("accountB/repoA".into(), None)], &available, false, &[])
        else {
            panic!("A repository of another account must be refused");
        };
        assert_eq!(
            other,
            concat!(
                "accountB/repoA is not shared with ",
                studio_core::product_name!(),
                ". ",
                studio_core::product_name!(),
                " sees repositories only on accountA. Nothing was saved. Do not save another repository in its place. Tell the person in one message: On GitHub, install the App on accountB, or add repoA to the App's repositories there. Then authorize GitHub again:"
            )
        );
        let Err(AppError::SourceGitHubReach(same)) =
            resolve(&[("accounta/repoA".into(), None)], &available, false, &[])
        else {
            panic!("A repository the App does not include must be refused");
        };
        assert!(
            same.contains("On GitHub, add repoA to the App's repositories on accounta, with push access for you."),
            "{same}"
        );
        let refused = selection_refusal(Err(AppError::SourceGitHubReach(other)));
        let message = refused["error"]["message"].as_str().unwrap();
        assert!(message.contains("install the App on accountB"), "{message}");
        assert!(!message.contains("Pick one from"), "{message}");
        assert_eq!(
            refused["error"]["refreshStep"]["path"],
            "github/installations"
        );
    }

    #[test]
    fn rejected_selection_refresh_prefers_device_code_with_redirect_fallback() {
        let result = selection_refusal(Err(resolve(&[("acme/two".into(), None)], &[], true, &[])
            .err()
            .unwrap()));
        assert_eq!(
            result["error"]["refreshStep"]["browserAction"],
            "installUrl_if_needed_then_userCode_with_verificationUri_if_returned_otherwise_redirectUrl"
        );
        assert_device_code_guidance_with_redirect_fallback(
            result["error"]["message"].as_str().unwrap(),
        );
    }

    #[test]
    fn eleven_repositories_need_selection_correction_not_authorization() {
        let body = (0..11)
            .map(|id| format!("acme/repo-{id}"))
            .collect::<Vec<_>>()
            .join("\n");
        let error = parse(&body).expect_err("Eleven repositories exceed the selection limit");
        assert_eq!(
            error.to_string(),
            "A project can work on at most 10 repositories."
        );
        let result = selection_refusal(Err(error));
        assert_eq!(result["error"]["status"], 400);
        assert_eq!(result["error"]["nextStep"]["path"], "source/repositories");
        assert!(result["error"].get("refreshStep").is_none(), "{result}");
    }

    #[test]
    fn stale_repository_reach_keeps_authorization_refresh() {
        let error = resolve(&[("acme/missing".into(), None)], &[], false, &[])
            .err()
            .unwrap();
        let result = selection_refusal(Err(error));
        assert_eq!(result["error"]["status"], 400);
        assert_eq!(
            result["error"]["refreshStep"]["path"],
            "github/installations"
        );
    }

    /// Every refusal that reaches the recovery gives a contributor, who holds Merge Git on the
    /// project and is not an admin, the step `read source` gives that member: the one they can
    /// call, not an admin's.
    #[test]
    fn a_contributor_who_is_not_an_admin_gets_their_own_step_for_every_refusal() {
        let unlinked =
            json!({"provider": "github", "githubConnected": true, "githubDeviceCode": "none"});
        let mut read = json!({
            "provider": "github", "appConfigured": true, "githubConnected": true,
            "githubMemberAuthorized": false, "githubDeviceCode": "none",
        });
        crate::source::readiness::for_manager(&mut read, false, true, false);
        let own = read["githubNextStep"].clone();
        assert_eq!(own["actor"], "member", "{own}");
        assert_eq!(own["path"], "github/account", "{own}");
        let refusals = [
            "This member has not authorized GitHub.".to_owned(),
            "Your GitHub authorization is unavailable.".to_owned(),
            "That repository isn't in your last recorded GitHub push-access snapshot.".to_owned(),
            match resolve(&[("acme/missing".into(), None)], &[], false, &[]).err() {
                Some(AppError::SourceGitHubReach(message)) => message,
                other => panic!("An unshared repository must be refused: {other:?}"),
            },
        ];
        for reason in refusals {
            let member = selection_refusal_with_progress(
                Err(AppError::SourceGitHubReach(reason.clone())),
                &unlinked,
                false,
            );
            let advice = member["error"]["message"].as_str().unwrap();
            assert_eq!(member["error"]["refreshStep"], own, "{reason}: {member}");
            assert!(
                advice.contains("update github/account"),
                "{reason}: {advice}"
            );
            assert!(
                !advice.contains("github/installations"),
                "{reason}: {advice}"
            );
            assert!(
                !member.to_string().contains("organization_admin"),
                "{reason}: {member}"
            );
            // An admin's result keeps the install step.
            let admin = selection_refusal_with_progress(
                Err(AppError::SourceGitHubReach(reason.clone())),
                &unlinked,
                true,
            );
            assert_eq!(
                admin["error"]["refreshStep"]["actor"], "organization_admin",
                "{reason}: {admin}"
            );
            assert_eq!(
                admin["error"]["refreshStep"]["path"], "github/installations",
                "{reason}: {admin}"
            );
        }
        // A device code the member already started is awaited, as in `read source`.
        let waiting = json!({
            "provider": "github", "githubConnected": true, "githubDeviceCode": "waiting",
            "codeExpiresAt": "2026-11-20T12:00:00Z",
        });
        let mut read = waiting.clone();
        read["appConfigured"] = json!(true);
        read["githubMemberAuthorized"] = json!(false);
        crate::source::readiness::for_manager(&mut read, false, true, false);
        let held = selection_refusal_with_progress(
            Err(AppError::SourceGitHubReach(
                "This member has not authorized GitHub.".into(),
            )),
            &waiting,
            false,
        );
        assert_eq!(
            held["error"]["refreshStep"], read["githubNextStep"],
            "{held}"
        );
        assert_eq!(
            held["error"]["refreshStep"]["action"],
            "wait_for_device_approval"
        );
    }

    /// A committed save keeps its answer when reading `manage_org` afterwards would fail.
    /// That read is only for a GitHub-reach refusal.
    #[tokio::test]
    async fn a_committed_save_keeps_its_answer_when_the_admin_read_fails() {
        use super::super::tools::{self, Resolved, Verb};
        use std::sync::atomic::{AtomicBool, Ordering};

        let Ok(Resolved::Call(call)) = tools::route(
            Verb::Update,
            &json!({"path": "source/repositories", "body": "acme/two"}),
        ) else {
            panic!("Source selection route must exist");
        };
        let saved = json!({"provider": "github", "repositories": [{"fullName": "acme/two"}]});
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://127.0.0.1/studio_source_recovery_unused")
            .expect("a lazy pool parses its url");
        let asked = AtomicBool::new(false);
        let settled = settled(
            &call,
            Ok(saved.clone()),
            &pool,
            (uuid::Uuid::nil(), uuid::Uuid::nil()),
            || {
                asked.store(true, Ordering::Relaxed);
                async { Err(AppError::Database(sqlx::Error::PoolClosed)) }
            },
        )
        .await;
        let answer = tools::settle(&call, Ok(saved)).expect("a save settles");
        assert_eq!(
            settled,
            Ok(answer),
            "a failed manage_org read replaced the save: {settled:?}"
        );
        assert!(
            !asked.load(Ordering::Relaxed),
            "a committed save does not read manage_org"
        );
    }

    #[test]
    fn an_account_github_did_not_list_needs_no_new_authorization() {
        let account = |reason, retryable| UnreachableAccount {
            installation_id: 7,
            account: "acme".into(),
            reason,
            retryable,
        };
        let refusal = |unreachable: &[UnreachableAccount]| {
            let error = resolve(&[("acme/two".into(), None)], &[], false, unreachable)
                .err()
                .unwrap();
            selection_refusal(Err(error))
        };
        // GitHub did not answer for the account: call again.
        let busy = refusal(&[account("github_unavailable", true)]);
        assert_eq!(busy["error"]["status"], 503, "{busy}");
        assert_eq!(busy["error"]["retryable"], true, "{busy}");
        assert!(busy["error"].get("refreshStep").is_none(), "{busy}");
        // GitHub refused the account: the listing gives its next step.
        let refused = refusal(&[account("github_access_refused", false)]);
        assert_eq!(refused["error"]["status"], 400, "{refused}");
        assert!(refused["error"].get("refreshStep").is_none(), "{refused}");
        // The owner's account listed without it; another account's failure does not count.
        let error = resolve(
            &[("acme/two".into(), None)],
            &[],
            false,
            &[UnreachableAccount {
                installation_id: 8,
                account: "elsewhere".into(),
                reason: "github_unavailable",
                retryable: true,
            }],
        )
        .err()
        .unwrap();
        assert!(
            matches!(&error, AppError::SourceGitHubReach(message) if message.starts_with(concat!("acme/two is not shared with ", studio_core::product_name!(), "."))),
            "{error:?}"
        );
        let stale = selection_refusal(Err(error));
        assert_eq!(stale["error"]["status"], 400, "{stale}");
        assert_eq!(
            stale["error"]["refreshStep"]["path"],
            "github/installations"
        );
        assert!(!stale.to_string().contains("elsewhere"), "{stale}");
        // A disconnected installation still asks to authorize again.
        let disconnected = refusal(&[account("installation_not_connected", false)]);
        assert_eq!(
            disconnected["error"]["refreshStep"]["path"],
            "github/installations"
        );
    }

    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
    async fn postgres_selection_validation_does_not_request_authorization() -> anyhow::Result<()> {
        use crate::source::github::save_with;
        use system_github_authority::fake::GitHub;
        use uuid::Uuid;
        studio_db::test_util::isolated("github_selection_correction", |pool| async move {
            let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
            let member: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
            let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
            let project = Uuid::new_v4();
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Selection correction','selection-correction')")
                .bind(project).bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) SELECT $1,$2,$1,$2,'project',user_id FROM memberships WHERE org_id=$2 LIMIT 1 ON CONFLICT DO NOTHING").bind(project).bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,1,'acme','Organization')")
                .bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login,reach) VALUES($1,$2,'writer','{\"1\":[2,3]}')")
                .bind(member).bind(system_github_authority::fake::USER_ID as i64).execute(&pool).await?;
            let (_, api) = GitHub::serve().await?;
            let app = GitHubApp::fixture(&api);
            for (selections, expected) in [
                (vec![Selected { installation_id: 1, repository_id: 2, base_branch: Some("missing-branch".into()) }],
                    "Branch `missing-branch` does not exist on `acme/two`."),
                (vec![
                    Selected { installation_id: 1, repository_id: 2, base_branch: None },
                    Selected { installation_id: 7, repository_id: 3, base_branch: None },
                ], "Choose repositories from one GitHub account per project."),
                (vec![Selected { installation_id: 1, repository_id: 2, base_branch: Some("bad..branch".into()) }],
                    "Use a valid source base branch with letters, numbers, '.', '_', '-', or '/'."),
            ] {
                let error = save_with(&state, &app, member, org, project, selections).await
                    .expect_err("The Source owner must refuse this selection");
                assert_eq!(error.to_string(), expected);
                let result = selection_refusal(Err(error));
                assert_eq!(result["error"]["status"], 400);
                assert_eq!(result["error"]["message"], expected);
                assert_eq!(result["error"]["nextStep"]["path"], "source/repositories");
                assert!(result["error"].get("refreshStep").is_none(), "{result}");
            }
            // Outside reach, and GitHub says this account cannot push: authorize again.
            sqlx::query("UPDATE member_github_accounts SET reach='{\"1\":[3]}',login='reader',github_user_id=$2 WHERE user_id=$1")
                .bind(member).bind(system_github_authority::fake::user_id("reader") as i64)
                .execute(&pool).await?;
            // Studio drops a member's cached listings whenever it records their reach.
            crate::github::cache::invalidate_member(member);
            let two = || vec![Selected { installation_id: 1, repository_id: 2, base_branch: None }];
            let stale = save_with(&state, &app, member, org, project, two()).await;
            let result = selection_refusal(stale);
            assert_eq!(result["error"]["refreshStep"]["path"], "github/installations");
            let count: i64 = sqlx::query_scalar("SELECT count(*) FROM project_repositories WHERE project_id=$1")
                .bind(project).fetch_one(&pool).await?;
            assert_eq!(count, 0);
            // Outside reach, but GitHub says this account can push: no new authorization.
            sqlx::query("UPDATE member_github_accounts SET login='writer',github_user_id=$2 WHERE user_id=$1")
                .bind(member).bind(system_github_authority::fake::USER_ID as i64)
                .execute(&pool).await?;
            crate::github::cache::invalidate_member(member);
            save_with(&state, &app, member, org, project, two()).await?;
            let bound = crate::github::repositories::selected(&pool, Some(&app), org, Some(project)).await?;
            assert_eq!(bound.repositories.len(), 1);
            assert!(bound.repositories[0].waiting.is_none(), "a saved repository is usable");
            Ok(())
        }).await
    }

    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
    async fn postgres_admin_overview_names_foreign_nonadmin_binder_despite_own_device_code()
    -> anyhow::Result<()> {
        use crate::github::device::{Progress, set_progress_for_test};
        use system_github_authority::fake::GitHub;
        use uuid::Uuid;
        studio_db::test_util::isolated("github_foreign_binder_recovery", |pool| async move {
            let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
            let caller: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
            let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
            let (binder, project) = (Uuid::new_v4(), Uuid::new_v4());
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Repository binder')")
                .bind(binder).execute(&pool).await?;
            sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
                .bind(org).bind(binder).execute(&pool).await?;
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Foreign binder','foreign-binder')")
                .bind(project).bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) SELECT $1,$2,$1,$2,'project',user_id FROM memberships WHERE org_id=$2 LIMIT 1 ON CONFLICT DO NOTHING").bind(project).bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,7,'acme','Organization')")
                .bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch,added_by) VALUES($1,$2,7,2,'acme/two','main',$3)")
                .bind(project).bind(org).bind(binder).execute(&pool).await?;
            state.authz.check(caller, org, org, "manage_org").await?;
            assert!(matches!(state.authz.check(binder, org, org, "manage_org").await, Err(AppError::Forbidden)));
            let (_, api) = GitHub::serve().await?;
            let holder = crate::github::access::tests::SandboxAccessStandIn::serve(&api).await?;
            holder.link(Uuid::new_v4());
            let app = holder.app(&api);
            let grant = Grant {
                id: Uuid::new_v4(), actor_id: caller, org_id: org,
                project_id: project, client_id: "fixture".into(),
            };
            let user = crate::auth::CurrentUser { user_id: caller, session_id: Uuid::new_v4() };
            set_progress_for_test(&pool, org, caller, Some(Progress::Waiting)).await?;
            let overview = crate::github::repositories::overview_with(
                &state, &user, org, Some(&app), None,
            ).await;
            let read = execute_with(&state, Ok(&app), &grant, READINESS_OPERATION, &Value::Null).await;
            let listed = execute_with(&state, Ok(&app), &grant, LIST_OPERATION, &Value::Null).await;
            set_progress_for_test(&pool, org, caller, None).await?;
            let overview = overview?.0;
            let read = read?;
            let listed = listed?;
            let selected = &overview["projectRepositories"][0];
            assert_eq!(selected["waiting"], "binder_not_linked");
            let step = &selected["nextStep"];
            assert_eq!(*step, json!({
                "actor": "repository_binder", "action": "authorize_github", "toolAvailable": false,
                "binder": {"name": "Repository binder", "memberId": binder},
            }), "{selected}");
            assert_eq!(read["waiting"][0]["nextStep"], *step);
            assert_eq!(listed["waiting"][0]["nextStep"], *step);
            assert_eq!(read["githubNextStep"]["action"], "wait_for_device_approval");
            assert!(read["githubNextStep"].get("userCode").is_none());
            assert!(read["githubNextStep"].get("verificationUri").is_none());
            for recovery in [selected.clone(), read["waiting"][0].clone(), listed["waiting"][0].clone()] {
                let serialized = serde_json::to_string(&recovery)?;
                assert!(!serialized.contains("\"userCode\":") && !serialized.contains("\"verificationUri\":"),
                    "Caller authorization cannot repair another binder: {serialized}");
                assert!(!serialized.contains("wait_for_device_approval"), "{serialized}");
            }
            assert_eq!(
                selected["nextStepAdvice"],
                "The repository binder must act, not the member reading this response."
            );
            Ok(())
        }).await
    }

    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
    async fn postgres_own_binder_device_recovery_is_consistent_across_source_operations()
    -> anyhow::Result<()> {
        use crate::github::device::{Progress, set_progress_for_test};
        use system_github_authority::fake::GitHub;
        use uuid::Uuid;
        studio_db::test_util::isolated("github_own_binder_device", |pool| async move {
            let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
            let member: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
            let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
            let project = Uuid::new_v4();
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Own binder','own-binder')")
                .bind(project).bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) SELECT $1,$2,$1,$2,'project',user_id FROM memberships WHERE org_id=$2 LIMIT 1 ON CONFLICT DO NOTHING").bind(project).bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,7,'acme','Organization')")
                .bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch,added_by) VALUES($1,$2,7,2,'acme/two','main',$3)")
                .bind(project).bind(org).bind(member).execute(&pool).await?;
            let (github, api) = GitHub::serve().await?;
            let holder = crate::github::access::tests::SandboxAccessStandIn::serve(&api).await?;
            // Another member connects the installation; its actual binder has no authorization.
            holder.link(Uuid::new_v4());
            let app = holder.app(&api);
            let grant = Grant {
                id: Uuid::new_v4(), actor_id: member, org_id: org,
                project_id: project, client_id: "fixture".into(),
            };
            let detail = "The approved authorization could not connect this repository.";
            let recovered_pool = sqlx::postgres::PgPoolOptions::new()
                .max_connections(1)
                .connect_with(pool.connect_options().as_ref().clone())
                .await?;
            let starts_before = github.calls("POST", "login/device/code").len();
            for (progress, status) in [
                (Progress::Waiting, "waiting"),
                (Progress::Expired, "expired"),
                (Progress::Failed(detail.into()), "failed"),
            ] {
                set_progress_for_test(
                    &pool, org, member,
                    Some(if status == "expired" { Progress::Waiting } else { progress }),
                ).await?;
                if status == "expired" {
                    sqlx::query("UPDATE github_device_codes SET expires_at=now()-interval '1 second' WHERE org_id=$1 AND user_id=$2")
                        .bind(org).bind(member).execute(&pool).await?;
                }
                let read = execute_with(&state, Ok(&app), &grant, READINESS_OPERATION, &Value::Null).await;
                let listed = execute_with(&state, Ok(&app), &grant, LIST_OPERATION, &Value::Null).await;
                // Real selection resolution keeps acme/two as a candidate and refuses the
                // unavailable addition; enrich that actual refusal, never a synthetic error.
                let selected = execute_with(
                    &state, Ok(&app), &grant, SELECT_OPERATION,
                    &json!({"body": "acme/two\nacme/missing"}),
                ).await;
                let refused = selection_refusal_for(&pool, selected, (org, member)).await?;
                let mut recovered = json!({});
                crate::source::readiness::with_device_progress(
                    &recovered_pool, org, member, &mut recovered,
                ).await?;
                let waiting = crate::source::readiness::github_waiting_authorizations(
                    &recovered_pool, member, false,
                ).await?;
                set_progress_for_test(&pool, org, member, None).await?;
                let read = read?;
                let listed = listed?;
                for field in ["githubDeviceCode", "codeExpiresAt"] {
                    assert_eq!(recovered[field], read[field], "A replacement observer must reuse the persisted authorization: {field}");
                }
                assert!(recovered.get("userCode").is_none());
                assert!(recovered.get("verificationUri").is_none());
                let recovered_step = crate::source::readiness::github_pending_step(
                    &recovered, true, "member_not_authorized",
                );
                assert_eq!(recovered_step.step, read["githubNextStep"]);
                if status == "waiting" {
                    assert_eq!(waiting.len(), 1);
                    let expires_at: chrono::DateTime<chrono::Utc> =
                        serde_json::from_value(recovered["codeExpiresAt"].clone())?;
                    assert!(expires_at > chrono::Utc::now());
                    assert_eq!(recovered_step.step["codeExpiresAt"], recovered["codeExpiresAt"]);
                    assert!(recovered_step.advice.contains("If you have the original code and link"));
                    assert!(recovered_step.advice.contains(recovered["codeExpiresAt"].as_str().unwrap()));
                    assert!(waiting[0]["githubNextStepAdvice"].as_str().unwrap()
                        .contains(recovered["codeExpiresAt"].as_str().unwrap()));
                    assert!(!serde_json::to_string(&recovered_step.step)?.contains("github/installations"));
                    assert_eq!(waiting[0]["githubNextStep"], read["githubNextStep"]);
                } else {
                    assert!(waiting.is_empty(), "Terminal or expired authorizations cannot be reported as waiting: {waiting:?}");
                }
                let payloads = [("LIST", &listed), ("READINESS", &read), ("SELECT", &refused)];
                // This must precede metadata assertions: the baseline regression is a
                // contradictory restart instruction, independently of missing code metadata.
                if status == "waiting" {
                    for (operation, payload) in &payloads {
                        let serialized = serde_json::to_string(payload)?;
                        assert!(
                            !serialized.contains("update github/installations")
                                && !serialized.contains("\"path\":\"github/installations\""),
                            "{operation} restarted a pending authorization: {serialized}"
                        );
                    }
                }
                assert_eq!(read["canConfigure"], true);
                assert_eq!(read["githubMemberAuthorized"], false);
                assert_eq!(listed["waiting"][0]["fullName"], "acme/two");
                assert_eq!(listed["waiting"][0]["reason"], "binder_not_linked");
                assert_eq!(listed["refreshStep"], read["githubNextStep"]);
                assert_eq!(listed["waiting"][0]["nextStep"], read["githubNextStep"]);
                assert_eq!(read["waiting"][0]["nextStep"], read["githubNextStep"]);
                assert_eq!(refused["error"]["refreshStep"], read["githubNextStep"]);
                for (operation, payload) in &payloads {
                    let recovery = if *operation == "SELECT" { &payload["error"] } else { *payload };
                    assert_eq!(recovery["githubDeviceCode"], status, "{operation}: {payload}");
                    if status == "waiting" {
                        assert!(recovery.get("userCode").is_none(), "{operation}: {payload}");
                        assert!(recovery.get("verificationUri").is_none(), "{operation}: {payload}");
                        assert_eq!(recovery["codeExpiresAt"], read["codeExpiresAt"], "{operation}: {payload}");
                    }
                    if status == "failed" {
                        assert_eq!(recovery["githubDeviceDetail"], detail, "{operation}: {payload}");
                    }
                }
                if status == "waiting" {
                    assert_eq!(read["githubNextStep"]["tool"], "read");
                    assert_eq!(read["githubNextStep"]["path"], "source?wait=github");
                    assert!(read["nextStep"].as_str().unwrap()
                        .contains("If you have the original code and link"));
                } else {
                    assert_eq!(read["githubNextStep"]["tool"], "update");
                    assert_eq!(read["githubNextStep"]["path"], "github/installations");
                    for (operation, payload) in &payloads {
                        let serialized = serde_json::to_string(payload)?;
                        assert!(serialized.contains("update github/installations"), "{operation}: {serialized}");
                    }
                }
                let binder: Uuid = sqlx::query_scalar("SELECT added_by FROM project_repositories WHERE project_id=$1 AND repository_id=2")
                    .bind(project).fetch_one(&pool).await?;
                assert_eq!(binder, member, "A refused selection must preserve the real binder");
            }
            assert_eq!(github.calls("POST", "login/device/code").len(), starts_before,
                "Observing a pending authorization must not start another device flow");
            recovered_pool.close().await;
            Ok(())
        }).await
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum AuthorizationAction {
        Retry,
        Wait,
        Start,
        None,
    }

    fn assert_authorization_step(step: &Value, expected: AuthorizationAction, cell: &str) {
        let actual = if step.is_null() {
            AuthorizationAction::None
        } else if step["action"] == "wait_for_device_approval" {
            assert_eq!(step["tool"], "read", "{cell}: {step}");
            assert_eq!(step["path"], "source?wait=github", "{cell}: {step}");
            AuthorizationAction::Wait
        } else if step["tool"] == "update"
            && matches!(
                step["path"].as_str(),
                Some("github/installations" | "github/account")
            )
        {
            AuthorizationAction::Start
        } else if step["tool"] == "read"
            && matches!(
                step["path"].as_str(),
                Some("source" | "source/repositories")
            )
        {
            AuthorizationAction::Retry
        } else {
            panic!("{cell}: unrecognized authorization step: {step}");
        };
        assert_eq!(actual, expected, "{cell}: {step}");
    }

    fn assert_authorization_advice(
        advice: &Value,
        expected: AuthorizationAction,
        required: bool,
        cell: &str,
    ) {
        let Some(advice) = advice.as_str() else {
            assert!(!required, "{cell}: missing advice: {advice}");
            return;
        };
        // "A reply of done is not proof" follows a start; it asks for no retry.
        let lower = advice
            .to_ascii_lowercase()
            .replace("a reply of done is not proof: read source again.", "");
        let starts = lower.contains("update github/installations")
            || lower.contains("update github/account");
        let waits = lower.contains("device approval is still pending")
            || lower.contains("wait for this attempt to finish or expire");
        let retries = lower.contains("retry read source")
            || lower.contains("read source again")
            || lower.contains("try reading source again")
            || lower.contains("try again in a minute");
        assert!(
            !starts || expected == AuthorizationAction::Start,
            "{cell}: {advice}"
        );
        assert!(
            !waits || expected == AuthorizationAction::Wait,
            "{cell}: {advice}"
        );
        assert!(
            !retries || expected == AuthorizationAction::Retry,
            "{cell}: {advice}"
        );
        match expected {
            AuthorizationAction::Start => assert!(!required || starts, "{cell}: {advice}"),
            AuthorizationAction::Wait => assert!(!required || waits, "{cell}: {advice}"),
            AuthorizationAction::Retry => {
                let github = crate::source::readiness::without_subscription_sign_in(advice);
                for forbidden in [
                    "github/installations",
                    "userCode",
                    "verificationUri",
                    "redirectUrl",
                    "authorize GitHub",
                    "connect GitHub",
                ] {
                    assert!(!github.contains(forbidden), "{cell}: {advice}");
                }
                assert!(
                    !required || retries || lower.contains("read source"),
                    "{cell}: {advice}"
                );
            }
            AuthorizationAction::None => {
                assert!(!starts && !waits && !retries, "{cell}: {advice}");
            }
        }
    }

    async fn authorization_precedence_matrix(
        database: &'static str,
        only: Option<(&'static str, &'static str)>,
    ) -> anyhow::Result<()> {
        use crate::github::device::{Progress, set_progress_for_test};
        use system_github_authority::fake::GitHub;
        use uuid::Uuid;
        studio_db::test_util::isolated(database, |pool| async move {
            let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
            let member: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
            let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
            let project = Uuid::new_v4();
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Authorization matrix','authorization-matrix')")
                .bind(project).bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) SELECT $1,$2,$1,$2,'project',user_id FROM memberships WHERE org_id=$2 LIMIT 1 ON CONFLICT DO NOTHING").bind(project).bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,7,'acme','Organization')")
                .bind(org).execute(&pool).await?;
            let grant = Grant {
                id: Uuid::new_v4(), actor_id: member, org_id: org,
                project_id: project, client_id: "fixture".into(),
            };
            let (github, api) = GitHub::serve().await?;
            let mut cells = 0;
            for authorization in ["good", "missing", "unknown"] {
                // Each authority has independent reach despite reusing installation IDs.
                crate::github::cache::invalidate_all();
                let holder = crate::github::access::tests::SandboxAccessStandIn::serve(&api).await?;
                // Keep the installation connected even when this member's identity is missing.
                holder.link(Uuid::new_v4());
                if authorization != "missing" {
                    holder.link(member);
                }
                sqlx::query("DELETE FROM member_github_accounts WHERE user_id=$1")
                    .bind(member).execute(&pool).await?;
                if authorization != "missing" {
                    sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login,reach) VALUES($1,$2,'writer','{\"7\":[2,3]}')")
                        .bind(member).bind(system_github_authority::fake::USER_ID as i64)
                        .execute(&pool).await?;
                }
                let app = if authorization == "unknown" {
                    GitHubApp::with_authority(
                        &api,
                        crate::github::authority::Authority::Access(
                            crate::github::access::Client::new(holder.unavailable().await?),
                        ),
                    )
                } else {
                    holder.app(&api)
                };
                for status in ["none", "waiting", "linking", "expired", "failed"] {
                    if only.is_some_and(|filter| filter != (authorization, status)) {
                        continue;
                    }
                    let progress = match status {
                        "none" => None,
                        "waiting" | "linking" | "expired" => Some(Progress::Waiting),
                        "failed" => Some(Progress::Failed("Matrix device approval failed.".into())),
                        _ => unreachable!(),
                    };
                    set_progress_for_test(&pool, org, member, progress).await?;
                    if status == "expired" {
                        sqlx::query("UPDATE github_device_codes SET expires_at=now()-interval '1 second' WHERE org_id=$1 AND user_id=$2")
                            .bind(org).bind(member).execute(&pool).await?;
                    }
                    // An admin's own link code: the admin is offered the install. A member who is
                    // not an admin starts no device code, so only an admin reads this cell.
                    if status == "linking" {
                        sqlx::query("UPDATE github_device_codes SET handle='link:'||handle WHERE org_id=$1 AND user_id=$2")
                            .bind(org).bind(member).execute(&pool).await?;
                    }
                    let mut surfaces = Vec::new();
                    for admin in [true, false] {
                        if status == "linking" && !admin {
                            continue;
                        }
                        let read = readiness_as(&state, Member::from(&grant), admin, true, &Ok(&app), None, false).await;
                        surfaces.push((admin, "readiness", read));
                    }
                    let listed = execute_with(&state, Ok(&app), &grant, LIST_OPERATION, &Value::Null).await;
                    surfaces.push((true, "list", listed));
                    set_progress_for_test(&pool, org, member, None).await?;
                    for (admin, surface, payload) in surfaces {
                        let payload = payload?;
                        cells += 1;
                        let seen = if status == "linking" { "none" } else { status };
                        let expected = match (authorization, seen) {
                            ("unknown", _) => AuthorizationAction::Retry,
                            (_, "waiting") => AuthorizationAction::Wait,
                            ("good", _) => AuthorizationAction::None,
                            ("missing", _) => AuthorizationAction::Start,
                            _ => unreachable!(),
                        };
                        let who = if admin { "admin" } else { "member" };
                        let cell = format!("{authorization}/{status}/{surface}/{who}");
                        if expected == AuthorizationAction::Start {
                            let path = if admin { "github/installations" } else { "github/account" };
                            assert_eq!(payload["githubNextStep"]["path"], path, "{cell}: {payload}");
                            if !admin {
                                // A member's start is the browser link alone.
                                assert_eq!(payload["githubNextStep"]["browserAction"], "redirectUrl", "{cell}: {payload}");
                                let next = crate::source::readiness::without_subscription_sign_in(payload["nextStep"].as_str().unwrap_or_default());
                                assert!(!next.contains("userCode"), "{cell}: {next}");
                            }
                        }
                        let authorized = match authorization {
                            "good" => json!(true),
                            "missing" => json!(false),
                            _ => Value::Null,
                        };
                        assert_eq!(payload.get("githubMemberAuthorized"), Some(&authorized), "{cell}: {payload}");
                        assert_eq!(payload["sourceReady"], false, "{cell}: {payload}");
                        if authorization == "unknown" {
                            assert_ne!(payload["githubUnavailable"], true, "{cell}: {payload}");
                        }
                        assert_eq!(payload["mustConnectGitHub"], authorization == "missing", "{cell}: {payload}");
                        assert_eq!(payload["githubDeviceCode"], seen, "{cell}: {payload}");
                        assert_authorization_step(&payload["githubNextStep"], expected, &format!("{cell}/githubNextStep"));
                        assert_authorization_advice(
                            &payload["nextStep"], expected,
                            true, &format!("{cell}/nextStep"),
                        );
                        if surface == "list" {
                            assert_authorization_step(&payload["refreshStep"], expected, &format!("{cell}/refreshStep"));
                            assert_authorization_advice(&payload["availableNote"], expected, true, &format!("{cell}/availableNote"));
                            assert_authorization_advice(
                                &payload["connectStep"], expected, authorization == "missing",
                                &format!("{cell}/connectStep"),
                            );
                            let accounts = payload["unreachableAccounts"].as_array().expect("LIST account diagnostics");
                            if authorization == "unknown" {
                                assert_eq!(accounts.len(), 1, "{cell}: {payload}");
                            }
                            for account in accounts {
                                assert_eq!(account["account"], "acme", "{cell}: {account}");
                                assert_eq!(account["reason"], "github_unavailable", "{cell}: {account}");
                                assert_eq!(account["retryable"], true, "{cell}: {account}");
                                assert_authorization_step(&account["nextStep"], AuthorizationAction::Retry, &format!("{cell}/unreachableAccounts"));
                            }
                        }
                        for advice in payload["sourceMissing"].as_array().into_iter().flatten() {
                            assert_authorization_advice(advice, expected, false, &format!("{cell}/sourceMissing"));
                        }
                    }
                }
            }
            assert_eq!(cells, if only.is_some() { 3 } else { 42 });
            assert!(github.calls("POST", "login/device/code").is_empty(),
                "Readiness and LIST must never create a device authorization");
            let flows: i64 = sqlx::query_scalar("SELECT count(*) FROM github_flows WHERE user_id=$1")
                .bind(member).fetch_one(&pool).await?;
            assert_eq!(flows, 0, "Readiness and LIST must never mint a browser authorization");
            Ok(())
        }).await
    }

    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
    async fn postgres_authorization_precedence_matrix() -> anyhow::Result<()> {
        authorization_precedence_matrix("github_authorization_matrix", None).await
    }

    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
    async fn postgres_authorization_precedence_unknown_expired() -> anyhow::Result<()> {
        authorization_precedence_matrix("github_unknown_expired", Some(("unknown", "expired")))
            .await
    }

    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
    async fn postgres_authorization_precedence_unknown_failed() -> anyhow::Result<()> {
        authorization_precedence_matrix("github_unknown_failed", Some(("unknown", "failed"))).await
    }

    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
    async fn postgres_connected_organization_preserves_second_admin_device_progress()
    -> anyhow::Result<()> {
        use crate::github::device::{Progress, set_progress_for_test};
        use system_github_authority::fake::GitHub;
        use uuid::Uuid;
        studio_db::test_util::isolated("github_connected_device", |pool| async move {
            let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
            let member: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
            let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
            let (other, project) = (Uuid::new_v4(), Uuid::new_v4());
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Connected member')")
                .bind(other).execute(&pool).await?;
            sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
                .bind(org).bind(other).execute(&pool).await?;
            sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login,reach) VALUES($1,$2,'writer','{\"1\":[2,3]}')")
                .bind(other).bind(system_github_authority::fake::USER_ID as i64).execute(&pool).await?;
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Device progress','device-progress')")
                .bind(project).bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) SELECT $1,$2,$1,$2,'project',user_id FROM memberships WHERE org_id=$2 LIMIT 1 ON CONFLICT DO NOTHING").bind(project).bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,1,'acme','Organization')")
                .bind(org).execute(&pool).await?;
            let (_, api) = GitHub::serve().await?;
            let app = GitHubApp::fixture(&api);
            let grant = Grant {
                id: Uuid::new_v4(), actor_id: member, org_id: org,
                project_id: project, client_id: "fixture".into(),
            };
            for (progress, status) in [
                (Progress::Waiting, "waiting"),
                (Progress::Expired, "expired"),
                (Progress::Failed("Ask an admin of this instance to check GitHub access.".into()), "failed"),
            ] {
                set_progress_for_test(&pool, org, member, Some(progress)).await?;
                let read = execute_with(&state, Ok(&app), &grant, READINESS_OPERATION, &Value::Null).await;
                let listed = execute_with(&state, Ok(&app), &grant, LIST_OPERATION, &Value::Null).await;
                let rejected = execute_with(&state, Ok(&app), &grant, SELECT_OPERATION, &json!({"body": "acme/two"})).await;
                let refused = selection_refusal_for(&pool, rejected, (org, member)).await?;
                set_progress_for_test(&pool, org, member, None).await?;
                let read = read?;
                let listed = listed?;
                assert_eq!(listed["githubDeviceCode"], status);
                assert_eq!(listed["refreshStep"], read["githubNextStep"]);
                assert_eq!(refused["error"]["refreshStep"], read["githubNextStep"]);
                assert_eq!(refused["error"]["githubDeviceCode"], status);
                if status == "waiting" {
                    for advice in [
                        &listed["availableNote"], &listed["connectStep"],
                        &refused["error"]["message"],
                    ] {
                        assert!(!advice.as_str().unwrap().contains("update github/installations"), "{advice}");
                    }
                    assert!(!listed["unreachableAccounts"].to_string().contains("github/installations"), "{listed}");
                }
                assert_eq!(read["canConfigure"], true);
                assert_eq!(read["githubConnected"], true);
                assert_eq!(read["githubMemberAuthorized"], false);
                assert_eq!(read["githubDeviceCode"], status);
                assert!(read.get("githubConnectLink").is_none(), "{read}");
                let next = read["nextStep"].as_str().unwrap();
                match status {
                    "waiting" => {
                        assert_eq!(read["githubNextStep"]["tool"], "read");
                        assert_eq!(read["githubNextStep"]["path"], "source?wait=github");
                        assert!(next.contains("If you have the original code and link"), "{next}");
                        for field in ["userCode", "verificationUri"] {
                            assert!(read.get(field).is_none(), "{read}");
                            assert!(read["githubNextStep"].get(field).is_none(), "{read}");
                        }
                        let expires_at: chrono::DateTime<chrono::Utc> =
                            serde_json::from_value(read["codeExpiresAt"].clone())?;
                        assert!(expires_at > chrono::Utc::now());
                        assert_eq!(read["githubNextStep"]["codeExpiresAt"], read["codeExpiresAt"]);
                        assert!(next.contains(read["codeExpiresAt"].as_str().unwrap()), "{next}");
                        assert!(!read.to_string().contains("update github/installations"), "{read}");
                        assert!(!read.to_string().contains("\"path\":\"github/installations\""), "{read}");
                    }
                    "expired" => {
                        assert_eq!(read["githubNextStep"]["tool"], "update");
                        assert_eq!(read["githubNextStep"]["path"], "github/installations");
                        assert!(next.contains("previous device code expired"), "{next}");
                        assert!(next.contains("update github/installations"), "{next}");
                    }
                    "failed" => {
                        assert_eq!(read["githubDeviceDetail"], "Ask an admin of this instance to check GitHub access.");
                        assert_eq!(read["githubNextStep"]["tool"], "update");
                        assert_eq!(read["githubNextStep"]["path"], "github/installations");
                        assert!(next.contains("update github/installations"), "{next}");
                        assert!(next.contains("Ask an admin of this instance to check GitHub access."), "{next}");
                    }
                    _ => unreachable!(),
                }
            }
            Ok(())
        }).await
    }

    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
    async fn postgres_member_connection_is_reported_without_installations() -> anyhow::Result<()> {
        use system_github_authority::fake::GitHub;
        use uuid::Uuid;
        studio_db::test_util::isolated("github_connection_state", |pool| async move {
            let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
            let member: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
            let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
            let project = Uuid::new_v4();
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Connection state','connection-state')")
                .bind(project).bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) SELECT $1,$2,$1,$2,'project',user_id FROM memberships WHERE org_id=$2 LIMIT 1 ON CONFLICT DO NOTHING").bind(project).bind(org).execute(&pool).await?;
            let grant = Grant {
                id: Uuid::new_v4(),
                actor_id: member,
                org_id: org,
                project_id: project,
                client_id: "fixture".into(),
            };
            let (_, api) = GitHub::serve().await?;
            let holder = crate::github::access::tests::SandboxAccessStandIn::serve(&api).await?;
            let app = holder.app(&api);
            let reached = reachable(&pool, &app, org, member).await?;
            assert!(
                reached.must_link,
                "No installations must not hide an unlinked member"
            );
            let read = execute_with(&state, Ok(&app), &grant, LIST_OPERATION, &Value::Null).await?;
            assert_eq!(read["githubConnected"], false);
            assert_eq!(read["githubMemberAuthorized"], false);
            assert_eq!(read["mustConnectGitHub"], true);
            assert_eq!(read["githubNextStep"]["path"], "github/installations");
            assert_device_code_guidance_with_redirect_fallback(read["connectStep"].as_str().unwrap());
            assert_device_code_guidance_with_redirect_fallback(read["availableNote"].as_str().unwrap());
            assert_eq!(read["refreshStep"]["tool"], "update");
            assert_eq!(read["refreshStep"]["path"], "github/installations");
            assert_eq!(read["repositoriesComplete"], true);
            let flows: i64 =
                sqlx::query_scalar("SELECT count(*) FROM github_flows WHERE user_id=$1")
                    .bind(member)
                    .fetch_one(&pool)
                    .await?;
            assert_eq!(flows, 0, "Reads never mint authorization links");
            sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,7,'acme','Organization')")
                .bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login,reach) VALUES($1,10,'writer','{}')")
                .bind(member).execute(&pool).await?;
            holder.link_reaching(member, "writer", &[]);
            let disconnected = execute_with(&state, Ok(&app), &grant, LIST_OPERATION, &Value::Null).await?;
            assert_eq!(disconnected["githubConnected"], true);
            assert_eq!(disconnected["githubMemberAuthorized"], true);
            assert_eq!(disconnected["available"], json!([]));
            assert_eq!(disconnected["repositoriesComplete"], false);
            assert_eq!(disconnected["unreachableAccounts"][0]["reason"], "installation_not_connected");
            assert_eq!(disconnected["unreachableAccounts"][0]["nextStep"]["path"], "github/installations");
            assert_eq!(
                [
                    read["githubNextStep"]["browserAction"].as_str(),
                    read["refreshStep"]["browserAction"].as_str(),
                    disconnected["unreachableAccounts"][0]["nextStep"]["browserAction"].as_str(),
                ],
                [Some("installUrl_if_needed_then_userCode_with_verificationUri_if_returned_otherwise_redirectUrl"); 3]
            );
            holder.link(member);
            sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,8,'stale','Organization')")
                .bind(org).execute(&pool).await?;
            let mixed = execute_with(&state, Ok(&app), &grant, LIST_OPERATION, &Value::Null).await?;
            assert!(mixed["available"].as_array().unwrap().iter().any(|repository| repository["fullName"] == "acme/two"));
            assert_eq!(mixed["unreachableAccounts"][0]["account"], "stale");
            assert_eq!(mixed["unreachableAccounts"][0]["reason"], "installation_not_connected");
            assert_eq!(mixed["repositoriesComplete"], false);
            let offline = GitHubApp::with_authority(
                &api,
                crate::github::authority::Authority::Access(
                    crate::github::access::Client::new(holder.unavailable().await?),
                ),
            );
            // Exercise the offline authority, without reusing the previous installation listing.
            crate::github::cache::invalidate_all();
            let failed = execute_with(&state, Ok(&offline), &grant, LIST_OPERATION, &Value::Null).await?;
            assert_eq!(failed["githubMemberAuthorized"], Value::Null);
            assert_eq!(failed["mustConnectGitHub"], false);
            assert_eq!(failed["available"], json!([]));
            assert_eq!(failed["repositoriesComplete"], false);
            assert_eq!(failed["unreachableAccounts"][0]["account"], "acme");
            assert_eq!(failed["unreachableAccounts"][0]["reason"], "github_unavailable");
            assert_eq!(failed["unreachableAccounts"][0]["retryable"], true);
            assert_eq!(failed["unreachableAccounts"][0]["nextStep"]["path"], "source/repositories");
            assert!(!failed["unreachableAccounts"].to_string().contains("127.0.0.1"));
            assert_eq!(failed["refreshStep"]["tool"], "read", "{failed}");
            assert_eq!(failed["refreshStep"]["path"], "source/repositories", "{failed}");
            let available_note = failed["availableNote"].as_str().expect("repository guidance");
            assert!(
                available_note.to_ascii_lowercase().contains("retry"),
                "{available_note}"
            );
            for field in [
                "availableNote", "refreshStep", "nextStep", "githubNextStep",
                "githubNextStepAdvice", "connectStep",
            ] {
                let guidance = crate::source::readiness::without_subscription_sign_in(&failed[field].to_string());
                for forbidden in [
                    "github/installations", "link_own_github_identity",
                    "userCode", "verificationUri", "redirectUrl",
                    "authorize GitHub", "connect GitHub",
                ] {
                    assert!(
                        !guidance.contains(forbidden),
                        "Unknown member authorization must retry the read, not authorize: {field}: {guidance}"
                    );
                }
            }
            Ok(())
        })
        .await
    }

    async fn lookup_recovery(
        status: (u16, Option<&'static str>),
        reason: &'static str,
        actor: &'static str,
        action: &'static str,
    ) -> anyhow::Result<()> {
        use system_github_authority::fake::GitHub;
        use uuid::Uuid;
        studio_db::test_util::isolated("github_lookup_recovery", |pool| async move {
            let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
            let member: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
            let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
            let project = Uuid::new_v4();
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Lookup recovery','lookup-recovery')")
                .bind(project).bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) SELECT $1,$2,$1,$2,'project',user_id FROM memberships WHERE org_id=$2 LIMIT 1 ON CONFLICT DO NOTHING").bind(project).bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login,reach) VALUES($1,10,'writer','{}')")
                .bind(member).execute(&pool).await?;
            sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,7,'acme','Organization')")
                .bind(org).execute(&pool).await?;
            let (_, api) = GitHub::serve().await?;
            let holder = crate::github::access::tests::SandboxAccessStandIn::serve(&api).await?;
            holder.link(member);
            holder.answer_with(Some(status));
            let app = holder.app(&api);
            let grant = Grant {
                id: Uuid::new_v4(), actor_id: member, org_id: org,
                project_id: project, client_id: "fixture".into(),
            };
            let result = execute_with(&state, Ok(&app), &grant, LIST_OPERATION, &Value::Null).await?;
            let account = &result["unreachableAccounts"][0];
            assert_eq!(account["reason"], reason);
            assert_eq!(account["retryable"], false);
            assert_eq!(account["nextStep"]["actor"], actor);
            assert_eq!(account["nextStep"]["action"], action);
            assert!(!account.to_string().contains("upstream-secret-marker"));
            assert!(!account.to_string().contains("127.0.0.1"));
            assert!(!account.to_string().contains("HTTP 418"));
            Ok(())
        }).await
    }

    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
    async fn postgres_internal_lookup_failure_directs_the_operator() -> anyhow::Result<()> {
        for status in [(200, None), (418, Some("upstream-secret-marker"))] {
            lookup_recovery(
                status,
                "sandbox_contract_mismatch",
                "operator",
                "check_studio_sandbox_access_compatibility",
            )
            .await?;
        }
        Ok(())
    }

    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
    async fn postgres_github_refusal_keeps_installation_admin_recovery() -> anyhow::Result<()> {
        lookup_recovery(
            (
                403,
                Some(system_github_authority::wire::Refusal::GitHubRefused.code()),
            ),
            "github_access_refused",
            "installation_admin",
            "check_github_access",
        )
        .await
    }

    /// One selected repository per waiting reason, and one that waits for nothing.
    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
    async fn postgres_why_a_repository_waits_is_the_same_for_whoever_asks() -> anyhow::Result<()> {
        use system_github_authority::fake::{self, GitHub};
        use uuid::Uuid;
        studio_db::test_util::isolated("github_waiting", |pool| async move {
            let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
            let admin: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
            let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
            let (unlinked, elsewhere, project) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
            for (user, name) in [(unlinked, "Unlinked"), (elsewhere, "Linked in Hamster only")] {
                sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
                    .bind(user)
                    .bind(name)
                    .execute(&pool)
                    .await?;
            }
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Waits','waits')")
                .bind(project)
                .bind(org)
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) SELECT $1,$2,$1,$2,'project',user_id FROM memberships WHERE org_id=$2 LIMIT 1 ON CONFLICT DO NOTHING").bind(project).bind(org).execute(&pool).await?;
            for (member, login) in [(admin, "writer"), (elsewhere, "two-only")] {
                sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login,reach) VALUES($1,$2,$3,'{}')")
                    .bind(member)
                    .bind(fake::user_id(login) as i64)
                    .bind(login)
                    .execute(&pool)
                    .await?;
            }
            // 8 is connected in Studio only; 404 is gone from GitHub.
            for installation in [7_i64, 8, 404] {
                sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,$2,$3,'Organization')")
                    .bind(org)
                    .bind(installation)
                    .bind(format!("owner-{installation}"))
                    .execute(&pool)
                    .await?;
            }
            let rows: [(i64, i64, &str, Option<Uuid>); 6] = [
                (8, 10, "acme/not-connected", Some(admin)),
                (404, 11, "acme/gone", Some(admin)),
                (7, 12, "acme/binder-gone", None),
                (7, 13, "acme/binder-not-linked", Some(unlinked)),
                (7, 14, "acme/binder-must-reconnect", Some(elsewhere)),
                (7, 15, "acme/ready", Some(admin)),
            ];
            for (installation, repository, name, binder) in rows {
                sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch,added_by) VALUES($1,$2,$3,$4,$5,'main',$6)")
                    .bind(project)
                    .bind(org)
                    .bind(installation)
                    .bind(repository)
                    .bind(name)
                    .bind(binder)
                    .execute(&pool)
                    .await?;
            }
            let (_, api) = GitHub::serve().await?;
            let stand_in = crate::github::access::tests::SandboxAccessStandIn::serve(&api).await?;
            // Another member's link connects 7, and 404 before it left GitHub.
            stand_in.link_with(
                Uuid::new_v4(),
                "writer",
                [(7, [15].into()), (404, [11].into())].into(),
            );
            let app = stand_in.app(&api);
            // The admin linked where the key is held; the other linked member did not.
            stand_in.link_reaching(admin, "writer", &[]);
            let answer =
                crate::github::repositories::selected(&pool, Some(&app), org, Some(project))
                    .await?;
            assert!(!answer.unavailable);
            let waiting: Vec<(String, Option<&str>)> = answer
                .repositories
                .iter()
                .map(|row| (row.full_name.clone(), row.waiting.map(|why| why.code())))
                .collect();
            let expected = vec![
                ("acme/binder-gone".to_owned(), Some("binder_gone")),
                ("acme/binder-must-reconnect".to_owned(), Some("binder_must_reconnect")),
                ("acme/binder-not-linked".to_owned(), Some("binder_not_linked")),
                ("acme/gone".to_owned(), Some("installation_gone")),
                ("acme/not-connected".to_owned(), Some("installation_not_connected")),
                ("acme/ready".to_owned(), None),
            ];
            assert_eq!(waiting, expected);
            // The admin's own reach changes what they may choose, never why a repository waits.
            let grant = Grant {
                id: Uuid::new_v4(),
                actor_id: admin,
                org_id: org,
                project_id: project,
                client_id: "fixture".into(),
            };
            let mut answers = Vec::new();
            for reached in [&[][..], &[2, 3, 10, 11, 12, 13, 14, 15][..]] {
                stand_in.link_reaching(admin, "writer", reached);
                let read =
                    execute_with(&state, Ok(&app), &grant, LIST_OPERATION, &Value::Null).await?;
                assert_eq!(read["sourceReady"], false, "{read}");
                answers.push(read["waiting"].clone());
            }
            assert_eq!(answers[0], answers[1]);
            // A sandbox access that can't say which App it holds is unavailable,
            // never "this installation has no GitHub App".
            let unanswered = execute_with(
                &state,
                Err(crate::github::app::unavailable()),
                &grant,
                LIST_OPERATION,
                &Value::Null,
            )
            .await;
            assert!(matches!(unanswered, Err(AppError::Unavailable(_))));
            assert_eq!(
                answers[0]
                    .as_array()
                    .map(|waiting| waiting.iter().map(|row| row["reason"].clone()).collect::<Vec<_>>()),
                Some(expected.iter().filter_map(|(_, why)| why.map(Value::from)).collect())
            );
            Ok(())
        })
        .await
    }

    /// Choosing a project's repositories from the agent takes Merge Git on the project, as
    /// in Source settings; exporting stays with an organization admin.
    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
    async fn postgres_a_member_who_merges_git_chooses_repositories_but_cannot_export()
    -> anyhow::Result<()> {
        use system_github_authority::fake::GitHub;
        use uuid::Uuid;
        studio_db::test_util::isolated("mcp_source_contributor", |pool| async move {
            let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
            let owner: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
            let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
            let project = Uuid::new_v4();
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Contributor','contributor')")
                .bind(project).bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
                .bind(project).bind(org).bind(owner).execute(&pool).await?;
            let mut members = Vec::new();
            for actions in [vec!["git_read", "git_write", "git_merge"], vec!["git_read"]] {
                let (user, role) = (Uuid::new_v4(), Uuid::new_v4());
                sqlx::query("INSERT INTO users(id,name) VALUES($1,'Fixture member')").bind(user).execute(&pool).await?;
                sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)").bind(org).bind(user).execute(&pool).await?;
                sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,$3,$4)")
                    .bind(role).bind(org).bind(format!("Fixture {role}")).bind(&actions).execute(&pool).await?;
                sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$2,'user',$3,$4,'allow')")
                    .bind(Uuid::new_v4()).bind(org).bind(user).bind(role).execute(&pool).await?;
                members.push(Grant { id: Uuid::new_v4(), actor_id: user, org_id: org, project_id: project, client_id: "fixture".into() });
            }
            let (contributor, reader) = (&members[0], &members[1]);
            let (_, api) = GitHub::serve().await?;
            let app = GitHubApp::fixture(&api);
            assert_eq!(execute_with(&state, Ok(&app), contributor, READINESS_OPERATION, &Value::Null).await?["canConfigure"], true);
            assert_eq!(execute_with(&state, Ok(&app), reader, READINESS_OPERATION, &Value::Null).await?["canConfigure"], false);
            assert!(matches!(execute_with(&state, Ok(&app), reader, LIST_OPERATION, &Value::Null).await, Err(AppError::Forbidden)));
            assert!(!matches!(execute_with(&state, Ok(&app), contributor, LIST_OPERATION, &Value::Null).await, Err(AppError::Forbidden)));
            // What stays with an organization admin.
            for operation in [crate::system_mcp::source_export::EXPORT_CONNECT, crate::system_mcp::source_export::EXPORT_REMOVE] {
                let args = json!({"kind": "github", "remote": "https://github.com/acme/repo"});
                let refused = crate::system_mcp::source_export::execute(&state, contributor, operation, &args).await;
                assert!(matches!(refused, Err(AppError::Forbidden)), "{operation}");
            }
            Ok(())
        }).await
    }
}
