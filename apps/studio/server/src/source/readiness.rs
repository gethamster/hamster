//! Whether a project can start delivery: a connected GitHub account and at least one of its
//! repositories with a base branch. System MCP shows this to a client before it asks for
//! delivery (`read source`), and `team.delegate` refuses delivery until it holds, so no
//! thread exists without the repositories it would work on. Only an organization admin
//! sets it up; [`for_member`] tells the person whether that is them.
use crate::error::AppResult;
use serde_json::{Value, json};
use uuid::Uuid;

/// `{origin}/#settings/projects/<id>/source`: where a person connects GitHub and chooses the
/// project's repositories and base branches.
pub(crate) fn settings_url(origin: &str, project: Uuid) -> String {
    format!("{origin}/#settings/projects/{project}/source")
}

/// `{ready, provider, githubConnected, repositories, missing, studioUrl}`. `missing` names
/// each step a person still has to take, in order.
pub(crate) async fn delivery(
    pool: &sqlx::PgPool,
    origin: &str,
    org: Uuid,
    project: Uuid,
) -> AppResult<Value> {
    let studio_url = settings_url(origin, project);
    // ponytail: a project already on Our Git stays ready; new setup is offered for GitHub only.
    let our_git: Vec<(String, String, bool)> = sqlx::query_as(
        "SELECT s.full_name,s.base_branch,p.state='active' AND p.org_id IS NOT DISTINCT FROM $2 FROM our_git_repositories s JOIN provider_connections p ON p.id=s.id
         WHERE s.project_id=$1 AND s.selected",
    )
    .bind(project)
    .bind(org)
    .fetch_all(pool)
    .await?;
    if !our_git.is_empty() {
        // A selected Our Git connection that is no longer active can't deliver either.
        let active = our_git.iter().all(|(_, _, active)| *active);
        let missing: Vec<&str> = if active {
            vec![]
        } else {
            vec![OUR_GIT_UNAVAILABLE]
        };
        return Ok(json!({
            "ready": active,
            "sourceReady": active,
            "provider": "our_git",
            "githubConnected": null,
            "appConfigured": null,
            "repositories": repositories(our_git.into_iter().map(|(name, branch, _)| (name, branch)).collect()),
            "missing": missing,
            "studioUrl": studio_url,
        }));
    }
    let app_configured = crate::github::GitHubApp::get().is_some();
    let connected: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM github_installations WHERE org_id=$1)")
            .bind(org)
            .fetch_one(pool)
            .await?;
    // A repository counts only while the installation it came from is still connected.
    let linked: Vec<(String, String)> = sqlx::query_as(
        "SELECT r.full_name,COALESCE(r.base_branch,r.default_branch) FROM project_repositories r
         JOIN github_installations i ON i.org_id=r.org_id AND i.installation_id=r.installation_id
         WHERE r.project_id=$1 AND r.org_id=$2 ORDER BY r.full_name",
    )
    .bind(project)
    .bind(org)
    .fetch_all(pool)
    .await?;
    let mut missing = missing_steps(connected, !linked.is_empty());
    if !app_configured {
        missing.insert(0, APP_MISSING);
    }
    Ok(json!({
        "ready": missing.is_empty(),
        "sourceReady": missing.is_empty(),
        "provider": "github",
        "githubConnected": connected,
        "appConfigured": app_configured,
        "repositories": repositories(linked),
        "missing": missing,
        "studioUrl": studio_url,
    }))
}

/// Coding sessions run on the starting member's own Claude Code or Codex subscription, so a
/// thread started without one only waits. Adds `codingSubscription` and, when it is missing,
/// the step that connects it (any member does this for themselves).
pub(crate) async fn with_subscription(
    pool: &sqlx::PgPool,
    org: Uuid,
    actor: Uuid,
    readiness: &mut Value,
) -> AppResult<()> {
    let legacy: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM member_coding_subscriptions WHERE user_id=$1 AND (claude_saved_at IS NOT NULL OR codex_saved_at IS NOT NULL))")
        .bind(actor)
        .fetch_one(pool)
        .await?;
    let subscribed = legacy
        || crate::providers::coding_subscriptions(pool, &[(org, actor)])
            .await?
            .contains(&(org, actor));
    readiness["codingSubscription"] = json!(subscribed);
    if !subscribed {
        let origin = readiness["studioUrl"]
            .as_str()
            .and_then(|url| url.split_once("/#"))
            .map(|(origin, _)| origin.to_owned())
            .unwrap_or_default();
        readiness["ready"] = json!(false);
        if let Some(missing) = readiness["missing"].as_array_mut() {
            missing.push(json!(subscription_step(&origin)));
        }
    }
    Ok(())
}

