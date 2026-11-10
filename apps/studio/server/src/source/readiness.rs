//! Source setup and coding subscription status for System MCP.
use crate::error::{AppError, AppResult};
use serde_json::{Value, json};
use uuid::Uuid;

/// `{origin}/#settings/projects/<id>/source`: where a person connects GitHub and chooses the
/// project's repositories and base branches.
pub(crate) fn settings_url(origin: &str, project: Uuid) -> String {
    format!("{origin}/#settings/projects/{project}/source")
}

/// Source status is independent of delivery admission. A thread can start before its
/// project connects a repository.
pub(crate) async fn delivery(
    pool: &sqlx::PgPool,
    origin: &str,
    org: Uuid,
    project: Uuid,
) -> AppResult<Value> {
    let studio_url = settings_url(origin, project);
    let our_git: Vec<(String, String, bool)> = sqlx::query_as(
        "SELECT s.full_name,s.base_branch,p.state='active' AND p.org_id IS NOT DISTINCT FROM $2 FROM our_git_repositories s JOIN provider_connections p ON p.id=s.id
         WHERE s.project_id=$1 AND s.selected ORDER BY s.full_name",
    )
    .bind(project)
    .bind(org)
    .fetch_all(pool)
    .await?;
    if !our_git.is_empty() {
        let active = our_git.iter().all(|(_, _, active)| *active);
        let missing: Vec<&str> = if active {
            vec![]
        } else {
            vec![OUR_GIT_UNAVAILABLE]
        };
        return Ok(json!({
            "ready": true,
            "sourceReady": active,
            "provider": "our_git",
            "githubConnected": null,
            "appConfigured": null,
            "repositories": repositories(our_git.into_iter().map(|(name, branch, _)| (name, branch)).collect()),
            "missing": [],
            "sourceMissing": missing,
            "studioUrl": studio_url,
        }));
    }
    // A shared callback that cannot return here, or a sandbox access that can't
    // answer yet, makes the App unusable, not missing.
    let app = crate::github::GitHubApp::configured().await;
    let unusable = crate::github::app::unusable(&app);
    // Sandbox access can't say which App it holds yet: whether one is configured
    // is unknown, and nothing needs setting up.
    let unavailable = matches!(&app, Err(error) if !matches!(error, AppError::NotConfigured(_)));
    let app_configured = app.is_ok() && unusable.is_none();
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
    if let Some(problem) = &unusable {
        missing.insert(0, problem.as_str());
    } else if !app_configured {
        missing.insert(0, APP_MISSING);
    }
    Ok(json!({
        "ready": true,
        "sourceReady": missing.is_empty(),
        "provider": "github",
        "githubConnected": connected,
        "appConfigured": if unavailable { Value::Null } else { json!(app_configured) },
        "githubUnavailable": unavailable,
        "repositories": repositories(linked),
        "missing": [],
        "sourceMissing": missing,
        "studioUrl": studio_url,
    }))
}

/// Report the member's coding subscription for the coding session stage.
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
    Ok(())
}

/// Without a known origin the step names the page and gives no link: a relative link
/// opens nothing from the person's chat.
fn subscription_step(origin: &str) -> String {
    if origin.is_empty() {
        format!("{SUBSCRIPTION_STEP}.")
    } else {
        format!("{SUBSCRIPTION_STEP} at {origin}/#settings/providers.")
    }
}
const SUBSCRIPTION_STEP: &str =
    "To run a coding session, connect your own coding subscription in Studio Settings → Providers";

/// Studio can't reach GitHub at all until an operator configures its GitHub App.
pub(crate) const APP_MISSING: &str = "Studio's GitHub App isn't configured on this installation: an operator has to set it up before GitHub can be connected. Settings cannot create it.";
/// Studio can't learn its GitHub App right now; it asks again by itself.
const GITHUB_UNAVAILABLE: &str = "GitHub can't be reached right now, so the project's source can't be checked: try again in a minute. Nothing needs setting up, and no operator needs to act.";
const OUR_GIT_UNAVAILABLE: &str = "One or more of the project's Our Git repository connections are unavailable. Reconnect them in Studio.";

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
        steps.push("Choose the repositories available to this project and each one's base branch.");
    }
    steps
}

