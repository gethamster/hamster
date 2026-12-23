//! `create source/our-git/repositories`, `update source/export`, `update source/export/removal`
//! and `read source?wait=export`: set up a project on Our Git and keep a copy of it on another
//! Git host from the member's agent. Each runs the operation the Source settings page runs
//! (`source::agent`), under the member's own `manage_org`. `update source/export` without a
//! body returns the Supabuild page where the person enters the access token. With the token
//! as body it connects the export at once, for a person who chose to paste it in chat.
use crate::{
    AppState,
    agent_access::Grant,
    error::{AppError, AppResult},
    source::agent,
};
use serde_json::{Value, json};
use std::{future::Future, time::Duration};

pub const OUR_GIT_CREATE: &str = "source.our_git.create";
pub const EXPORT_CONNECT: &str = "source.export.connect";
pub const EXPORT_REMOVE: &str = "source.export.remove";
pub const EXPORT_MODE: &str = "source.export.mode";
pub const EXPORT_IMPORT: &str = "source.export.import";
pub const OPERATIONS: [&str; 5] = [
    OUR_GIT_CREATE,
    EXPORT_CONNECT,
    EXPORT_REMOVE,
    EXPORT_MODE,
    EXPORT_IMPORT,
];

/// How long `read source?wait=export` holds, and how often it looks again.
const WAIT_CAP: Duration = Duration::from_secs(45);
const WAIT_STEP: Duration = Duration::from_secs(2);

pub(super) async fn execute(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    args: &Value,
) -> AppResult<Value> {
    match operation {
        OUR_GIT_CREATE => {
            let key = args["operationId"].as_str().unwrap_or_default();
            agent::create_repository(
                state,
                grant.actor_id,
                grant.org_id,
                grant.project_id,
                super::tools::change_operation(OUR_GIT_CREATE, grant, key),
                args["body"].as_str().unwrap_or_default(),
                args["branch"].as_str(),
            )
            .await
        }
        EXPORT_CONNECT => {
            let kind = args["kind"].as_str().unwrap_or_default();
            let remote = args["remote"].as_str().unwrap_or_default();
            // A pasted token often ends with a line break.
            let token = args["body"].as_str().unwrap_or_default().trim();
            let mut result = if token.is_empty() {
                let mut result = agent::export_connect(
                    state,
                    grant.actor_id,
                    grant.org_id,
                    grant.project_id,
                    kind,
                    remote,
                )
                .await?;
                result["guidance"] = json!(connect_guidance(&result));
                result
            } else {
                let mut result = agent::export_save(
                    state,
                    grant.actor_id,
                    grant.org_id,
                    grant.project_id,
                    kind,
                    remote,
                    token,
                )
                .await?;
                result["guidance"] = json!(SAVED);
                result
            };
            result["readAfter"] = json!({
                "tool": "read",
                "path": format!(
                    "source?wait=export&remote={}",
                    super::tools::percent_encode(result["remote"].as_str().unwrap_or_default())
                ),
            });
            Ok(result)
        }
        EXPORT_REMOVE => {
            let mut result =
                agent::export_remove(state, grant.actor_id, grant.org_id, grant.project_id).await?;
            result["message"] = json!(if result["removed"] == true {
                "The export is removed and its access token is revoked. The repository on the other host is not changed."
            } else {
                "The selected repository has no export to remove."
            });
            Ok(result)
        }
        EXPORT_MODE => {
            let mode = args["mode"].as_str().unwrap_or_default();
            let mut result =
                agent::export_mode(state, grant.actor_id, grant.org_id, grant.project_id, mode)
                    .await?;
            result["guidance"] = json!(
                "Sync mode is now mirror_only. Our Git owns the base branch; commits made on the other Git host pause the export until imported or force-synced."
            );
            result["readAfter"] = json!({
                "tool": "read",
                "path": "source",
            });
            Ok(result)
        }
        EXPORT_IMPORT => {
            let mut result =
                agent::export_import(state, grant.actor_id, grant.org_id, grant.project_id).await?;
            result["guidance"] = json!(import_guidance(&result));
            result["readAfter"] = json!({
                "tool": "read",
                "path": "source",
            });
            Ok(result)
        }
        _ => Err(AppError::Invalid("Unsupported source operation.".into())),
    }
}