fn subscription_step(origin: &str) -> String {
    format!("{SUBSCRIPTION_STEP} at {origin}/#settings/providers.")
}
const SUBSCRIPTION_STEP: &str = "Connect your own coding subscription (Claude Code or Codex): coding sessions run on it. Each member does this for themselves in Studio Settings → Providers";

/// Studio can't reach GitHub at all until an operator configures its GitHub App.
pub(crate) const APP_MISSING: &str = "Studio's GitHub App isn't configured on this installation: an operator has to set it up before GitHub can be connected.";
const OUR_GIT_UNAVAILABLE: &str = "The project's Our Git repository connection is unavailable: reconnect it in Studio, or switch the project to GitHub there.";

fn repositories(rows: Vec<(String, String)>) -> Vec<Value> {
    rows.into_iter()
        .map(|(full_name, base_branch)| json!({"fullName": full_name, "baseBranch": base_branch}))
        .collect()
}

fn missing_steps(github_connected: bool, has_repositories: bool) -> Vec<&'static str> {
    let mut steps = Vec::new();
    if !github_connected {
        steps.push("Connect GitHub: install the GitHub App on the account that owns the code.");
    }
    if !has_repositories {
        steps.push(
            "Choose the repositories this project's threads work on, and each one's base branch.",
        );
    }
    steps
}

/// The project-source steps only, without the member's own subscription step.
fn source_steps(readiness: &Value) -> String {
    readiness["missing"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|step| !step.starts_with(SUBSCRIPTION_STEP))
        .collect::<Vec<_>>()
        .join(" ")
}

/// `nextStep` once the project can start delivery: pick up the request that was waiting.
pub(crate) const READY_STEP: &str = "Ready for delivery. If the person asked for code changes before setup, continue that request now: message the Discovery ask Chief refused (message discovery/<invocationId>) saying the project is set up, or create discovery with the request if there was none.";

