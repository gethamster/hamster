//! `create source/our-git/repositories`, `update source/export`, `update source/export/removal`
//! and `read source?wait=export`: set up a project on Our Git and keep a copy of it on another
//! Git host from the member's agent. Each runs the operation the Source settings page runs
//! (`source::agent`), under the member's own `manage_org`. The access token never passes
//! through chat or this connection: `update source/export` takes no token and returns the
//! Supabuild page where the person enters it.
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
pub const OPERATIONS: [&str; 3] = [OUR_GIT_CREATE, EXPORT_CONNECT, EXPORT_REMOVE];

/// How long `read source?wait=export` holds, and how often it looks again.
const WAIT_CAP: Duration = Duration::from_secs(45);
const WAIT_STEP: Duration = Duration::from_secs(2);

const NO_BODY: &str = "Do not send the access token here. This call takes no body and stores nothing. Call again without body: the result gives connectUrl, where the person enters the token in Supabuild.";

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
            )
            .await
        }
        EXPORT_CONNECT => {
            refuse_body(args)?;
            let mut result = agent::export_connect(
                state,
                grant.actor_id,
                grant.org_id,
                grant.project_id,
                args["kind"].as_str().unwrap_or_default(),
                args["remote"].as_str().unwrap_or_default(),
            )
            .await?;
            let guidance = connect_guidance(&result);
            result["guidance"] = json!(guidance);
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
                "This project has no export to remove."
            });
            Ok(result)
        }
        _ => Err(AppError::Invalid("Unsupported source operation.".into())),
    }
}

/// Before any other check, so a token sent by mistake is refused at once and never stored.
fn refuse_body(args: &Value) -> AppResult<()> {
    match args["body"].as_str() {
        Some(body) if !body.trim().is_empty() => Err(AppError::Invalid(NO_BODY.into())),
        _ => Ok(()),
    }
}

/// What the agent tells the person, and what it does next.
fn connect_guidance(result: &Value) -> String {
    let host = result["host"].as_str().unwrap_or_default();
    format!(
        "Nothing is connected yet. Send the person connectUrl. Tell them to check that the host shown is {host}, paste an access token that can write repository contents and pull requests, and save. The repository on {host} must be empty: no README and no files. Never ask for the token in chat, and never put it in a call or an address. Then call read with readAfter.path: it waits up to 45 seconds and ends with the export's state."
    )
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
        Ok(true) => receipt["exportOffer"] = export_offer(),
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

fn export_offer() -> Value {
    json!({
        "ask": "Do you want to keep a copy of this repository on GitHub, GitLab, Bitbucket or Gitea? This change then appears there as a pull request. Review and merge stay in Supabuild.",
        "howToAsk": "Ask once per conversation, as one yes-or-no question. Do not repeat it after an answer or if you already offered it. If they say yes, ask which host and the HTTPS address of an empty repository there (no README), then call update source/export?kind=<host>&remote=<address> with no body and follow its guidance. A pull request for this change, already submitted, opens after the export is connected. Never ask for an access token in chat.",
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
    fn a_body_on_the_export_call_is_refused_without_echoing_it() {
        let Err(AppError::Invalid(message)) = refuse_body(&json!({"body": "ghp_secret"})) else {
            panic!("a body must be refused");
        };
        assert!(
            message.contains("Do not send the access token"),
            "{message}"
        );
        assert!(message.contains("connectUrl"), "{message}");
        assert!(!message.contains("ghp_secret"));
        assert!(refuse_body(&json!({})).is_ok());
        assert!(refuse_body(&json!({"body": "  "})).is_ok());
    }

    #[test]
    fn the_guidance_sends_the_person_to_connect_url_and_never_asks_for_the_token() {
        let text = connect_guidance(&json!({"host": "gitlab.com"}));
        for needed in [
            "connectUrl",
            "gitlab.com",
            "contents and pull requests",
            "must be empty",
            "Never ask for the token in chat",
        ] {
            assert!(text.contains(needed), "{needed}: {text}");
        }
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

    #[test]
    fn the_offer_is_asked_once_and_names_the_route() {
        let offer = export_offer();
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
