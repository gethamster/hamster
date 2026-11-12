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
    let app = crate::github::GitHubApp::current().await;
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

/// While GitHub is not connected, adds `githubConnectLink`: the state of this member's
/// newest connect link (`redirectUrl`) for the organization. A used link is deleted, so
/// `none` means no link was requested, or the last one was opened and failed.
/// `unopened` and `expired` mean the person did not open the link: installing the App
/// on GitHub alone does not connect it.
pub(crate) async fn with_connect_link(
    pool: &sqlx::PgPool,
    org: Uuid,
    actor: Uuid,
    readiness: &mut Value,
) -> AppResult<()> {
    if readiness["githubConnected"] != false {
        return Ok(());
    }
    // ponytail: expired rows are purged when anyone starts a flow, so `expired` can read as `none`.
    let open: Option<bool> = sqlx::query_scalar(
        "SELECT expires_at>now() FROM github_flows WHERE user_id=$1 AND org_id=$2 AND purpose='install' ORDER BY expires_at DESC LIMIT 1",
    )
    .bind(actor)
    .bind(org)
    .fetch_optional(pool)
    .await?;
    readiness["githubConnectLink"] = json!(match open {
        Some(true) => "unopened",
        Some(false) => "expired",
        None => "none",
    });
    use crate::github::device::Progress;
    readiness["githubDeviceCode"] = json!(match crate::github::device::progress(pool, org, actor)
        .await?
    {
        Some(Progress::Waiting) => "waiting",
        Some(Progress::Expired) => "expired",
        Some(Progress::Failed(detail)) => {
            readiness["githubDeviceDetail"] = json!(detail);
            "failed"
        }
        None => "none",
    });
    Ok(())
}

/// What an admin hears about the connect link while GitHub is not connected.
fn connect_link_step(readiness: &Value) -> Option<&'static str> {
    // The device code is the newer way: while one is out, it is the one to follow.
    match readiness["githubDeviceCode"].as_str() {
        Some("waiting") => return Some(DEVICE_CODE_WAITING),
        Some("expired") => return Some(DEVICE_CODE_EXPIRED),
        Some("failed") => return Some(DEVICE_CODE_FAILED),
        _ => {}
    }
    match readiness["githubConnectLink"].as_str()? {
        "unopened" => Some(CONNECT_LINK_UNOPENED),
        "expired" => Some(CONNECT_LINK_EXPIRED),
        _ => None,
    }
}
const DEVICE_CODE_WAITING: &str = "githubDeviceCode is waiting: the person has not approved userCode on GitHub yet. Without a webhook or events subscription, call read source?wait=github, which returns as soon as they approve, for about 2 minutes in all; do not ask them to tell you when they are done";
const DEVICE_CODE_EXPIRED: &str = "githubDeviceCode is expired: the person did not approve userCode in time. Call update github/installations again and send the new userCode with verificationUri";
const DEVICE_CODE_FAILED: &str = "githubDeviceCode is failed: the person approved the code, but GitHub did not connect. Follow githubDeviceDetail, which says the next step";
const CONNECT_LINK_UNOPENED: &str = "githubConnectLink is unopened: the person has not opened redirectUrl yet. Tell them the App install on GitHub is not enough, and send only redirectUrl again";
const CONNECT_LINK_EXPIRED: &str = "githubConnectLink is expired: the person did not open redirectUrl within 10 minutes. Tell them the App install on GitHub is not enough, call update github/installations again, and send only the new redirectUrl";

/// The in-chat sign-in comes first. The Settings page is the fallback when this connection
/// cannot start one. Without a known origin the fallback names the page and gives no link: a
/// relative link opens nothing from the person's chat.
fn subscription_fallback(origin: &str) -> String {
    if origin.is_empty() {
        format!("{SUBSCRIPTION_FALLBACK} in Supabuild Settings → Providers.")
    } else {
        format!("{SUBSCRIPTION_FALLBACK} at {origin}/#settings/providers.")
    }
}
const SUBSCRIPTION_FALLBACK: &str = "Only if the sign-in cannot start in this chat, send the person the Settings link instead: they choose their coding subscription and sign in there, then reply";
/// Studio posts `setup.updated` when the sign-in connects, here or in Settings.
const SUBSCRIPTION_IN_CHAT: &str = "To run a coding session, the person connects their own coding subscription. Start that sign-in in this chat, without a Settings page: ask which one they use (claude, codex or cursor), call update providers/subscription with it, send the authorizationUrl, and for claude or codex ask them to paste back the code it shows, then give it to update providers/subscription/code. Cursor has no code: read the attempt after they sign in.";