/// Adds `canConfigure` (the member is an organization admin) and `nextStep`, what to tell
/// them: an admin sets it up themselves, anyone else asks an admin.
pub(crate) fn for_member(readiness: &mut Value, admin: bool) {
    readiness["canConfigure"] = json!(admin);
    let url = readiness["studioUrl"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    if readiness["ready"] == true {
        readiness["nextStep"] = json!(READY_STEP);
        return;
    }
    let mut next = Vec::new();
    if readiness["sourceReady"] == false {
        next.push(source_next(readiness, admin, &url));
    }
    if readiness["codingSubscription"] == false {
        let origin = url.split_once("/#").map(|(o, _)| o).unwrap_or_default();
        next.push(format!(
            "The person also has to connect their own coding subscription (Claude Code or Codex) in Studio Settings → Providers at {origin}/#settings/providers; any member can, and coding sessions run on it."
        ));
    }
    readiness["nextStep"] = json!(next.join(" "));
}

fn source_next(readiness: &Value, admin: bool, url: &str) -> String {
    if readiness["appConfigured"] == false {
        format!(
            "{APP_MISSING} Tell the person; neither they nor an organization admin can fix this from here."
        )
    } else if readiness["provider"] == "our_git" {
        format!("{OUR_GIT_UNAVAILABLE} An organization admin does this at {url}.")
    } else if admin {
        let mut how = Vec::new();
        if readiness["githubConnected"] == false {
            how.push(format!("connect GitHub in Studio at {url}"));
        }
        if readiness["repositories"]
            .as_array()
            .is_none_or(Vec::is_empty)
        {
            how.push(
                "choose the repositories and base branches here: read source/repositories, ask which ones, then update source/repositories".to_owned(),
            );
        }
        if how.is_empty() {
            // Connected and chosen, but something else is missing (a repository GitHub stopped granting).
            how.push(source_steps(readiness));
        }
        format!(
            "The person is an organization admin and can set this up now: {}.",
            how.join(", then ").trim_end_matches('.')
        )
    } else {
        format!(
            "Only an organization admin can set this up. Tell the person an admin has to do it in Studio at {url}: {}",
            source_steps(readiness)
        )
    }
}

/// The refusal `team.delegate` gives while the project can't start delivery.
pub(crate) fn not_ready_message(readiness: &Value) -> String {
    let mut message = String::from("Delivery can't start yet.");
    if readiness["sourceReady"] == false {
        message.push_str(&format!(
            " An organization admin has to set up the project: {} GitHub is connected in Studio at {}; an admin can choose the repositories there or from their own agent through System MCP. If the person isn't an admin, tell them an admin has to do it.",
            source_steps(readiness),
            readiness["studioUrl"].as_str().unwrap_or_default(),
        ));
    }
    if readiness["codingSubscription"] == false {
        let step = readiness["missing"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .find(|step| step.starts_with(SUBSCRIPTION_STEP))
            .unwrap_or(SUBSCRIPTION_STEP);
        message.push_str(&format!(" The person also has to: {step}"));
    }
    message.push_str(" Tell the person, and delegate again once they say it is done.");
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_name_what_is_missing_in_order() {
        assert_eq!(missing_steps(true, true), Vec::<&str>::new());
        assert_eq!(missing_steps(false, false).len(), 2);
        assert!(missing_steps(false, true)[0].starts_with("Connect GitHub"));
        assert!(missing_steps(true, false)[0].starts_with("Choose the repositories"));
        let message = not_ready_message(&json!({
            "sourceReady": false,
            "missing": missing_steps(true, false),
            "studioUrl": "https://studio.test/#settings/projects/p/source",
        }));
        assert!(message.contains("https://studio.test/#settings/projects/p/source"));
        assert!(message.contains("base branch"));
        let not_ready = json!({
            "ready": false, "sourceReady": false, "githubConnected": false, "repositories": [],
            "missing": missing_steps(false, false), "studioUrl": "https://studio.test/s",
        });
        let mut admin = not_ready.clone();
        for_member(&mut admin, true);
        let next = admin["nextStep"].as_str().unwrap();
        assert!(
            next.contains("can set this up now") && next.contains("update source/repositories")
        );
        let mut member = not_ready;
        for_member(&mut member, false);
        assert_eq!(member["canConfigure"], false);
        assert!(
            member["nextStep"]
                .as_str()
                .unwrap()
                .starts_with("Only an organization admin")
        );
        let mut no_app = json!({"ready": false, "sourceReady": false, "appConfigured": false, "studioUrl": "u", "missing": [APP_MISSING]});
        for_member(&mut no_app, true);
        assert!(no_app["nextStep"].as_str().unwrap().contains("operator"));
        let mut our_git = json!({"ready": false, "sourceReady": false, "provider": "our_git", "studioUrl": "u", "missing": [OUR_GIT_UNAVAILABLE]});
        for_member(&mut our_git, true);
        assert!(our_git["nextStep"].as_str().unwrap().contains("Our Git"));
        // Only the member's own subscription is missing: anyone can fix that, admin or not.
        let origin = "https://studio.test";
        let mut subscription = json!({
            "ready": false, "sourceReady": true, "codingSubscription": false,
            "studioUrl": format!("{origin}/#settings/projects/p/source"),
            "missing": [subscription_step(origin)],
        });
        for_member(&mut subscription, false);
        let next = subscription["nextStep"].as_str().unwrap();
        assert!(
            next.contains("coding subscription")
                && next.contains("https://studio.test/#settings/providers"),
            "{next}"
        );
        assert!(!next.contains("Only an organization admin"), "{next}");
        let refusal = not_ready_message(&subscription);
        assert!(
            refusal.contains("#settings/providers") && !refusal.contains("organization admin"),
            "{refusal}"
        );
        let mut ready = json!({"ready": true, "studioUrl": "u"});
        for_member(&mut ready, false);
        assert_eq!(ready["nextStep"], READY_STEP);
    }
}