const SAVED: &str = "The export is connected in mirror_only mode and its first push has started. Do not repeat the access token in any message. Call read with readAfter.path: it waits up to 45 seconds and ends with the export's state.";

/// What the agent tells the person, and what it does next.
fn connect_guidance(result: &Value) -> String {
    let host = result["host"].as_str().unwrap_or_default();
    format!(
        "Nothing is connected yet. The repository on {host} must be empty: no README and no files. New exports start in mirror_only mode. Send the person connectUrl first: they check that the host shown is {host}, paste an access token that can write repository contents and pull requests, and save. Then call read with readAfter.path: it waits up to 45 seconds and ends with the export's state. Say once that they can paste the token in this chat instead, and that it then stays in this chat's history, so a token for this one repository with a short expiry is best. Only if they paste it, call this path again with the token as body. Never put the token in a path or an address, and never repeat it."
    )
}

fn import_guidance(result: &Value) -> String {
    let outcome = result["import"]["outcome"].as_str().unwrap_or_default();
    match outcome {
        "conflict" => {
            let branch = result["import"]["branch"].as_str().unwrap_or_default();
            let paths: Vec<String> = result["import"]["conflicts"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            let listed = crate::source::landing::listed(&paths);
            format!(
                "The remote commits conflict with Our Git in {listed}. They were pushed to branch {branch} in Our Git. Fetch {branch}, merge the base branch into it, resolve the conflicts, push, then raise it on a thread with create threads/<threadId>/changes?key=<key>&repository=<repositoryId>&branch={branch}&head=<sha>&title=<title> (attach evidence or a description covering it if screens changed). After that change merges, the export continues."
            )
        }
        "up_to_date" => "Our Git and the other Git host are already at the same commit.".into(),
        _ => "Imported commits from the other Git host into Our Git. The export is up to date."
            .into(),
    }
}

/// Hold `read source` until the project's export to `args.remote` has finished its first
/// push, failed or diverged. At the cap the read returns the current state.
pub(super) async fn wait(state: &AppState, grant: &Grant, args: &Value) -> AppResult<()> {
    let Some(remote) = args["remote"].as_str() else {
        return Err(AppError::Invalid(
            "Add &remote=<the export's HTTPS address> to wait for an export.".into(),
        ));
    };
    let remote = agent::normal_remote(remote);
    wait_until(WAIT_CAP, WAIT_STEP, || async {
        let found = agent::export_state(&state.pool, grant.project_id, &remote).await?;
        Ok(found.is_some_and(|found| agent::export_settled(&found)))
    })
    .await
    .map(|_| ())
}

/// Look until `check` is true or `cap` ends; whether it was true.
async fn wait_until<F, Fut>(cap: Duration, step: Duration, mut check: F) -> AppResult<bool>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = AppResult<bool>>,
{
    let deadline = tokio::time::Instant::now() + cap;
    loop {
        if check().await? {
            return Ok(true);
        }
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return Ok(false);
        }
        tokio::time::sleep(step.min(left)).await;
    }
}