fn source_steps(readiness: &Value) -> String {
    readiness["sourceMissing"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(" ")
}

const READY_STEP: &str = "A thread can start with the project alone.";

/// Adds `canConfigure` (the member is an organization admin) and `nextStep`, what to tell
/// them: an admin sets it up themselves, anyone else asks an admin.
pub(crate) fn for_member(readiness: &mut Value, admin: bool) {
    readiness["canConfigure"] = json!(admin);
    let url = readiness["studioUrl"].as_str().unwrap_or_default();
    let mut next = READY_STEP.to_owned();
    if readiness["sourceReady"] == false {
        next.push_str(" If the work needs a repository, ");
        next.push_str(&source_next(readiness, admin, url));
    }
    if readiness["codingSubscription"] == false {
        let origin = url.split_once("/#").map(|(o, _)| o).unwrap_or_default();
        next.push(' ');
        next.push_str(&subscription_step(origin));
        next.push_str(" Or, in this chat, update providers/subscription with claude, or codex or cursor if they already said they use one of those. Send authorizationUrl and submit the short code they paste. The settings page is only when that tool is not listed. Say coding subscription to the person, not a provider name: Settings supports more than these two.");
        if readiness["sourceReady"] == false {
            next.push_str(
                " The subscription does not wait for GitHub: start its sign-in in the same reply.",
            );
        }
    }
    readiness["nextStep"] = json!(next);
}

fn source_next(readiness: &Value, admin: bool, url: &str) -> String {
    if readiness["githubUnavailable"] == true {
        format!("{GITHUB_UNAVAILABLE} Continue the coding subscription in this chat.")
    } else if readiness["appConfigured"] == false && super::our_git::installation_base().is_ok() {
        format!(
            "an organization admin can connect Our Git in Studio at {url}. {APP_MISSING} Tell the person once, and continue the coding subscription in this chat."
        )
    } else if readiness["appConfigured"] == false {
        format!(
            "{APP_MISSING} Tell the person once, and continue the coding subscription in this chat."
        )
    } else if readiness["provider"] == "our_git" {
        format!("an organization admin can reconnect Our Git in Studio at {url}.")
    } else if admin {
        let mut how = Vec::new();
        if readiness["githubConnected"] == false {
            how.push(
                "call update github/installations. Send installUrl first, then redirectUrl in the same browser already signed in to this Studio. The page opens Studio; they return to the chat and say what it showed. A reply of done is not proof: read source".to_owned(),
            );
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
            "the person is an organization admin and can set this up now: {}.",
            how.join(", then ").trim_end_matches('.')
        )
    } else {
        format!(
            "an organization admin can set up source in Studio at {url}. {}",
            source_steps(readiness)
        )
    }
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
        let without_source = json!({
            "ready": true, "sourceReady": false, "codingSubscription": true,
            "githubConnected": false, "repositories": [],
            "sourceMissing": missing_steps(false, false), "studioUrl": "https://studio.test/s",
        });
        let mut admin = without_source.clone();
        for_member(&mut admin, true);
        let next = admin["nextStep"].as_str().unwrap();
        assert!(
            next.contains(READY_STEP)
                && next.contains("update source/repositories")
                && next.contains("installUrl")
                && next.contains("not proof")
        );
        let mut member = without_source;
        for_member(&mut member, false);
        assert_eq!(member["canConfigure"], false);
        assert!(
            member["nextStep"]
                .as_str()
                .unwrap()
                .contains("organization admin")
        );
        let mut no_app = json!({"ready": true, "sourceReady": false, "appConfigured": false, "studioUrl": "u", "sourceMissing": [APP_MISSING]});
        for_member(&mut no_app, true);
        let blocked = no_app["nextStep"].as_str().unwrap();
        assert!(
            blocked.contains("operator")
                && blocked.contains("coding subscription")
                && blocked.contains("Settings cannot create it.")
                // No Our Git is configured here, so it is not offered.
                && !blocked.contains("Our Git"),
            "{blocked}"
        );
        // While sandbox access can't answer, the step is to try again, not an operator.
        let mut unavailable = json!({"ready": true, "sourceReady": false, "appConfigured": null, "githubUnavailable": true, "studioUrl": "u", "sourceMissing": ["GitHub is unavailable. Try again."]});
        for_member(&mut unavailable, false);
        let retry = unavailable["nextStep"].as_str().unwrap();
        assert!(
            retry.contains("try again") && !retry.contains("operator has to"),
            "{retry}"
        );
        let mut our_git = json!({"ready": true, "sourceReady": false, "provider": "our_git", "studioUrl": "u", "sourceMissing": [OUR_GIT_UNAVAILABLE]});
        for_member(&mut our_git, true);
        assert!(our_git["nextStep"].as_str().unwrap().contains("Our Git"));
        // Source and subscription setup both leave thread admission open.
        let origin = "https://studio.test";
        let mut subscription = json!({
            "ready": true, "sourceReady": false, "codingSubscription": false,
            "studioUrl": format!("{origin}/#settings/projects/p/source"),
            "sourceMissing": [APP_MISSING],
        });
        for_member(&mut subscription, false);
        let next = subscription["nextStep"].as_str().unwrap();
        assert!(
            next.contains(READY_STEP)
                && next.contains("coding session")
                && next.contains("https://studio.test/#settings/providers"),
            "{next}"
        );
        assert_eq!(subscription["ready"], true);
        let mut ready = json!({"ready": true, "studioUrl": "u"});
        for_member(&mut ready, false);
        assert_eq!(ready["nextStep"], READY_STEP);
        // Without a known origin the step names the page and never a relative link.
        let mut no_origin = json!({"ready": true, "codingSubscription": false, "studioUrl": ""});
        for_member(&mut no_origin, false);
        let next = no_origin["nextStep"].as_str().unwrap();
        assert!(
            next.contains("Settings → Providers") && !next.contains("/#settings"),
            "{next}"
        );
    }
}
