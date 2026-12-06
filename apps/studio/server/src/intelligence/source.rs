//! Web Chief GitHub/source readiness, connection, and repository selection capabilities.
//!
//! Reuses [`crate::source::readiness`], [`crate::github`], [`crate::source::github`], and
//! [`crate::system_mcp::source`] with the exact same Casbin (`read`, `git_merge`, `manage_org`)
//! checks, while omitting Settings links so users complete GitHub setup directly inside Web Chief.
use super::{ExecutionContext, knowledge as store};
use crate::{
    AppState,
    error::{AppError, AppResult},
    github::{GitHubApp, app::Repository, repositories::Reachable},
    source::github::save,
    system_mcp::source as mcp_source,
};
use serde::Deserialize;
use serde_json::{Value, json};
use studio_core::PRODUCT_NAME;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProjectArg {
    #[serde(default)]
    project_id: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ConnectArgs {
    #[serde(default)]
    project_id: Option<Uuid>,
    #[serde(default)]
    scope: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SelectArgs {
    #[serde(default)]
    project_id: Option<Uuid>,
    repositories: Vec<String>,
}

type SelectionRow = (i64, String, String, i64);

pub async fn execute(
    state: &AppState,
    ctx: &ExecutionContext,
    operation: &str,
    args: Value,
) -> AppResult<Value> {
    match operation {
        "source.readiness" => {
            let input: ProjectArg = serde_json::from_value(args)
                .map_err(|_| AppError::Invalid("Choose a valid project.".into()))?;
            let project_id = resolve_project(state, ctx, input.project_id).await?;
            let app = GitHubApp::current().await;
            let app_ref = app.as_deref().map_err(clone_app_error);
            readiness(state, ctx, project_id, &app_ref, None).await
        }
        "source.repositories.list" => {
            let input: ProjectArg = serde_json::from_value(args)
                .map_err(|_| AppError::Invalid("Choose a valid project.".into()))?;
            let project_id = resolve_project(state, ctx, input.project_id).await?;
            let app = GitHubApp::current().await;
            let app_ref = app.as_deref().map_err(clone_app_error);
            list_repositories(state, ctx, project_id, &app_ref).await
        }
        "source.github.connect" => {
            let input: ConnectArgs = serde_json::from_value(args)
                .map_err(|_| AppError::Invalid("Choose a valid GitHub connection scope.".into()))?;
            let project_id = resolve_project(state, ctx, input.project_id).await?;
            connect_github(state, ctx, project_id, input.scope.as_deref()).await
        }
        "source.repositories.select" => {
            let input: SelectArgs = serde_json::from_value(args).map_err(|_| {
                AppError::Invalid(
                    "Name at least one repository as owner/name or owner/name@branch.".into(),
                )
            })?;
            let project_id = resolve_project(state, ctx, input.project_id).await?;
            let app = GitHubApp::current().await;
            let app_ref = app.as_deref().map_err(clone_app_error);
            select_repositories(state, ctx, project_id, &app_ref, &input.repositories).await
        }
        _ => Err(AppError::Invalid("Unsupported source operation.".into())),
    }
}

fn clone_app_error(error: &AppError) -> AppError {
    match error {
        AppError::NotConfigured(message) => AppError::NotConfigured(message.clone()),
        AppError::Unavailable(message) => AppError::Unavailable(message.clone()),
        AppError::Forbidden => AppError::Forbidden,
        AppError::NotFound => AppError::NotFound,
        AppError::Invalid(message) => AppError::Invalid(message.clone()),
        AppError::Conflict(message) => AppError::Conflict(message.clone()),
        other => AppError::Unavailable(other.to_string()),
    }
}

async fn resolve_project(
    state: &AppState,
    ctx: &ExecutionContext,
    requested: Option<Uuid>,
) -> AppResult<Uuid> {
    let project_id = requested
        .or(ctx.project_id)
        .ok_or_else(|| AppError::Invalid("Choose a project first.".into()))?;
    let mut tx = state.pool.begin().await?;
    store::guard(state, &mut tx, ctx, project_id, "read", true).await?;
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM projects WHERE id=$1 AND org_id=$2)")
            .bind(project_id)
            .bind(ctx.organization_id)
            .fetch_one(&mut *tx)
            .await?;
    tx.commit().await?;
    if !exists {
        return Err(AppError::NotFound);
    }
    Ok(project_id)
}

async fn new_repository_links(
    state: &AppState,
    org_id: Uuid,
    app: &AppResult<&GitHubApp>,
) -> AppResult<Vec<Value>> {
    let Ok(app) = app else {
        return Ok(Vec::new());
    };
    let mut connected = crate::github::repositories::installations(state, org_id).await?;
    connected.dedup_by(|a, b| a.1.eq_ignore_ascii_case(&b.1));
    Ok(connected
        .iter()
        .map(|(id, login, _)| {
            json!({
                "account": login,
                "installationId": id,
                "createUrl": app.new_repository_url(login),
                "shareWithAppUrl": app.install_url(),
            })
        })
        .collect())
}

async fn readiness(
    state: &AppState,
    ctx: &ExecutionContext,
    project_id: Uuid,
    app: &AppResult<&GitHubApp>,
    reached: Option<&Reachable>,
) -> AppResult<Value> {
    let admin = mcp_source::is_admin_member(state, ctx.actor_id, ctx.organization_id).await?;
    let manages =
        mcp_source::manages_project_source(state, ctx.actor_id, ctx.organization_id, project_id)
            .await?;
    let mut result = crate::source::readiness::delivery(
        &state.pool,
        state.config.origin(),
        ctx.organization_id,
        project_id,
        app,
    )
    .await?;
    if let Some(fields) = result.as_object_mut() {
        // Web Chief renders an inline GitHub card directly in the conversation; never send users to Settings.
        fields.remove("studioUrl");
    }
    if !admin {
        let mut tx = state.pool.begin().await?;
        let mut repositories = Vec::new();
        for source in
            crate::source::project_sources_in(&mut tx, project_id, ctx.organization_id).await?
        {
            match crate::source::require_repository_access_in(
                state,
                &mut tx,
                ctx.actor_id,
                ctx.organization_id,
                project_id,
                &source.binding,
                "git_read",
            )
            .await
            {
                Ok(()) => repositories.push(mcp_source::member_repository(
                    state.config.origin(),
                    &source,
                )),
                Err(AppError::Forbidden | AppError::NotFound) => {}
                Err(error) => return Err(error),
            }
        }
        tx.commit().await?;
        result["repositories"] = json!(repositories);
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
                    ctx.actor_id,
                )
                .await?
            }
        };
        result["githubMemberAuthorized"] = json!(authorized);
        result["mustConnectGitHub"] = json!(authorized == Some(false));
        let linked = crate::github::linked_account(&state.pool, ctx.actor_id).await?;
        result["githubLogin"] = json!(linked.map(|(_, login)| login));
        if admin {
            crate::source::readiness::with_connect_link(
                &state.pool,
                ctx.organization_id,
                ctx.actor_id,
                &mut result,
            )
            .await?;
        } else {
            crate::source::readiness::with_device_progress(
                &state.pool,
                ctx.organization_id,
                ctx.actor_id,
                &mut result,
            )
            .await?;
        }
        let answer = crate::github::repositories::selected(
            &state.pool,
            app.as_ref().ok().copied(),
            ctx.organization_id,
            Some(project_id),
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
            missing.push(json!(mcp_source::waiting_line(&row.full_name, why)));
            waiting.push(json!({
                "fullName": row.full_name,
                "reason": why.code(),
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
    result["projectId"] = json!(project_id);
    result["organizationId"] = json!(ctx.organization_id);
    result["canConfigure"] = json!(manages);
    result["canConnectInstallations"] = json!(admin);
    result["installUrl"] = json!(app.as_ref().ok().map(|app| app.install_url()));
    result["newRepository"] = json!(new_repository_links(state, ctx.organization_id, app).await?);
    result["inlineActionCard"] = json!(true);
    result["nextStep"] = json!(chief_guidance(&result, admin, manages));
    Ok(result)
}

fn chief_guidance(readiness: &Value, admin: bool, manages: bool) -> String {
    if readiness["provider"] == "our_git" {
        return format!(
            "This project uses Built-in Git in {PRODUCT_NAME}. Do not send the member to Settings."
        );
    }
    if readiness["githubAppMissing"] == true {
        return format!(
            "This {PRODUCT_NAME} installation has no GitHub app configured. Explain this plainly and do not send the member to Settings."
        );
    }
    if readiness["githubUnavailable"] == true {
        return "GitHub could not be reached right now. Ask the member to retry in a minute."
            .into();
    }
    if readiness["githubConnected"] == false {
        if admin {
            return format!(
                "{PRODUCT_NAME} shows an inline GitHub setup card directly in this conversation. Guide the member to install the GitHub app on the account that owns their code and click Connect installations right in the card (or call source_github_connect). Never tell them to go to Settings."
            );
        }
        return "GitHub is not connected yet. An organization admin needs to install and connect the GitHub app. Do not send the member to Settings.".into();
    }
    if readiness["mustConnectGitHub"] == true {
        return format!(
            "{PRODUCT_NAME} shows an inline GitHub card directly in this conversation. Ask the member to click Connect GitHub account right in the card (or call source_github_connect with scope personal) so they can see and select repositories. Never tell them to go to Settings."
        );
    }
    if readiness["sourceReady"] == true {
        return format!(
            "GitHub is connected and repositories are selected. The inline GitHub card in this conversation lets the member change repositories or create a new repository on GitHub ({PRODUCT_NAME} adds a first commit to an empty repository). Never send them to Settings."
        );
    }
    if manages {
        return format!(
            "GitHub is connected, and the inline GitHub card in this conversation lets the member select existing repositories or create a new repository on GitHub ({PRODUCT_NAME} adds a first commit to an empty repository). You can also call source_repositories_list and source_repositories_select directly. Never send them to Settings."
        );
    }
    "GitHub is connected, but a member with Merge Git permission on this project needs to select its repositories. Do not send the member to Settings.".into()
}

async fn list_repositories(
    state: &AppState,
    ctx: &ExecutionContext,
    project_id: Uuid,
    app: &AppResult<&GitHubApp>,
) -> AppResult<Value> {
    if !mcp_source::manages_project_source(state, ctx.actor_id, ctx.organization_id, project_id)
        .await?
    {
        return Err(AppError::Forbidden);
    }
    let reached = mcp_source::granted_for(state, app, ctx.organization_id, ctx.actor_id).await?;
    let selected: Vec<SelectionRow> = sqlx::query_as(
        "SELECT repository_id,COALESCE(base_branch,default_branch),full_name,installation_id FROM project_repositories WHERE project_id=$1 AND org_id=$2",
    )
    .bind(project_id)
    .bind(ctx.organization_id)
    .fetch_all(&state.pool)
    .await?;
    let available: Vec<Value> = reached
        .all
        .iter()
        .map(|(installation, account, repo)| {
            let base = selected
                .iter()
                .find(|(id, ..)| *id == repo.id as i64)
                .map(|(_, branch, ..)| branch);
            json!({
                "id": repo.id,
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
    let mut result = readiness(state, ctx, project_id, app, Some(&reached)).await?;
    result["available"] = json!(available);
    result["unreachableAccounts"] = json!(
        reached
            .unreachable
            .iter()
            .map(|account| json!({
                "installationId": account.installation_id,
                "account": account.account,
                "reason": account.reason,
                "retryable": account.retryable,
            }))
            .collect::<Vec<_>>()
    );
    result["repositoriesComplete"] = json!(reached.unreachable.is_empty());
    Ok(result)
}

async fn connect_github(
    state: &AppState,
    ctx: &ExecutionContext,
    project_id: Uuid,
    requested_scope: Option<&str>,
) -> AppResult<Value> {
    let scope = match requested_scope {
        Some("organization") => "organization",
        Some("personal") => "personal",
        Some(_) => {
            return Err(AppError::Invalid(
                "Choose organization or personal for the GitHub connection scope.".into(),
            ));
        }
        None => {
            let connected: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM github_installations WHERE org_id=$1)",
            )
            .bind(ctx.organization_id)
            .fetch_one(&state.pool)
            .await?;
            let admin =
                mcp_source::is_admin_member(state, ctx.actor_id, ctx.organization_id).await?;
            if admin && !connected {
                "organization"
            } else {
                "personal"
            }
        }
    };
    let mut started = if scope == "organization" {
        crate::github::begin_install(state, ctx.actor_id, ctx.organization_id, false).await?
    } else {
        if ctx.audience.iter().any(|id| *id != ctx.actor_id) {
            return Err(AppError::Forbidden);
        }
        crate::github::begin_link_browser(state, ctx.actor_id).await?
    };
    started["scope"] = json!(scope);
    started["projectId"] = json!(project_id);
    started["organizationId"] = json!(ctx.organization_id);
    started["inlineActionCard"] = json!(true);
    started["nextStep"] = json!(format!(
        "{PRODUCT_NAME} displays an inline GitHub action card directly in this conversation so the member can finish connecting right here. Never tell them to go to Settings."
    ));
    Ok(started)
}

async fn select_repositories(
    state: &AppState,
    ctx: &ExecutionContext,
    project_id: Uuid,
    app: &AppResult<&GitHubApp>,
    repositories: &[String],
) -> AppResult<Value> {
    if !mcp_source::manages_project_source(state, ctx.actor_id, ctx.organization_id, project_id)
        .await?
    {
        return Err(AppError::Forbidden);
    }
    let reached = mcp_source::granted_for(state, app, ctx.organization_id, ctx.actor_id).await?;
    let current_state = readiness(state, ctx, project_id, app, Some(&reached)).await?;
    if current_state["provider"] == "our_git" {
        return Err(AppError::Conflict(format!(
            "This project uses Built-in Git in {PRODUCT_NAME}, so GitHub repositories cannot be selected here."
        )));
    }
    let picks = mcp_source::parse_picks(&repositories.join("\n"))?;
    let current: Vec<SelectionRow> = sqlx::query_as(
        "SELECT repository_id,COALESCE(base_branch,default_branch),full_name,installation_id FROM project_repositories WHERE project_id=$1 AND org_id=$2",
    )
    .bind(project_id)
    .bind(ctx.organization_id)
    .fetch_all(&state.pool)
    .await?;
    let kept = current
        .iter()
        .filter(|(id, ..)| !reached.all.iter().any(|(_, _, repo)| repo.id as i64 == *id))
        .map(|(id, branch, name, installation)| {
            let repo = Repository {
                id: *id as u64,
                full_name: name.clone(),
                default_branch: branch.clone(),
                private: true,
            };
            (*installation, String::new(), repo)
        });
    let candidates: Vec<_> = reached.all.iter().cloned().chain(kept).collect();
    let chosen =
        mcp_source::resolve_picks(&picks, &candidates, reached.must_link, &reached.unreachable)?;
    save(state, ctx.actor_id, ctx.organization_id, project_id, chosen).await?;
    list_repositories(state, ctx, project_id, app).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chief_guidance_never_links_to_settings_or_says_studio() {
        let cases = [
            (json!({"provider": "our_git"}), true, true),
            (
                json!({"provider": "github", "githubAppMissing": true}),
                true,
                true,
            ),
            (
                json!({"provider": "github", "githubUnavailable": true}),
                true,
                true,
            ),
            (
                json!({"provider": "github", "githubConnected": false}),
                true,
                true,
            ),
            (
                json!({"provider": "github", "githubConnected": false}),
                false,
                false,
            ),
            (
                json!({"provider": "github", "githubConnected": true, "mustConnectGitHub": true}),
                true,
                true,
            ),
            (
                json!({"provider": "github", "githubConnected": true, "sourceReady": false}),
                true,
                true,
            ),
            (
                json!({"provider": "github", "githubConnected": true, "sourceReady": false}),
                false,
                false,
            ),
            (
                json!({"provider": "github", "githubConnected": true, "sourceReady": true}),
                true,
                true,
            ),
        ];
        for (state, admin, manages) in cases {
            let guidance = chief_guidance(&state, admin, manages);
            assert!(!guidance.contains("#settings"), "{guidance}");
            assert!(!guidance.contains("Studio"), "{guidance}");
            assert!(!guidance.contains("Supabuild"), "{guidance}");
        }
    }
}