/// Studio can't reach GitHub at all until an operator configures its GitHub App.
pub(crate) const APP_MISSING: &str = "Supabuild's GitHub App isn't configured on this installation: an operator has to set it up before GitHub can be connected. Settings cannot create it.";
/// Studio can't learn its GitHub App right now; it asks again by itself.
const GITHUB_UNAVAILABLE: &str = "GitHub can't be reached right now, so the project's source can't be checked: try again in a minute. Nothing needs setting up, and no operator needs to act.";
const OUR_GIT_UNAVAILABLE: &str = "One or more of the project's Our Git repository connections are unavailable. Reconnect them in Supabuild.";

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
        steps.push("Choose the repositories available to this project.");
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

/// Setup is finished: the project's repositories and this member's coding subscription.
const DONE_STEP: &str = "Setup is finished. If the person asked for work, start it with create discovery; otherwise tell them they can deliver now and ask what to build, and never start a practice delivery. Also search memory?q=Waiting for setup: start each request found there with create discovery, and delete that fact only after create discovery accepted it; if it failed, keep the fact and tell the person.";
/// A thread can start before setup, so `ready` stays true. Every thread needs the member's
/// coding subscription to do work, and a thread checks out project repositories only when
/// its work needs them, so repositories hold back only work that needs one.
const SUBSCRIPTION_FIRST: &str = "Connect the person's coding subscription before starting delivery: a thread started without it waits at its coding session, then continues on its own once it connects.";
const REPOSITORIES_WHEN_NEEDED: &str = "Work that needs a repository waits until the project's repositories are set up; work that needs none can start without them.";
const SAVE_WAITING: &str = "If they asked for work that has to wait, save it with create memory as \"Waiting for setup: <their request in their words>\", so it survives a disconnect, and start it with create discovery once what it needs is in place. Other requests do not wait for setup: answer them, and mention setup once.";
/// The project's code is set up, by this member just now or by another before: only their own
/// subscription is left.
const OWN_SUBSCRIPTION_ONLY: &str = "Tell the person the project's code is set up and only their own coding subscription is left: each member connects their own.";

/// Adds `canConfigure` (the member is an organization admin) and `nextStep`, what to tell
/// them: an admin sets it up themselves, anyone else asks an admin.
pub(crate) fn for_member(readiness: &mut Value, admin: bool) {
    readiness["canConfigure"] = json!(admin);
    let url = readiness["studioUrl"].as_str().unwrap_or_default();
    if readiness["sourceReady"] != false && readiness["codingSubscription"] != false {
        readiness["nextStep"] = json!(DONE_STEP);
        return;
    }
    let mut parts = Vec::new();
    if readiness["sourceReady"] != false {
        parts.push(OWN_SUBSCRIPTION_ONLY);
    }
    if readiness["codingSubscription"] == false {
        parts.push(SUBSCRIPTION_FIRST);
    }
    if readiness["sourceReady"] == false {
        parts.push(REPOSITORIES_WHEN_NEEDED);
    }
    parts.push(SAVE_WAITING);
    let mut next = parts.join(" ");
    if readiness["sourceReady"] == false {
        next.push_str(" If the work needs a repository, ");
        next.push_str(&source_next(readiness, admin, url));
    }
    if readiness["codingSubscription"] == false {
        let origin = url.split_once("/#").map(|(o, _)| o).unwrap_or_default();
        next.push(' ');
        next.push_str(SUBSCRIPTION_IN_CHAT);
        if readiness["sourceReady"] == false {
            next.push_str(if source_in_chat(readiness, admin) {
                if readiness["githubConnected"] == false {
                    SUBSCRIPTION_AFTER_GITHUB
                } else {
                    SUBSCRIPTION_AFTER_REPOSITORIES
                }
            } else {
                SUBSCRIPTION_NOW
            });
        }
        next.push(' ');
        next.push_str(&subscription_fallback(origin));
    }
    readiness["nextStep"] = json!(next);
}

