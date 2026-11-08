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
    source::github::{MAX_PROJECT_REPOSITORIES, Selected, replace},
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
    let admin = is_admin(state, grant).await?;
    if operation == READINESS_OPERATION {
        return readiness_as(state, grant, admin).await;
    }
    if !admin {
        return Err(AppError::Forbidden);
    }
    let Granted {
        all: available,
        unreachable,
    } = granted(state, grant).await?;
    if operation == SELECT_OPERATION {
        // GitHub only: choosing GitHub repositories here would silently switch a project off
        // its Our Git source, so that switch stays a deliberate step in Studio.
        let current = readiness_as(state, grant, true).await?;
        if current["provider"] == "our_git" {
            return Err(AppError::Conflict(format!(
                "This project uses Our Git. Switching it to GitHub is done in Studio at {}, not here.",
                current["studioUrl"].as_str().unwrap_or_default()
            )));
        }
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
    let selected: Vec<Selection> = sqlx::query_as(
        "SELECT repository_id,COALESCE(base_branch,default_branch),full_name,installation_id FROM project_repositories WHERE project_id=$1 AND org_id=$2",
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
    // Report repositories GitHub no longer grants without blocking delivery in the project.
    let revoked = revoked(&selected, &available, &unreachable);
    let mut result = readiness_as(state, grant, true).await?;
    result["available"] = json!(repositories);
    result["unreachableAccounts"] = json!(
        unreachable
            .iter()
            .map(|(_, account)| account)
            .collect::<Vec<_>>()
    );
    if result["provider"] == "github" && !revoked.is_empty() {
        let step = format!(
            "{} {} no longer granted to Studio's GitHub App: grant access again in GitHub, or choose other repositories.",
            revoked.join(", "),
            if revoked.len() == 1 { "is" } else { "are" }
        );
        result["notGranted"] = json!(revoked);
        result["sourceReady"] = json!(false);
        if let Some(missing) = result["sourceMissing"].as_array_mut() {
            missing.push(json!(step));
        }
        crate::source::readiness::for_member(&mut result, true);
    }
    Ok(result)
}

/// `read source` for the grant's member, as `read /` also shows it.
pub(super) async fn readiness(state: &AppState, grant: &Grant) -> AppResult<Value> {
    let admin = is_admin(state, grant).await?;
    readiness_as(state, grant, admin).await
}

/// The member's own `manage_org`, not the grant's project ceiling.
async fn is_admin(state: &AppState, grant: &Grant) -> AppResult<bool> {
    match state
        .authz
        .check(grant.actor_id, grant.org_id, grant.org_id, "manage_org")
        .await
    {
        Ok(_) => Ok(true),
        Err(AppError::Forbidden | AppError::NotFound) => Ok(false),
        Err(other) => Err(other),
    }
}

async fn readiness_as(state: &AppState, grant: &Grant, admin: bool) -> AppResult<Value> {
    let mut result = crate::source::readiness::delivery(
        &state.pool,
        state.config.origin(),
        grant.org_id,
        grant.project_id,
    )
    .await?;
    if !admin {
        let mut tx = state.pool.begin().await?;
        let mut repositories = Vec::new();
        for source in
            crate::source::project_sources_in(&mut tx, grant.project_id, grant.org_id).await?
        {
            match crate::source::require_repository_access_in(
                state,
                &mut tx,
                grant.actor_id,
                grant.org_id,
                grant.project_id,
                &source.binding,
                "git_read",
            )
            .await
            {
                Ok(()) => repositories.push(json!({
                    "fullName": source.binding.full_name,
                    "baseBranch": source.binding.base_branch,
                })),
                Err(AppError::Forbidden | AppError::NotFound) => {}
                Err(error) => return Err(error),
            }
        }
        tx.commit().await?;
        result["repositories"] = json!(repositories);
    }
    crate::source::readiness::with_subscription(
        &state.pool,
        grant.org_id,
        grant.actor_id,
        &mut result,
    )
    .await?;
    crate::source::readiness::for_member(&mut result, admin);
    Ok(result)
}

/// Every repository the organization's connected GitHub installations grant the App now.
async fn granted(state: &AppState, grant: &Grant) -> AppResult<Granted> {
    let installations: Vec<(i64, String)> = sqlx::query_as(
        "SELECT installation_id,account_login FROM github_installations WHERE org_id=$1 ORDER BY account_login",
    )
    .bind(grant.org_id)
    .fetch_all(&state.pool)
    .await?;
    if installations.is_empty() {
        return Ok(Granted {
            all: Vec::new(),
            unreachable: Vec::new(),
        });
    }
    let app = GitHubApp::configured()?;
    let mut all = Vec::new();
    let mut unreachable = Vec::new();
    for (installation, account) in installations {
        // One uninstalled or failing account must not hide every other account's repositories.
        match app.repositories(installation as u64).await {
            Ok(repositories) => all.extend(
                repositories
                    .into_iter()
                    .map(|repo| (installation, account.clone(), repo)),
            ),
            Err(error) => {
                tracing::warn!(%installation, %error, "GitHub installation repositories unavailable");
                unreachable.push((installation, account));
            }
        }
    }
    Ok(Granted { all, unreachable })
}

struct Granted {
    all: Vec<(i64, String, Repository)>,
    /// Connected accounts GitHub didn't answer for (uninstalled, suspended or failing).
    unreachable: Vec<(i64, String)>,
}

/// A project's selected repository: id, base branch, full name, installation.
type Selection = (i64, String, String, i64);

/// Selected repositories GitHub no longer grants, among accounts that answered.
fn revoked<'s>(
    selected: &'s [Selection],
    available: &[(i64, String, Repository)],
    unreachable: &[(i64, String)],
) -> Vec<&'s str> {
    selected
        .iter()
        .filter(|(id, _, _, installation)| {
            !unreachable.iter().any(|(i, _)| i == installation)
                && !available.iter().any(|(_, _, repo)| repo.id as i64 == *id)
        })
        .map(|(_, _, name, _)| name.as_str())
        .collect()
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

    #[test]
    fn a_selection_github_stopped_granting_is_revoked_unless_its_account_is_unreachable() {
        let available = vec![(7, "acme".to_owned(), repo(1, "acme/web"))];
        let selected = vec![
            (1, "main".to_owned(), "acme/web".to_owned(), 7),
            (2, "main".to_owned(), "acme/old".to_owned(), 7),
            (3, "main".to_owned(), "other/app".to_owned(), 9),
        ];
        assert_eq!(
            revoked(&selected, &available, &[(9, "other".into())]),
            ["acme/old"]
        );
        assert_eq!(
            revoked(&selected, &available, &[]),
            ["acme/old", "other/app"]
        );
    }
}
