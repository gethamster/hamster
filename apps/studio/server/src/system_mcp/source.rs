//! `read source`, and `read`/`update source/repositories`: the person picks their
//! project's GitHub repositories and base branches from their agent. Choosing repositories
//! is an organization admin's setting, so, like a person's own decision, it runs under the
//! member's own `manage_org` authority rather than the grant's project ceiling, and only
//! ever for the grant's own project.
use crate::{
    AppState,
    agent_access::Grant,
    error::{AppError, AppResult},
    github::{
        GitHubApp,
        app::Repository,
        repositories::{Reachable, reachable},
    },
    source::github::{MAX_PROJECT_REPOSITORIES, Selected, save},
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
    match GitHubApp::configured().await {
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
    if operation == READINESS_OPERATION {
        if args["wait"] == "github" {
            crate::github::device::until_settled(state, grant.org_id, grant.actor_id).await;
        }
        return readiness_as(state, grant, admin).await;
    }
    if !admin {
        return Err(AppError::Forbidden);
    }
    let Reachable {
        all: available,
        unreachable,
        must_link,
    } = granted(state, &app, grant).await?;
    if operation == SELECT_OPERATION {
        // GitHub only: choosing GitHub repositories here would silently switch a project off
        // its Our Git source, so that switch stays a deliberate step in Studio.
        let current = readiness_as(state, grant, true).await?;
        if current["provider"] == "our_git" {
            return Err(AppError::Conflict(format!(
                "This project uses Our Git. Switching it to GitHub is done in Supabuild at {}, not here.",
                current["studioUrl"].as_str().unwrap_or_default()
            )));
        }
        let picks = parse(args["body"].as_str().unwrap_or_default())?;
        // A repository already selected stays with its binder, reached or not.
        let current: Vec<Selection> = sqlx::query_as(
            "SELECT repository_id,COALESCE(base_branch,default_branch),full_name,installation_id FROM project_repositories WHERE project_id=$1 AND org_id=$2",
        )
        .bind(grant.project_id)
        .bind(grant.org_id)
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
        let chosen = resolve(&picks, &candidates, must_link)?;
        save(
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
    // Why a selected repository waits, the same for whoever asks.
    let answer = crate::github::repositories::selected(
        &state.pool,
        app.as_ref().ok().copied(),
        grant.org_id,
        Some(grant.project_id),
    )
    .await?;
    let mut result = readiness_as(state, grant, true).await?;
    result["available"] = json!(repositories);
    // Reach is what GitHub listed for the member when they last connected.
    result["availableNote"] = json!(
        "These are the repositories the member could push to when they last connected GitHub; if one is missing, they reconnect GitHub in Supabuild settings to refresh it."
    );
    if must_link {
        result["mustConnectGitHub"] = json!(true);
        result["connectStep"] = json!(MUST_CONNECT);
    }
    result["unreachableAccounts"] = json!(
        unreachable
            .iter()
            .map(|(_, account)| account)
            .collect::<Vec<_>>()
    );
    let waiting: Vec<_> = answer
        .repositories
        .iter()
        .filter_map(|row| Some((row.full_name.as_str(), row.waiting?)))
        .collect();
    if result["provider"] == "github" && (answer.unavailable || !waiting.is_empty()) {
        let mut missing: Vec<Value> = waiting
            .iter()
            .map(|(name, why)| json!(format!("{name} waits: {}.", step(*why))))
            .collect();
        if answer.unavailable {
            // Waiting reasons are unknown until the key holder answers again.
            result["githubUnavailable"] = json!(true);
            missing.push(json!(
                "GitHub could not be checked right now, so whether these repositories get GitHub access is unknown; read source again shortly."
            ));
        }
        if !waiting.is_empty() {
            result["waiting"] = json!(
                waiting
                    .iter()
                    .map(|(name, why)| json!({"fullName": name, "reason": why.code()}))
                    .collect::<Vec<_>>()
            );
        }
        result["sourceReady"] = json!(false);
        if let Some(existing) = result["sourceMissing"].as_array_mut() {
            existing.extend(missing);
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
    if admin {
        crate::source::readiness::with_connect_link(
            &state.pool,
            grant.org_id,
            grant.actor_id,
            &mut result,
        )
        .await?;
    }
    crate::source::readiness::for_member(&mut result, admin);
    Ok(result)
}

/// The repositories the member may choose in the organization's connected
/// GitHub installations: what GitHub listed them able to push to when they last
/// connected GitHub.
async fn granted(
    state: &AppState,
    app: &AppResult<&GitHubApp>,
    grant: &Grant,
) -> AppResult<Reachable> {
    match app {
        Ok(app) => return reachable(&state.pool, app, grant.org_id, grant.actor_id).await,
        Err(AppError::NotConfigured(_)) => {}
        // Sandbox access can't say which App it holds yet: not "no App".
        Err(_) => return Err(crate::github::app::unavailable()),
    }
    let connected: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM github_installations WHERE org_id=$1)")
            .bind(grant.org_id)
            .fetch_one(&state.pool)
            .await?;
    match connected {
        true => Err(AppError::NotConfigured(
            "This installation has no GitHub App configured.".into(),
        )),
        false => Ok(Reachable::default()),
    }
}

/// The same words GitHub settings use for a member with nothing listed.
const MUST_CONNECT: &str = "Connect your own GitHub account (or reconnect it once) to list the repositories you can push to.";

/// A project's selected repository: id, base branch, full name, installation.
type Selection = (i64, String, String, i64);

/// What a person does so a waiting repository gets GitHub access again.
fn step(why: crate::github::repositories::Waiting) -> &'static str {
    use crate::github::repositories::Waiting;
    match why {
        Waiting::InstallationNotConnected => {
            "a member who can push to one of its repositories connects (or reconnects) their GitHub account in Supabuild settings"
        }
        Waiting::InstallationGone => {
            "GitHub no longer has the App installed there; install it again, or disconnect it in Supabuild settings"
        }
        Waiting::BinderGone => {
            "the member who chose it is no longer in Supabuild; a manager who can push to it removes it, saves, and chooses it again"
        }
        Waiting::BinderNotLinked => {
            "the member who chose it connects their GitHub account in Supabuild settings, or a manager who can push to it removes it, saves, and chooses it again"
        }
        Waiting::BinderMustReconnect => {
            "the member who chose it reconnects their GitHub account once in Supabuild settings, or a manager who can push to it removes it, saves, and chooses it again"
        }
    }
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
    must_link: bool,
) -> AppResult<Vec<Selected>> {
    picks
        .iter()
        .map(|(name, branch)| {
            let (installation, _, repo) = available
                .iter()
                .find(|(_, _, repo)| repo.full_name.eq_ignore_ascii_case(name))
                .ok_or_else(|| match must_link {
                    true => AppError::Invalid(MUST_CONNECT.into()),
                    false => AppError::Invalid(format!(
                        "{name} isn't one you could push to when you last connected GitHub. Pick one from read source/repositories, or reconnect GitHub in Supabuild settings to refresh them."
                    )),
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
        let chosen = resolve(&picks[..2], &available, false).unwrap();
        assert_eq!(chosen[0].repository_id, 1);
        assert_eq!(chosen[0].base_branch.as_deref(), Some("release/1"));
        assert_eq!(chosen[1].repository_id, 2);
        assert!(
            resolve(&picks, &available, false).is_err(),
            "acme/docs isn't among them"
        );
    }

    #[test]
    fn a_member_with_nothing_listed_is_told_to_connect_github() {
        let picks = parse("acme/web\n").unwrap();
        let refused = resolve(&picks, &[], true).err();
        assert!(
            matches!(&refused, Some(AppError::Invalid(message)) if message == MUST_CONNECT),
            "{refused:?}"
        );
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
            for (user, name) in [(unlinked, "Unlinked"), (elsewhere, "Linked in Supabuild only")] {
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
}