/// The offer after a submission: keep a copy on another Git host. Only for an Our Git
/// change in a repository with no export, when this installation can keep a token and the
/// member can connect one. A failed lookup leaves the submission result as it is.
pub(super) async fn with_export_offer(state: &AppState, grant: &Grant, receipt: &mut Value) {
    let Some(repository) = offer_candidate(receipt).map(str::to_owned) else {
        return;
    };
    let repository = repository.as_str();
    let due = async {
        state
            .authz
            .check(grant.actor_id, grant.org_id, grant.org_id, "manage_org")
            .await?;
        agent::export_offer_due(&state.pool, grant.project_id, repository).await
    };
    match due.await {
        Ok(true) => {
            let only = agent::selected_repository(state, grant.org_id, grant.project_id).await;
            let elsewhere = !matches!(only, Ok(Some(only)) if only.to_string() == repository);
            receipt["exportOffer"] = export_offer(elsewhere.then(|| {
                crate::source::readiness::settings_url(state.config.origin(), grant.project_id)
            }));
        }
        Ok(false) | Err(AppError::Forbidden | AppError::NotFound) => {}
        Err(error) => tracing::warn!(?error, "System MCP could not check the export offer"),
    }
}

/// The repository of a submission in Our Git; a GitHub change never gets the offer.
fn offer_candidate(receipt: &Value) -> Option<&str> {
    (receipt["provider"] == "our_git")
        .then(|| receipt["repositoryId"].as_str())
        .flatten()
}