/// One step per message: GitHub, then the repositories, then the subscription, while the
/// person can finish the source steps in this chat.
const SUBSCRIPTION_AFTER_GITHUB: &str = " Do one step per message: GitHub first, then the repositories, and start this sign-in only after read source shows the repositories saved.";
/// GitHub is connected: only the repositories come before the subscription.
const SUBSCRIPTION_AFTER_REPOSITORIES: &str = " Do one step per message: the repositories first, and start this sign-in only after read source shows them saved.";
/// The source step is not the person's to finish here, so the subscription need not wait.
const SUBSCRIPTION_NOW: &str =
    " The source step is not one the person can finish in this chat, so start this sign-in now.";

/// Whether the person can finish the source setup from this chat: an admin, with GitHub
/// reachable, Studio's GitHub App configured and GitHub as the provider.
fn source_in_chat(readiness: &Value, admin: bool) -> bool {
    admin
        && readiness["githubUnavailable"] != true
        && readiness["appConfigured"] != false
        && readiness["provider"] != "our_git"
}

fn source_next(readiness: &Value, admin: bool, url: &str) -> String {
    if readiness["githubUnavailable"] == true {
        format!("{GITHUB_UNAVAILABLE} Continue with the coding subscription.")
    } else if readiness["appConfigured"] == false && super::our_git::installation_base().is_ok() {
        format!(
            "an organization admin can connect Our Git in Supabuild at {url}. {APP_MISSING} Tell the person once, and continue with the coding subscription."
        )
    } else if readiness["appConfigured"] == false {
        format!("{APP_MISSING} Tell the person once, and continue with the coding subscription.")
    } else if readiness["provider"] == "our_git" {
        format!("an organization admin can reconnect Our Git in Supabuild at {url}.")
    } else if admin {
        let mut how = Vec::new();
        if let Some(step) = connect_link_step(readiness) {
            how.push(step.to_owned());
        } else if readiness["githubConnected"] == false {
            how.push(
                "call update github/installations. When it returns userCode, send one short message of two or three sentences: install the App with installUrl on the account that owns the code (leave this out if they say it is already installed), then enter userCode at verificationUri and click Authorize, and you will continue once they approve. Do not mention the expiry, Supabuild sign-in or later steps, and do not ask them to tell you when they are done. If you can run commands on the person's own machine, also copy userCode to their clipboard and open verificationUri. Supabuild connects GitHub by itself once they approve: without a webhook or events subscription, call read source?wait=github right after, which returns as soon as they approve, for about 2 minutes in all. Without userCode, send installUrl first, then redirectUrl in the same browser, after they sign in to this Supabuild there; if they say the App is already installed, send only redirectUrl, since installing on GitHub alone does not connect it. A reply of done is not proof: read source".to_owned(),
            );
        }
        if readiness["repositories"]
            .as_array()
            .is_none_or(Vec::is_empty)
        {
            how.push(
                "choose the repositories here: read source/repositories. Save without asking when the choice is fixed: the repositories they named, or every repository of the only account that has any when that is 10 or fewer, each on its default branch, with update source/repositories; then tell them what you saved. If your client blocks the save, name the repositories and branch in one line and save them on the person's yes. Ask once only when two accounts have repositories or one has more than 10. Ask about a base branch only if they name one. If none is available, stop: they create a repository or give the GitHub App access to one, then reply. Never send an empty update".to_owned(),
            );
        }
        if how.is_empty() {
            // Connected and chosen, but something else is missing (a repository GitHub stopped granting).
            how.push(source_steps(readiness));
        }
        format!(
            "tell the person what is missing ({}), then, as an organization admin, they can set it up now: {}.",
            source_steps(readiness).trim_end_matches('.'),
            how.join(", then ").trim_end_matches('.')
        )
    } else {
        format!(
            "an organization admin can set up source in Supabuild at {url}. {}",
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
            next.starts_with(&format!("{REPOSITORIES_WHEN_NEEDED} {SAVE_WAITING}"))
                && !next.contains("coding session")
                && next.contains("tell the person what is missing (Connect GitHub")
                && next.contains("update source/repositories")
                && next.contains("Save without asking")
                && next.contains("Never send an empty update")
                && next.contains("send only redirectUrl")
                && next.contains("installUrl")
                && next.contains("not proof")
                && !next.contains("ask which ones"),
            "{next}"
        );
        assert!(!next.contains(OWN_SUBSCRIPTION_ONLY), "{next}");
        // An unopened or expired connect link gets its own step, not the install-first one.
        for (link, step) in [
            ("unopened", CONNECT_LINK_UNOPENED),
            ("expired", CONNECT_LINK_EXPIRED),
        ] {
            let mut stale = without_source.clone();
            stale["githubConnectLink"] = json!(link);
            for_member(&mut stale, true);
            let next = stale["nextStep"].as_str().unwrap();
            assert!(
                next.contains(step) && !next.contains("Send installUrl first"),
                "{next}"
            );
        }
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
            next.starts_with(&format!("{SUBSCRIPTION_FIRST} {REPOSITORIES_WHEN_NEEDED}"))
                && next.contains("coding session")
                && next.contains("update providers/subscription")
                && next.find("update providers/subscription")
                    < next.find("https://studio.test/#settings/providers")
                && next.contains("Only if the sign-in cannot start in this chat"),
            "{next}"
        );
        assert!(
            next.contains(SUBSCRIPTION_NOW) && !next.contains(SUBSCRIPTION_AFTER_GITHUB),
            "{next}"
        );
        assert_eq!(subscription["ready"], true);
        // An admin who can connect GitHub here does it, then the repositories, then the
        // subscription: one step per message.
        let mut fresh = json!({
            "ready": true, "sourceReady": false, "codingSubscription": false,
            "githubConnected": false, "repositories": [],
            "sourceMissing": missing_steps(false, false),
            "studioUrl": format!("{origin}/#settings/projects/p/source"),
        });
        for_member(&mut fresh, true);
        let next = fresh["nextStep"].as_str().unwrap();
        assert!(
            next.contains(SUBSCRIPTION_AFTER_GITHUB)
                && !next.contains(SUBSCRIPTION_NOW)
                && next.find("update github/installations")
                    < next.find("update source/repositories")
                && next.find("update source/repositories")
                    < next.find("update providers/subscription"),
            "{next}"
        );
        // Once GitHub is connected, only the repositories come before the subscription.
        let mut connected = fresh.clone();
        connected["githubConnected"] = json!(true);
        connected["sourceMissing"] = json!(missing_steps(true, false));
        for_member(&mut connected, true);
        let next = connected["nextStep"].as_str().unwrap();
        assert!(
            next.contains(SUBSCRIPTION_AFTER_REPOSITORIES) && !next.contains("GitHub first"),
            "{next}"
        );
        let mut ready = json!({"ready": true, "studioUrl": "u"});
        for_member(&mut ready, false);
        assert_eq!(ready["nextStep"], DONE_STEP);
        // Finished only when both the repositories and the subscription are in place.
        let mut done = json!({"ready": true, "sourceReady": true, "codingSubscription": true, "studioUrl": "u"});
        for_member(&mut done, true);
        assert_eq!(done["nextStep"], DONE_STEP);
        let mut no_subscription = json!({"ready": true, "sourceReady": true, "codingSubscription": false, "studioUrl": "https://studio.test/#settings/projects/p/source"});
        for_member(&mut no_subscription, true);
        // A teammate in a project already set up hears that only their own subscription is left.
        let own = no_subscription["nextStep"].as_str().unwrap();
        assert!(
            own.starts_with(&format!(
                "{OWN_SUBSCRIPTION_ONLY} {SUBSCRIPTION_FIRST} {SAVE_WAITING}"
            )) && own.contains("Waiting for setup:"),
            "{own}"
        );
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
