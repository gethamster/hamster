//! `read source`, and `read`/`update source/repositories`: the person picks their
//! project's GitHub repositories and base branches from their agent. Choosing repositories
//! is an organization admin's setting, so, like a person's own decision, it runs under the
//! member's own `manage_org` authority rather than the grant's project ceiling, and only
//! ever for the grant's own project.
use crate::{
    AppState,
    agent_access::Grant,
    error::{AppError, AppResult},
    github::{GitHubApp, app::Repository},
    source::github::{Selected, replace},
};
use serde_json::{Value, json};

pub const READINESS_OPERATION: &str = "source.get";
pub const LIST_OPERATION: &str = "source.repositories";
pub const SELECT_OPERATION: &str = "source.select";

pub(super) async fn execute(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    args: &Value,
) -> AppResult<Value> {
    let admin = match state
        .authz
        .check(grant.actor_id, grant.org_id, grant.org_id, "manage_org")
        .await
    {
        Ok(_) => true,
        Err(AppError::Forbidden | AppError::NotFound) => false,
        Err(other) => return Err(other),
    };
    if operation == READINESS_OPERATION {
        return readiness(state, grant, admin).await;
    }
    if !admin {
        return Err(AppError::Forbidden);
    }
    let available = granted(state, grant).await?;
    if operation == SELECT_OPERATION {
        let picks = parse(args["body"].as_str().unwrap_or_default())?;
        let chosen = resolve(&picks, &available)?;
        replace(
            state,
            grant.actor_id,
            grant.org_id,
            grant.project_id,
            chosen,
        )
        .await?;
    }
    let selected: Vec<(i64, String)> = sqlx::query_as(
        "SELECT repository_id,COALESCE(base_branch,default_branch) FROM project_repositories WHERE project_id=$1 AND org_id=$2",
    )
    .bind(grant.project_id)
    .bind(grant.org_id)
    .fetch_all(&state.pool)
    .await?;
    let repositories: Vec<Value> = available
        .iter()
        .map(|(installation, account, repo)| {
            let base = selected
                .iter()
                .find(|(id, _)| *id == repo.id as i64)
                .map(|(_, branch)| branch);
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
    let mut result = readiness(state, grant, true).await?;
    result["available"] = json!(repositories);
    Ok(result)
}

async fn readiness(state: &AppState, grant: &Grant, admin: bool) -> AppResult<Value> {
    let mut result = crate::source::readiness::delivery(
        &state.pool,
        state.config.origin(),
        grant.org_id,
        grant.project_id,
    )
    .await?;
    crate::source::readiness::for_member(&mut result, admin);
    Ok(result)
}

/// Every repository the organization's connected GitHub installations grant the App now.
async fn granted(state: &AppState, grant: &Grant) -> AppResult<Vec<(i64, String, Repository)>> {
    let installations: Vec<(i64, String)> = sqlx::query_as(
        "SELECT installation_id,account_login FROM github_installations WHERE org_id=$1 ORDER BY account_login",
    )
    .bind(grant.org_id)
    .fetch_all(&state.pool)
    .await?;
    if installations.is_empty() {
        return Ok(Vec::new());
    }
    let app = GitHubApp::configured()?;
    let mut all = Vec::new();
    for (installation, account) in installations {
        for repo in app.repositories(installation as u64).await? {
            all.push((installation, account.clone(), repo));
        }
    }
    Ok(all)
}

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
) -> AppResult<Vec<Selected>> {
    picks
        .iter()
        .map(|(name, branch)| {
            let (installation, _, repo) = available
                .iter()
                .find(|(_, _, repo)| repo.full_name.eq_ignore_ascii_case(name))
                .ok_or_else(|| {
                    AppError::Invalid(format!(
                        "{name} isn't granted to the GitHub App. Pick one from read source/repositories, or grant it to the App in GitHub first."
                    ))
                })?;
            Ok(Selected {
                installation_id: *installation,
                repository_id: repo.id as i64,
                base_branch: branch.clone(),
            })
        })
        .collect()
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
        let chosen = resolve(&picks[..2], &available).unwrap();
        assert_eq!(chosen[0].repository_id, 1);
        assert_eq!(chosen[0].base_branch.as_deref(), Some("release/1"));
        assert_eq!(chosen[1].repository_id, 2);
        assert!(
            resolve(&picks, &available).is_err(),
            "acme/docs isn't granted"
        );
    }
}