/// `page` is the Source settings page, where the person connects the export when the project's
/// repositories leave `source/export` unable to say which one.
fn export_offer(page: Option<String>) -> Value {
    let connect = page.map_or_else(
        || "ask which host and the HTTPS address of an empty repository there (no README), then call update source/export?kind=<host>&remote=<address> with no body and follow its guidance".into(),
        |page| format!("send the person to {page}"),
    );
    json!({
        "ask": concat!("Do you want to keep a copy of this repository on GitHub, GitLab, Bitbucket or Gitea? This change then appears there as a pull request. Review and merge stay in ", studio_core::product_name!(), "."),
        "howToAsk": format!("Ask once per conversation, as one yes-or-no question. Do not repeat it after an answer or if you already offered it. If they say yes, {connect}. A pull request for this change, already submitted, opens after the export is connected."),
        "onNo": "Do not ask again in this conversation.",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Which of an export's states end the wait for the matching address only.
    #[tokio::test]
    async fn the_wait_ends_on_a_finished_push_and_keeps_waiting_while_pending() {
        let cap = Duration::from_millis(60);
        let step = Duration::from_millis(5);
        for (state, ends) in [
            ("current", true),
            ("failed", true),
            ("diverged", true),
            ("pending", false),
        ] {
            let ended = wait_until(cap, step, || async { Ok(agent::export_settled(state)) })
                .await
                .unwrap();
            assert_eq!(ended, ends, "{state}");
        }
        // An export for another address, or none, never ends it.
        assert!(
            !wait_until(cap, step, || async {
                Ok(None::<&str>.is_some_and(agent::export_settled))
            })
            .await
            .unwrap()
        );
    }

    #[tokio::test]
    async fn the_wait_returns_when_the_push_finishes_during_it() {
        let looks = AtomicUsize::new(0);
        let ended = wait_until(Duration::from_secs(5), Duration::from_millis(5), || async {
            let state = if looks.fetch_add(1, Ordering::SeqCst) < 3 {
                "pending"
            } else {
                "current"
            };
            Ok(agent::export_settled(state))
        })
        .await
        .unwrap();
        assert!(ended);
        assert_eq!(looks.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn the_guidance_offers_the_link_first_and_the_paste_with_its_cost() {
        let text = connect_guidance(&json!({"host": "gitlab.com"}));
        for needed in [
            "connectUrl",
            "gitlab.com",
            "contents and pull requests",
            "must be empty",
            "connectUrl first",
            "stays in this chat's history",
            "short expiry",
            "token as body",
            "Never put the token in a path",
        ] {
            assert!(text.contains(needed), "{needed}: {text}");
        }
        assert!(SAVED.contains("Do not repeat the access token"));
    }

    #[test]
    fn only_an_our_git_submission_can_get_the_offer() {
        let ours = json!({"provider": "our_git", "repositoryId": "r1"});
        assert_eq!(offer_candidate(&ours), Some("r1"));
        for other in [
            json!({"provider": "github", "repositoryId": "9"}),
            json!({"provider": "our_git"}),
            json!({}),
        ] {
            assert_eq!(offer_candidate(&other), None, "{other}");
        }
    }

    /// The creation's key is its operation: a retry replays it, and no other key, project
    /// or member names it.
    #[test]
    fn a_creation_key_names_one_operation() {
        let grant = |actor: uuid::Uuid, project: uuid::Uuid| Grant {
            id: uuid::Uuid::new_v4(),
            actor_id: actor,
            org_id: uuid::Uuid::new_v4(),
            project_id: project,
            client_id: "other".into(),
        };
        let (actor, project) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let name = |grant: &Grant, key: &str| {
            super::super::tools::change_operation(OUR_GIT_CREATE, grant, key)
        };
        let operation = name(&grant(actor, project), "repo-1");
        assert_eq!(operation, name(&grant(actor, project), "repo-1"));
        assert_ne!(operation, name(&grant(actor, project), "repo-2"));
        assert_ne!(
            operation,
            name(&grant(actor, uuid::Uuid::new_v4()), "repo-1")
        );
        assert_ne!(
            operation,
            name(&grant(uuid::Uuid::new_v4(), project), "repo-1")
        );
    }

    /// A token in the body is refused before any contact with the other host when the member
    /// is no administrator, the token or address is malformed, or the repository already
    /// exports to another address. No refusal repeats the token.
    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
    async fn a_pasted_token_is_refused_early_and_never_repeated() -> anyhow::Result<()> {
        use super::super::events::tests::{member, state_for};
        use uuid::Uuid;
        studio_db::test_util::isolated("mcp_export_paste", |pool| async move {
            // Each database test runs alone in its process, so setting the environment is safe.
            unsafe {
                std::env::set_var(
                    "STUDIO_PROJECT_SECRETS_SECRET",
                    "projects/test-project/secrets/tenant-test-credentials",
                )
            };
            let state = state_for(pool.clone()).await?;
            let admin = member(&state, "Admin").await?;
            let repository = Uuid::new_v4();
            sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state) VALUES($1,'test','our-git','token','export-paste','organization',$2,'export-paste','export-paste','export-paste','active')")
                .bind(repository).bind(admin.org_id).execute(&pool).await?;
            sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'acme/export-paste','main',true)")
                .bind(repository).bind(admin.project_id).execute(&pool).await?;
            sqlx::query("INSERT INTO source_export_targets(repository_id,project_id,kind,remote,secret_reference,created_by) VALUES($1,$2,'github','https://github.com/acme/copy','secret-ref',$3)")
                .bind(repository).bind(admin.project_id).bind(admin.actor_id).execute(&pool).await?;
            let other = Uuid::new_v4();
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Plain member')")
                .bind(other).execute(&pool).await?;
            sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
                .bind(admin.org_id).bind(other).execute(&pool).await?;
            let plain = Grant { actor_id: other, ..admin.clone() };

            const TOKEN: &str = "glpat-PASTED";
            let call = |grant: &Grant, remote: &str, body: &str| {
                let (state, grant) = (state.clone(), grant.clone());
                let args = json!({"kind": "gitlab", "remote": remote, "body": body});
                async move { execute(&state, &grant, EXPORT_CONNECT, &args).await }
            };
            let other_address = "https://gitlab.com/acme/other.git";
            let refusals = [
                call(&plain, other_address, TOKEN).await,
                call(&admin, other_address, "glpat PASTED").await,
                call(&admin, "https://user@gitlab.com/acme/other.git", TOKEN).await,
                call(&admin, other_address, TOKEN).await,
            ];
            assert!(matches!(refusals[0], Err(AppError::Forbidden)));
            assert!(matches!(refusals[1], Err(AppError::Invalid(_))));
            assert!(matches!(refusals[2], Err(AppError::Invalid(_))));
            let Err(AppError::Conflict(message)) = &refusals[3] else {
                panic!("another address must be refused: {:?}", refusals[3]);
            };
            assert!(message.contains("https://github.com/acme/copy"), "{message}");
            assert!(message.contains("source/export/removal"), "{message}");
            for refusal in &refusals {
                assert!(!format!("{refusal:?}").contains("PASTED"), "{refusal:?}");
            }
            let kept: String = sqlx::query_scalar("SELECT secret_reference FROM source_export_targets WHERE repository_id=$1")
                .bind(repository).fetch_one(&pool).await?;
            assert_eq!(kept, "secret-ref", "a refused call stores nothing");
            Ok(())
        })
        .await
    }

    /// Only an organization administrator is offered the export, and only for an Our Git
    /// repository that has none.
    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
    async fn the_offer_goes_to_an_admin_and_not_to_another_member() -> anyhow::Result<()> {
        use super::super::events::tests::{member, state_for};
        use uuid::Uuid;
        studio_db::test_util::isolated("mcp_export_offer", |pool| async move {
            // Each database test runs alone in its process, so setting the environment is safe.
            unsafe {
                std::env::set_var(
                    "STUDIO_PROJECT_SECRETS_SECRET",
                    "projects/test-project/secrets/tenant-test-credentials",
                )
            };
            let state = state_for(pool.clone()).await?;
            let admin = member(&state, "Admin").await?;
            let repository = Uuid::new_v4();
            sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state) VALUES($1,'test','our-git','token','export-offer','organization',$2,'export-offer','export-offer','export-offer','active')")
                .bind(repository).bind(admin.org_id).execute(&pool).await?;
            sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'acme/export-offer','main',true)")
                .bind(repository).bind(admin.project_id).execute(&pool).await?;
            let other = Uuid::new_v4();
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Plain member')")
                .bind(other).execute(&pool).await?;
            sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
                .bind(admin.org_id).bind(other).execute(&pool).await?;
            sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$2,'user',$3,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Contributor'")
                .bind(Uuid::new_v4()).bind(admin.org_id).bind(other).execute(&pool).await?;
            let plain = Grant { actor_id: other, ..admin.clone() };

            let offered = |grant: &Grant, provider: &str| {
                let state = state.clone();
                let grant = grant.clone();
                let mut receipt = json!({"provider": provider, "repositoryId": repository.to_string()});
                async move {
                    with_export_offer(&state, &grant, &mut receipt).await;
                    receipt.get("exportOffer").is_some()
                }
            };
            assert!(offered(&admin, "our_git").await, "an administrator gets the offer");
            assert!(!offered(&plain, "our_git").await, "a plain member gets no offer");
            assert!(!offered(&admin, "github").await, "a GitHub change gets no offer");
            let second = Uuid::new_v4();
            sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state) VALUES($1,'test','our-git','token','second','organization',$2,'second','second','second','active')")
                .bind(second).bind(admin.org_id).execute(&pool).await?;
            sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'acme/second','main',true)")
                .bind(second).bind(admin.project_id).execute(&pool).await?;
            let mut receipt = json!({"provider": "our_git", "repositoryId": repository.to_string()});
            with_export_offer(&state, &admin, &mut receipt).await;
            let how = receipt["exportOffer"]["howToAsk"].as_str().unwrap_or_default();
            assert!(how.contains(&format!("#settings/projects/{}/source", admin.project_id)) && !how.contains("source/export"), "{how}");
            sqlx::query("INSERT INTO source_export_targets(repository_id,project_id,kind,remote,secret_reference,created_by) VALUES($1,$2,'github','https://github.com/acme/copy','secret-ref',$3)")
                .bind(repository).bind(admin.project_id).bind(admin.actor_id).execute(&pool).await?;
            assert!(!offered(&admin, "our_git").await, "a repository with an export gets no offer");
            Ok(())
        })
        .await
    }

    /// The removal is refused while the project has two repositories. With one selected it takes
    /// away that repository's export and token, and another repository's stay.
    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
    async fn the_removal_takes_only_the_selected_repository_export() -> anyhow::Result<()> {
        use super::super::events::tests::{member, state_for};
        use crate::variables::secret_store;
        use uuid::Uuid;
        // Each database test runs alone in its process, so setting the environment is safe.
        unsafe {
            std::env::set_var(
                "STUDIO_SECRETS_KEYS",
                "test:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
            )
        };
        studio_db::test_util::isolated("mcp_export_remove_one", |pool| async move {
            crate::variables::sealed::register(&pool);
            let state = state_for(pool.clone()).await?;
            let admin = member(&state, "Admin").await?;
            let project = admin.project_id;
            let mut exports = Vec::new();
            for name in ["acme/first", "acme/second"] {
                let repository = Uuid::new_v4();
                sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state) VALUES($1,'test','our-git','token',$3,'organization',$2,$3,$3,$3,'active')")
                    .bind(repository).bind(admin.org_id).bind(name).execute(&pool).await?;
                sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,$3,'main',true)")
                    .bind(repository).bind(project).bind(name).execute(&pool).await?;
                let token = secret_store::store(project, Uuid::new_v4(), &format!("token for {name}")).await?;
                sqlx::query("INSERT INTO source_export_targets(repository_id,project_id,kind,remote,secret_reference,created_by) VALUES($1,$2,'github',$3,$4,$5)")
                    .bind(repository).bind(project).bind(format!("https://github.com/{name}")).bind(&token).bind(admin.actor_id).execute(&pool).await?;
                exports.push((repository, token));
            }
            let [(first, first_token), (second, second_token)] = &exports[..] else {
                unreachable!()
            };
            let exported = |repository: Uuid| {
                let pool = pool.clone();
                async move {
                    sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM source_export_targets WHERE repository_id=$1)")
                        .bind(repository).fetch_one(&pool).await
                }
            };
            let no_args = json!({});
            let remove = || execute(&state, &admin, EXPORT_REMOVE, &no_args);

            let two_way = json!({"mode": "two_way"});
            for (operation, args) in [(EXPORT_REMOVE, &no_args), (EXPORT_MODE, &json!({"mode": "mirror_only"})), (EXPORT_IMPORT, &no_args)] {
                let Err(AppError::ConflictWithRecovery { recovery: refused, .. }) = execute(&state, &admin, operation, args).await else {
                    panic!("{operation} must not pick one of two repositories");
                };
                assert!(refused.contains("settings/project/source") && refused.contains(&format!("#settings/projects/{project}/source")), "{refused}");
            }
            assert!(exported(*first).await? && exported(*second).await?);

            sqlx::query("UPDATE our_git_repositories SET selected=false WHERE id=$1")
                .bind(first).execute(&pool).await?;
            assert!(matches!(execute(&state, &admin, EXPORT_MODE, &two_way).await, Err(AppError::Invalid(_))));
            assert!(matches!(execute(&state, &admin, EXPORT_MODE, &json!({"mode": "mirror_only"})).await, Err(AppError::Conflict(message)) if message.contains("already")));
            let only = remove().await?;
            assert_eq!(only["removed"], true, "{only}");
            assert!(!exported(*second).await?, "a project's one export is removed");
            assert!(secret_store::read(project, second_token).await.is_err(), "its token is revoked");
            assert!(exported(*first).await?, "another repository's export stays");
            assert_eq!(secret_store::read(project, first_token).await?, "token for acme/first");
            assert_eq!(remove().await?["removed"], false);
            Ok(())
        })
        .await
    }

    #[test]
    fn the_offer_is_asked_once_and_names_the_route() {
        let offer = export_offer(None);
        assert!(offer["ask"].as_str().unwrap().contains("pull request"));
        let how = offer["howToAsk"].as_str().unwrap();
        for needed in [
            "once per conversation",
            "update source/export?kind=",
            "empty repository",
            "no body",
        ] {
            assert!(how.contains(needed), "{needed}: {how}");
        }
    }
}
