//! Source setup and coding subscription status for System MCP.
use crate::error::{AppError, AppResult};
use crate::system_mcp::links::{ProjectSettingsPage, SettingsPage};
use serde_json::{Value, json};
use studio_core::PRODUCT_NAME;
use uuid::Uuid;

/// `{origin}/#settings/projects/<id>/source`: where a person connects GitHub and chooses the
/// project's repositories and base branches.
pub(crate) fn settings_url(origin: &str, project: Uuid) -> String {
    ProjectSettingsPage::Source.url(origin, project)
}

/// `{origin}/git/<owner>/<name>.git`: where a member clones and pushes an Our Git repository.
/// Studio serves `/git/` itself on every install, so the instance origin is the Git host.
pub(crate) fn clone_url(origin: &str, full_name: &str) -> String {
    format!("{}/git/{full_name}.git", origin.trim_end_matches('/'))
}

/// `{web}/{full_name}.git`: where a member clones and pushes an external-host repository.
pub(crate) fn external_clone_url(web: &str, full_name: &str) -> String {
    format!("{}/{full_name}.git", web.trim_end_matches('/'))
}

/// Source status is independent of delivery admission. A thread can start before its
/// project connects a repository.
pub(crate) async fn delivery(
    pool: &sqlx::PgPool,
    origin: &str,
    org: Uuid,
    project: Uuid,
    app: &AppResult<&crate::github::GitHubApp>,
) -> AppResult<Value> {
    let studio_url = settings_url(origin, project);
    let our_git: Vec<(String, String, bool, Uuid)> = sqlx::query_as(
        "SELECT s.full_name,s.base_branch,p.state='active' AND p.org_id IS NOT DISTINCT FROM $2,s.id FROM our_git_repositories s JOIN provider_connections p ON p.id=s.id
         WHERE s.project_id=$1 AND s.selected ORDER BY s.full_name",
    )
    .bind(project)
    .bind(org)
    .fetch_all(pool)
    .await?;
    if !our_git.is_empty() {
        let active = our_git.iter().all(|(_, _, active, _)| *active);
        let missing: Vec<&str> = if active {
            vec![]
        } else {
            vec![OUR_GIT_UNAVAILABLE]
        };
        let exports = super::export::targets(&mut *pool.acquire().await?, project).await?;
        return Ok(json!({
            "ready": true,
            "sourceReady": active,
            "provider": "our_git",
            // Copies of the base branch on other Git hosts, with each one's state.
            "exports": exports,
            "githubConnected": null,
            "appConfigured": null,
            // `repositoryId` is what raising a pushed branch on a thread names.
            "repositories": our_git
                .into_iter()
                .map(|(name, branch, _, id)| json!({"provider": "our_git", "cloneUrl": clone_url(origin, &name), "fullName": name, "baseBranch": branch, "repositoryId": id}))
                .collect::<Vec<_>>(),
            "missing": [],
            "sourceMissing": missing,
            "studioUrl": studio_url,
        }));
    }
    // A shared callback that cannot return here, or a sandbox access that can't
    // answer yet, makes the App unusable, not missing.
    let unusable = app.as_ref().ok().and_then(|app| app.callback_problem());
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
    let linked: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT r.full_name,COALESCE(r.base_branch,r.default_branch),r.repository_id FROM project_repositories r
         JOIN github_installations i ON i.org_id=r.org_id AND i.installation_id=r.installation_id
         WHERE r.project_id=$1 AND r.org_id=$2 ORDER BY r.full_name",
    )
    .bind(project)
    .bind(org)
    .fetch_all(pool)
    .await?;
    let web = app
        .as_ref()
        .ok()
        .map(|app| app.web())
        .unwrap_or(crate::github::app::DEFAULT_WEB);
    let mut missing = missing_steps(connected, !linked.is_empty());
    if let Some(problem) = unusable {
        missing.insert(0, problem);
    } else if unavailable {
        missing.insert(0, GITHUB_UNAVAILABLE);
    } else if !app_configured {
        missing.insert(0, APP_MISSING);
    }
    Ok(json!({
        "ready": true,
        "sourceReady": missing.is_empty(),
        "provider": "github",
        "githubConnected": connected,
        "appConfigured": if unavailable { Value::Null } else { json!(app_configured) },
        "githubAppMissing": matches!(app, Err(AppError::NotConfigured(_))),
        "githubAppManagement": if crate::github::app::GitHub::get().is_ok_and(|github| github.access().is_some()) {
            "browser_check"
        } else {
            "operator"
        },
        "githubUnavailable": unavailable,
        "repositories": repositories(web, linked),
        "missing": [],
        "sourceMissing": missing,
        "studioUrl": studio_url,
    }))
}

/// Where the project already keeps code to work on, from the database alone: Built-in Git when a
/// Built-in Git repository is selected, else GitHub when it has GitHub repositories whose
/// installation is still connected, else none. [`delivery`] reads the same rows; this skips the
/// GitHub App lookup, which asks sandbox access over the network, so Web Chief's early GitHub
/// card (`github::source_hint`) answers at once.
pub(crate) async fn source_kind(
    pool: &sqlx::PgPool,
    org: Uuid,
    project: Uuid,
) -> AppResult<Option<super::Provider>> {
    let (our_git, github): (bool, bool) = sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM our_git_repositories WHERE project_id=$1 AND selected),
                EXISTS(SELECT 1 FROM project_repositories r
                 JOIN github_installations i ON i.org_id=r.org_id AND i.installation_id=r.installation_id
                 WHERE r.project_id=$1 AND r.org_id=$2)",
    )
    .bind(project)
    .bind(org)
    .fetch_one(pool)
    .await?;
    Ok(if our_git {
        Some(super::Provider::OurGit)
    } else if github {
        Some(super::Provider::Github)
    } else {
        None
    })
}

/// Whether a cloud build can check out the project's code, from the stored Source rows alone
/// (no call to GitHub or Our Git), per provider of the chosen repositories:
/// - Our Git (`library_id = 'our-git'`): its connection must be active in this organization, as
///   [`delivery`] reports `sourceReady`. A chosen repository on any other connection library has
///   no stored health signal, so it counts as ready and a failure surfaces at checkout.
/// - GitHub: a repository counts only while its installation row exists (an uninstall cascades to
///   the project's repository rows), and with none, whether the organization has an installation.
///
/// It refuses only when no chosen source can build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BuildSource {
    Ready,
    NoRepository { github_connected: bool },
    OurGitInactive,
}

pub(crate) async fn build_source(
    pool: &sqlx::PgPool,
    org: Uuid,
    project: Uuid,
) -> AppResult<BuildSource> {
    // An Our Git connection is broken when its library is `our-git` and it is not active in this
    // organization; a chosen repository with any other connection counts as buildable.
    let (our_git_ready, our_git_broken, github, github_connected): (bool, bool, bool, bool) =
        sqlx::query_as(
            "WITH chosen AS (
                SELECT r.id, EXISTS(SELECT 1 FROM provider_connections c WHERE c.id=r.id
                    AND c.library_id='our-git' AND (c.state<>'active' OR c.org_id IS DISTINCT FROM $2)) AS broken
                FROM our_git_repositories r WHERE r.project_id=$1 AND r.selected)
             SELECT EXISTS(SELECT 1 FROM chosen WHERE NOT broken),
                    EXISTS(SELECT 1 FROM chosen WHERE broken),
                    EXISTS(SELECT 1 FROM project_repositories r
                     JOIN github_installations i ON i.org_id=r.org_id AND i.installation_id=r.installation_id
                     WHERE r.project_id=$1 AND r.org_id=$2),
                    EXISTS(SELECT 1 FROM github_installations WHERE org_id=$2)",
        )
        .bind(project)
        .bind(org)
        .fetch_one(pool)
        .await?;
    // Refuse only when no chosen source can build; a checkout failure of the others reaches the
    // person as the delivery's own question.
    Ok(if our_git_ready || github {
        BuildSource::Ready
    } else if our_git_broken {
        BuildSource::OurGitInactive
    } else {
        BuildSource::NoRepository { github_connected }
    })
}

/// Report the member's coding subscription for the coding session stage.
pub(crate) async fn with_subscription(
    pool: &sqlx::PgPool,
    org: Uuid,
    actor: Uuid,
    readiness: &mut Value,
) -> AppResult<()> {
    // Import the member's own legacy sign-in first; a missing tenant means no connections exist.
    if let Err(error) = crate::providers::import_legacy(pool, actor).await {
        tracing::debug!(%error, "legacy coding subscription not imported");
    }
    let mut providers: Vec<String> = sqlx::query_scalar("SELECT DISTINCT legacy_kind FROM provider_connections WHERE owner_user_id=$1 AND legacy_kind IN ('claude','codex') AND state<>'revoked'")
        .bind(actor)
        .fetch_all(pool)
        .await?;
    for provider in crate::providers::coding_subscription_providers(pool, org, actor).await? {
        if !providers.contains(&provider) {
            providers.push(provider);
        }
    }
    readiness["codingSubscription"] = json!(!providers.is_empty());
    // Which ones, so a card asked about one provider doesn't call another one connected.
    readiness["codingSubscriptions"] = json!(providers);
    if !crate::providers::used_for_coding("cursor") {
        let connected: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM provider_connections WHERE owner_user_id=$1 AND library_id='cursor' AND state='active')")
            .bind(actor)
            .fetch_one(pool)
            .await?;
        if connected {
            readiness["codingSubscriptionNote"] = json!(crate::providers::CURSOR_UNUSED);
        }
    }
    // Why a missing subscription can be fine: this installation offers the hosted model.
    readiness["hostedCoding"] = json!(crate::provider_models::hosted_coding());
    Ok(())
}

/// Adds this member's install-code progress independently of connected installations: an
/// admin's guidance, where a waiting personal code gives way to the install that replaces
/// it. While GitHub is not connected, also reports the newest browser connect link.
pub(crate) async fn with_connect_link(
    pool: &sqlx::PgPool,
    org: Uuid,
    actor: Uuid,
    readiness: &mut Value,
) -> AppResult<()> {
    if readiness["provider"] != "github" {
        return Ok(());
    }
    if readiness["githubConnected"] == false {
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
    }
    with_install_progress(pool, org, actor, readiness).await
}

/// Adds this member's install-code progress only: what an admin's guidance waits on.
pub(crate) async fn with_install_progress(
    pool: &sqlx::PgPool,
    org: Uuid,
    actor: Uuid,
    readiness: &mut Value,
) -> AppResult<()> {
    let progress = crate::github::device::install_authorization(pool, org, actor).await?;
    with_progress(progress, readiness);
    Ok(())
}

/// Adds this member's device-code progress, whatever the code was started for.
pub(crate) async fn with_device_progress(
    pool: &sqlx::PgPool,
    org: Uuid,
    actor: Uuid,
    readiness: &mut Value,
) -> AppResult<()> {
    let progress = crate::github::device::authorization(pool, org, actor).await?;
    with_progress(progress, readiness);
    Ok(())
}

fn with_progress(
    progress: Option<(
        crate::github::device::Progress,
        chrono::DateTime<chrono::Utc>,
    )>,
    readiness: &mut Value,
) {
    use crate::github::device::Progress;
    let Some((progress, expires_at)) = progress else {
        readiness["githubDeviceCode"] = json!("none");
        return;
    };
    readiness["codeExpiresAt"] = json!(expires_at);
    readiness["githubDeviceCode"] = json!(match progress {
        Progress::Waiting => "waiting",
        Progress::Expired => "expired",
        Progress::Failed(detail) => {
            readiness["githubDeviceDetail"] = json!(detail);
            "failed"
        }
    });
}

/// This member's waiting codes for a Settings page; the organization's installations page
/// passes `installs_only`, so a waiting personal link does not hide its install controls.
pub(crate) async fn github_waiting_authorizations(
    pool: &sqlx::PgPool,
    member: Uuid,
    installs_only: bool,
) -> AppResult<Vec<Value>> {
    Ok(
        crate::github::device::waiting_authorizations(pool, member, installs_only)
            .await?
            .into_iter()
            .map(|(org, expires_at)| {
                let progress = json!({
                    "githubDeviceCode": "waiting",
                    "codeExpiresAt": expires_at,
                });
                let recovery = github_pending_step(&progress, false, "member_not_authorized");
                json!({
                    "organizationId": org,
                    "githubNextStep": recovery.step,
                    "githubNextStepAdvice": recovery.advice,
                })
            })
            .collect(),
    )
}

/// The in-chat sign-in comes first. The Settings page is the fallback when this connection
/// cannot start one. Without a known origin the fallback names the page and gives no link: a
/// relative link opens nothing from the person's chat.
fn subscription_fallback(origin: &str) -> String {
    if origin.is_empty() {
        format!(
            "{SUBSCRIPTION_FALLBACK} in {PRODUCT_NAME} {}.",
            SettingsPage::PersonalInference.label()
        )
    } else {
        format!(
            "{SUBSCRIPTION_FALLBACK} at {}.",
            SettingsPage::PersonalInference.url(origin)
        )
    }
}
const SUBSCRIPTION_FALLBACK: &str = "Only if the sign-in cannot start in this chat, send the person the Settings link instead: they choose their coding subscription and sign in there, then reply";
/// Studio posts `setup.updated` when the sign-in connects, here or in Settings.
const SUBSCRIPTION_IN_CHAT: &str = "To run a coding session, the person connects their own coding subscription. Start that sign-in in this chat, without a Settings page: reuse the provider they already named, or ask which one they use (claude or codex). Never infer their coding subscription from this chat app or recommend one without being asked. Connecting always needs the person to sign in on that provider's page.Call update providers/subscription with it, and send the authorizationUrl. If it returns a userCode, send that code in the same message and tell them to enter it on that page. If codeEntry is true, ask them to paste back the code the page shows, with an ordinary text input box in the same message, or in plain text if your client cannot show input boxes. Do not use a masked, password or secret input: you must read the code to give it to update providers/subscription/code. If codeEntry is false, do not ask for a code and do not call update providers/subscription/code: read the attempt after they sign in.";

/// Guidance with the coding-subscription sign-in step removed, verbatim, for tests of GitHub
/// advice: that step is a separate connection with its own `userCode`, not GitHub
/// authorization. A GitHub hint anywhere else in the guidance is still there to check.
#[cfg(test)]
pub(crate) fn without_subscription_sign_in(guidance: &str) -> String {
    guidance.replacen(SUBSCRIPTION_IN_CHAT, "", 1)
}

/// App ownership is an installation-admin browser action, not an organization MCP permission.
pub(crate) const APP_MISSING: &str = "This installation has no GitHub App configured.";
/// Studio can't learn its GitHub App right now; it asks again by itself.
const GITHUB_UNAVAILABLE: &str = "GitHub can't be reached right now, so the project's source can't be checked: try again in a minute. Nothing needs setting up, and no operator needs to act.";
const OUR_GIT_UNAVAILABLE: &str = concat!(
    "One or more of the project's Our Git repository connections are unavailable. Reconnect them in ",
    studio_core::product_name!(),
    "."
);

fn repositories(web: &str, rows: Vec<(String, String, i64)>) -> Vec<Value> {
    rows.into_iter()
        .map(|(full_name, base_branch, id)| {
            json!({
                "fullName": full_name,
                "baseBranch": base_branch,
                "provider": "github",
                "repositoryId": id.to_string(),
                "cloneUrl": external_clone_url(web, &full_name),
            })
        })
        .collect()
}

fn missing_steps(github_connected: bool, has_repositories: bool) -> Vec<&'static str> {
    let mut steps = Vec::new();
    if !github_connected {
        steps.push("GitHub is not connected.");
    }
    if !has_repositories {
        steps.push("Choose the repositories available to this project.");
    }
    steps
}

/// Authorization instructions and their machine-readable action have one owner. `advice` is
/// what `read source` says. `instruction` is its part that says what to do; only the member's
/// own link step reads it on its own (`for_member`, `system_mcp::access`).
pub(crate) struct GitHubRecovery {
    pub step: Value,
    pub advice: String,
    pub instruction: String,
}

/// Foreign binders pass no actor progress: their authorization is not this member's attempt.
pub(crate) fn github_pending_step(readiness: &Value, admin: bool, reason: &str) -> GitHubRecovery {
    let retry = || {
        let path = if admin
            && matches!(
                reason,
                "refresh"
                    | "github_unavailable"
                    | "installation_not_connected"
                    | "installation_gone"
            ) {
            "source/repositories"
        } else {
            "source"
        };
        let advice = if readiness["githubUnavailable"] == true {
            GITHUB_UNAVAILABLE.to_owned()
        } else {
            format!(
                "GitHub did not confirm this member's authorization. Retry read {path} when GitHub answers."
            )
        };
        GitHubRecovery {
            step: json!({"actor": "bot", "tool": "read", "path": path, "retryable": true}),
            instruction: advice.clone(),
            advice,
        }
    };
    if readiness
        .get("githubMemberAuthorized")
        .is_some_and(Value::is_null)
        || (readiness.get("githubMemberAuthorized").is_none()
            && readiness["githubUnavailable"] == true)
    {
        return retry();
    }
    let context = match reason {
        "binder_not_linked" => "The member who chose this repository has not linked GitHub.",
        "binder_must_reconnect" => {
            "The member who chose this repository is not authorized where the GitHub key is held."
        }
        "installation_not_connected" => "This GitHub installation is not connected.",
        "installation_gone" => "GitHub no longer has the App installed on this account.",
        "member_not_authorized" if readiness["githubMemberAuthorized"] == true => {
            "This member is already linked to GitHub."
        }
        "member_not_authorized" | "github_unavailable" => "This member has not authorized GitHub.",
        "refresh" => "The available repositories reflect the member's last GitHub authorization.",
        _ => reason,
    };
    let (step, instruction) = if readiness["githubAuthorizationContextUnknown"] == true {
        if readiness["githubAuthorizationNotification"] == true {
            (
                json!({"actor": "member", "action": "authorization_state_changed", "page": "source"}),
                "GitHub authorization state changed; the current step is in Source.".to_owned(),
            )
        } else {
            (
                json!({"actor": "bot", "tool": "read", "path": "source", "action": "check_current_github_authorization"}),
                "Read source and follow its githubNextStep for the current member and organization. The current authorization context could not be identified; do not choose an authorization to replace.".to_owned(),
            )
        }
    } else if readiness["githubDeviceCode"] == "waiting" {
        (
            json!({
                "actor": "bot", "tool": "read", "path": "source?wait=github",
                "action": "wait_for_device_approval",
                "codeExpiresAt": readiness["codeExpiresAt"],
            }),
            waiting_device_approval(readiness["codeExpiresAt"].as_str()),
        )
    } else if reason == "github_unavailable" && readiness["githubMemberAuthorized"] != false {
        return retry();
    } else if readiness["githubMemberAuthorized"] == true
        && readiness["githubConnected"] == true
        && matches!(reason, "member_not_authorized" | "refresh")
    {
        let advice =
            "This member is already linked to GitHub. Choose from the available repositories.";
        return GitHubRecovery {
            step: Value::Null,
            advice: advice.to_owned(),
            instruction: advice.to_owned(),
        };
    } else if !admin && readiness["githubMemberAuthorized"] == true {
        // Linked already: another link moves nothing; an admin connects the App.
        (
            json!({
                "actor": "organization_admin", "action": "connect_github_app",
                "toolAvailable": false, "readAfter": "source",
            }),
            ADMIN_CONNECTS_APP.to_owned(),
        )
    } else if !admin {
        (
            json!({
                "actor": "member", "action": "link_own_github_identity",
                "tool": "update", "path": "github/account", "toolAvailable": true,
                "browserAction": "redirectUrl",
                "page": SettingsPage::PersonalSource.hash(), "readAfter": "source",
            }),
            format!(
                "{OWN_GITHUB_LINK} {OWN_GITHUB_LINK_STEPS}{}",
                previous_attempt(readiness)
            ),
        )
    } else if readiness["githubConnectLink"] == "unopened"
        && readiness["githubDeviceCode"] != "expired"
        && readiness["githubDeviceCode"] != "failed"
    {
        (
            json!({"actor": "organization_admin", "action": "open_existing_connect_link", "readAfter": "source"}),
            "githubConnectLink is unopened: the person has not opened redirectUrl yet. The App install on GitHub is not enough; send only the existing redirectUrl again.".to_owned(),
        )
    } else {
        let detail = previous_attempt(readiness);
        (
            json!({
                "actor": "organization_admin", "tool": "update", "path": "github/installations",
                "browserAction": "installUrl_if_needed_then_userCode_with_verificationUri_if_returned_otherwise_redirectUrl",
                "readAfter": "source/repositories",
            }),
            format!(
                "Call update github/installations to start a new authorization. When it returns userCode, send one short message of two or three sentences: why, in a few words ({PRODUCT_NAME} works on their code in GitHub, so it needs access to their repositories); install the App with installUrl on the account that owns the code and pick the repositories there (leave this out if already installed), then enter userCode at verificationUri and click Authorize, and you will continue once they approve. Do not mention the expiry, {PRODUCT_NAME} sign-in or later steps, and do not ask them to tell you when they are done. If you can run commands on the person's own machine, also copy userCode to their clipboard and open verificationUri. {PRODUCT_NAME} connects GitHub by itself after approval; without a webhook or events subscription, call read source?wait=github right after, repeating while waiting for about 2 minutes in all. If it still waits, end your turn and say you will continue when they are back. Without userCode, send installUrl first only if needed, then send only redirectUrl in the same browser already signed in to this {PRODUCT_NAME} instance; installing on GitHub alone does not connect it. A reply of done is not proof: read source/repositories again to confirm.{detail}"
            ),
        )
    };
    GitHubRecovery {
        step,
        advice: format!("{context} {instruction}"),
        instruction,
    }
}

/// What to do while a device approval waits: the guidance for that step, and the refusal of
/// a call that would replace it.
pub(crate) fn waiting_device_approval(expires_at: Option<&str>) -> String {
    let expiry = expires_at
        .map(|expires_at| format!(" This attempt expires at {expires_at}."))
        .unwrap_or_default();
    format!(
        "GitHub device approval is still pending, but the original code and verification link were not retained for this attempt.{expiry} If you have the original code and link, use them to approve; otherwise wait for this attempt to finish or expire. Do not start another authorization while it is waiting. Call read source?wait=github, repeating while waiting for about 2 minutes in all. If it still waits, end your turn and say you will continue when they are back."
    )
}

/// Why this member's last attempt ended, for the step that starts the next one.
fn previous_attempt(readiness: &Value) -> String {
    if readiness["githubDeviceCode"] == "failed" {
        format!(
            " The previous device authorization failed: {}.",
            readiness["githubDeviceDetail"]
                .as_str()
                .unwrap_or("GitHub did not connect")
        )
    } else if readiness["githubDeviceCode"] == "expired" {
        " The previous device code expired before approval.".to_owned()
    } else if readiness["githubConnectLink"] == "expired" {
        " The previous browser connect link expired.".to_owned()
    } else {
        String::new()
    }
}

/// Binding identity selects whose authorization progress can repair a repository.
pub(crate) fn github_repository_recovery(
    why: crate::github::repositories::Waiting,
    binder_id: Option<uuid::Uuid>,
    binder_name: Option<&str>,
    caller_id: uuid::Uuid,
    readiness: &Value,
    admin: bool,
) -> GitHubRecovery {
    use crate::github::repositories::Waiting;
    match why {
        Waiting::BinderGone => {
            let advice = concat!(
                "The member who chose it is no longer in ",
                studio_core::product_name!(),
                "; an authorized member names the repository again with update source/repositories."
            );
            GitHubRecovery {
                advice: advice.to_owned(),
                instruction: advice.to_owned(),
                step: json!({
                    "actor": "member",
                    "tool": "update", "path": "source/repositories",
                    "action": "name_repository_again",
                }),
            }
        }
        // The reader's own link moves nothing here: the step names the binder and offers no call.
        Waiting::BinderNotLinked | Waiting::BinderMustReconnect if binder_id != Some(caller_id) => {
            let mut step = json!({
                "actor": "repository_binder", "action": "authorize_github",
                "toolAvailable": false,
            });
            if let (Some(name), Some(member)) = (binder_name, binder_id) {
                step["binder"] = json!({"name": name, "memberId": member});
            }
            let advice = "The repository binder must act, not the member reading this response.";
            GitHubRecovery {
                advice: advice.to_owned(),
                instruction: advice.to_owned(),
                step,
            }
        }
        _ => github_pending_step(readiness, admin, why.code()),
    }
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

/// How a member who is not an admin of this instance links their own GitHub account: the ask.
pub(crate) const OWN_GITHUB_LINK: &str = concat!(
    "Tell the person that threads they start push and open pull requests with their own GitHub account, which is not linked yet, and ask whether to link it now. ",
    "When they agree, call update github/account to start a new authorization.",
);
/// What the agent does with the answer to [`OWN_GITHUB_LINK`]; `read source` serves both.
const OWN_GITHUB_LINK_STEPS: &str = concat!(
    concat!(
        "Send only redirectUrl, to open in the browser already signed in to this ",
        studio_core::product_name!(),
        " instance; if you can run commands on the person's own machine, open it there. "
    ),
    concat!(
        "If the page asks them to sign in, they sign in to this ",
        studio_core::product_name!(),
        " instance in that browser and you call update github/account again. "
    ),
    concat!(
        "The page opens ",
        studio_core::product_name!(),
        " Settings: ",
        studio_core::product_name!(),
        " posts setup.updated when it finishes; without a webhook or events subscription, they return and say what it showed. "
    ),
    "Once it is linked, tell the person which GitHub account (githubLogin); if it is not their account, start this step again. ",
    "A reply of done is not proof: read source again.",
);
/// The step for a member who is linked while no admin has connected the App.
pub(crate) const ADMIN_CONNECTS_APP: &str =
    "Connecting the GitHub App is a step for an admin of this instance.";
/// The member's own GitHub account, which their threads push with, is not linked. A copy,
/// with its own subject, of the refusal in `apps/agent/src/delivery_run.rs` for the member
/// who started a thread; nothing ties the two, so change both together.
pub(crate) const NOT_LINKED: &str = "This member has no GitHub account linked. \
    Branches and pull requests from threads they start use their GitHub account.";
/// Setup is finished: the project's repositories and this member's coding subscription.
const DONE_STEP: &str = "Setup is finished. If the person asked for work, start it with create discovery; otherwise tell them they can deliver now and ask what to build, and never start a practice delivery. Also search memory?q=Waiting for setup: start each request found there with create discovery, and forget that fact with update memory/<factId>/removal only after create discovery accepted it; if it failed, keep the fact and tell the person.";
/// A thread can start before setup, so `ready` stays true. Every thread needs the member's
/// coding subscription to do work, and a thread checks out project repositories only when
/// its work needs them. A code change with no repository selected waits. Notify an admin,
/// or a member who can merge Git, to create the Our Git repository. Only work that needs
/// no repository starts with none.
const SUBSCRIPTION_FIRST: &str = "A thread started without the person's coding subscription cannot run yet. It tells the person what is missing, then continues on its own once the subscription connects.";
const REPOSITORIES_WHEN_NEEDED: &str = "Work that needs a repository, including a README edit, needs one selected. Work that needs no repository can start without one.";
const SAVE_WAITING: &str = "If they asked for work that has to wait, save it with create memory as \"Waiting for setup: <their request in their words>\", so it survives a disconnect, and start it with create discovery once what it needs is in place. Other requests do not wait for setup: answer them, and mention setup once.";
/// The project has code connected. Explain the member's coding-session setup separately.
const OWN_SUBSCRIPTION_ONLY: &str = concat!(
    "Tell the person the project's code is connected. Connecting their coding subscription lets ",
    studio_core::product_name!(),
    " run coding sessions for them. Reuse a subscription they already connected or named."
);
/// With the hosted model a thread needs no coding subscription, so nothing here is missing:
/// the agent mentions the optional subscription once and starts nothing on its own.
const HOSTED_CODING_OPTIONAL: &str = concat!(
    "Coding sessions run on ",
    studio_core::product_name!(),
    "'s hosted model, so setup needs no coding subscription. Do not start a coding subscription sign-in and do not ask which provider the person uses. Mention once, in one short sentence, that they can connect their own Claude or Codex coding subscription if they prefer to deliver with it. Start that sign-in only when they ask: call update providers/subscription (read ontology/providers for the steps). During initial onboarding, wait until setup finishes before mentioning this so each setup turn asks only one question."
);
const TEAM_AND_FIRST_TASK_HOSTED: &str = "Recommend inviting teammates so they share the same knowledge, decisions and progress. Ask who to invite and use only authorized recipients. Offer to add a project brief or start their first useful task while other setup waits. During initial onboarding, ask one setup question per turn and wait for the person's answer before moving on; save the teammate invite and first-task offer for after setup finishes.";
const TEAM_AND_FIRST_TASK: &str = "Recommend inviting teammates so they share the same knowledge, decisions and progress. Ask who to invite and use only authorized recipients. Offer to add a project brief or start their first useful task while other setup waits. Do not describe a missing coding subscription as the only remaining step or block knowledge and decisions on it. During initial onboarding, ask one setup question per turn and wait for the person's answer before moving on; save the teammate invite and first-task offer for after setup finishes.";

/// [`for_manager`] for a member whose project repository management comes with being an
/// organization admin.
#[cfg(test)]
pub(crate) fn for_member(readiness: &mut Value, admin: bool) {
    for_manager(readiness, admin, admin, false);
}

/// Adds `canConfigure` and `nextStep`, what to tell the member. `manages`: the member holds
/// Merge Git on the project, so they choose and create its repositories themselves.
/// `admin`: they also administer the organization (connect GitHub, export). Anyone else
/// asks an admin. `card`: the host draws cards, so a sign-in is shown with `show_source`,
/// whose Connect button starts it.
pub(crate) fn for_manager(readiness: &mut Value, admin: bool, manages: bool, card: bool) {
    readiness["canConfigure"] = json!(manages);
    if readiness["provider"] == "github" {
        if readiness["githubUnavailable"] == true {
            readiness["githubNextStep"] =
                github_pending_step(readiness, admin, "member_not_authorized").step;
        } else if readiness["appConfigured"] == false && readiness["githubAppMissing"] == false {
            readiness["githubNextStep"] = json!({
                "actor": "operator", "action": "repair_github_callback",
                "toolAvailable": false, "readAfter": "source",
            });
        } else if readiness["appConfigured"] == false {
            readiness["githubNextStep"] = json!({
                "actor": if readiness["githubAppManagement"] == "operator" { "operator" } else { "installation_admin" },
                "action": if readiness["githubAppManagement"] == "operator" { "configure_github_app" } else { "check_own_app_support_in_browser" },
                "page": if readiness["githubAppManagement"] == "operator" { Value::Null } else { json!(SettingsPage::InstanceSource.hash()) },
                "toolAvailable": false,
                "readAfter": "source",
            });
        } else {
            readiness["githubNextStep"] =
                github_pending_step(readiness, admin, "member_not_authorized").step;
        }
    }
    let url = readiness["studioUrl"].as_str().unwrap_or_default();
    let hosted = readiness["hostedCoding"] == true;
    // The hosted model makes the subscription optional: a missing one is not a missing step.
    let subscription_missing = readiness["codingSubscription"] == false && !hosted;
    let optional_mention = hosted && readiness["codingSubscription"] == false;
    let ready = readiness["sourceReady"] != false && !subscription_missing;
    // The team and first task, and with the hosted model and no subscription of the member's
    // own, the mention that they can connect one.
    let team = match (hosted, optional_mention) {
        (true, true) => format!("{TEAM_AND_FIRST_TASK_HOSTED} {HOSTED_CODING_OPTIONAL}"),
        (true, false) => TEAM_AND_FIRST_TASK_HOSTED.to_owned(),
        (false, _) => TEAM_AND_FIRST_TASK.to_owned(),
    };
    // Threads the member starts push with their own GitHub account: until it is linked,
    // linking it is their next step, not "Setup is finished", in the words `access` uses. As
    // in the other unfinished states, a request that has to wait is saved, and the team and a
    // first task come next.
    if ready && readiness["mustConnectGitHub"] == true {
        let link = github_advice(readiness, admin, card, |recovery| recovery.instruction);
        readiness["nextStep"] = json!(format!("{NOT_LINKED} {link} {SAVE_WAITING} {team}"));
        return;
    }
    if ready {
        readiness["nextStep"] = json!(format!("{DONE_STEP} {team}"));
        return;
    }
    let mut parts = Vec::new();
    if readiness["sourceReady"] != false {
        parts.push(OWN_SUBSCRIPTION_ONLY);
    }
    if subscription_missing {
        parts.push(SUBSCRIPTION_FIRST);
    }
    if readiness["sourceReady"] == false {
        parts.push(REPOSITORIES_WHEN_NEEDED);
    }
    parts.push(SAVE_WAITING);
    parts.push(if hosted {
        TEAM_AND_FIRST_TASK_HOSTED
    } else {
        TEAM_AND_FIRST_TASK
    });
    let mut next = parts.join(" ");
    if readiness["sourceReady"] == false {
        let our_git_available =
            super::create::available() || readiness["ourGitCreationAvailable"] == true;
        let github_only_source = !our_git_available && readiness["provider"] != "our_git";
        let can_start_github_now = github_only_source
            && admin
            && readiness["appConfigured"] != false
            && readiness["githubUnavailable"] != true
            && (readiness["githubNextStep"]["path"] == "github/installations"
                || (readiness["provider"].is_null()
                    && readiness["githubDeviceCode"] != "waiting"
                    && readiness["githubConnectLink"] != "unopened"));
        if our_git_available {
            next.push_str(concat!(" During initial onboarding, handle only connecting code in this turn and wait for the person's answer before offering local coding agents or other setup steps. Recommend connecting code because it lets ", studio_core::product_name!(), " inspect the real project and make changes that fit it. First inspect repository connections available in this chat, project context and the configured project source. Reuse the known host, and keep a repository the person already named as their choice; then obtain any required ", studio_core::product_name!(), " authorization. Ask which host holds their code only when those sources leave it unclear. Do not ask which repository before GitHub connects: the person picks the account and repositories on GitHub's install page. Accept the host they name without listing every provider. An empty project reporting provider github does not establish that the person uses GitHub. For another host, read ontology/source and the available source settings before describing support."));
            next.push_str(&without_github(url, admin, manages));
            next.push_str(" Do not start GitHub authorization unless GitHub is the requested source. These connections make the shared workspace more useful, but knowledge, decisions and repository-free work can continue while setup waits. An empty project reporting provider github is not a request to connect GitHub. Only if the person asks to connect GitHub, ");
        } else {
            next.push_str(concat!(" During initial onboarding, handle only connecting code in this turn and wait for the person's answer before offering local coding agents or other setup steps. Recommend connecting code because it lets ", studio_core::product_name!(), " inspect the real project and make changes that fit it. First inspect repository connections available in this chat, project context and the configured project source. Reuse the known host, and keep a repository the person already named as their choice; then obtain any required ", studio_core::product_name!(), " authorization. Do not ask which repository before GitHub connects: the person picks the account and repositories on GitHub's install page. Accept the host they name without listing every provider. If the person already named another Git host (such as GitLab, Bitbucket, or Gitea), do not start GitHub authorization: read ontology/source and the available source settings before describing support."));
            if can_start_github_now && card {
                next.push_str(" Otherwise, because GitHub is this instance's configured code connection, do not ask the person to confirm before starting GitHub authorization: ");
                next.push_str(&card_sign_in("github"));
                next.push_str(
                    " Let them know they can say skip to leave code unconnected for now.",
                );
            } else if can_start_github_now {
                next.push_str(" Otherwise, because GitHub is this instance's configured code connection, do not ask the person to confirm before starting GitHub authorization: call update github/installations right away and present the install link and device code (or connect link) directly in this turn, while letting them know they can say skip to leave code unconnected for now.");
            }
            next.push_str(" These connections make the shared workspace more useful, but knowledge, decisions and repository-free work can continue while setup waits. ");
        }
        next.push_str(&source_next(readiness, admin, manages, url, hosted, card));
    }
    if let Some(note) = readiness["codingSubscriptionNote"].as_str() {
        next.push_str(&format!(
            " Tell the person once: {note} Their connection stays."
        ));
    }
    if optional_mention {
        next.push(' ');
        next.push_str(HOSTED_CODING_OPTIONAL);
    }
    if subscription_missing {
        let origin = url.split_once("/#").map(|(o, _)| o).unwrap_or_default();
        next.push(' ');
        if card {
            next.push_str(SUBSCRIPTION_CHOICE);
            next.push(' ');
            next.push_str("Call show_source with service set to that provider: its Connect button starts the sign-in. If no card shows, give the person show_source's studioUrl.");
        } else {
            next.push_str(SUBSCRIPTION_IN_CHAT);
            next.push_str(SUBSCRIPTION_WHEN_NEEDED);
        }
        next.push(' ');
        next.push_str(&subscription_fallback(origin));
    }
    readiness["nextStep"] = json!(next);
}

/// The coding subscription connects beside the code, in parallel, not after it.
const SUBSCRIPTION_WHEN_NEEDED: &str = " Connect the coding subscription in the same step as the code, not after it. Start the subscription sign-in now and tell the person once that they can finish both browser sign-ins while each one waits. Reuse an existing connection.";

/// The `read source` argument a host that draws cards gets from the server, never from the
/// path: its route takes no such query.
pub(crate) const SIGN_IN_BY_CARD: &str = "signInByCard";
/// The subscription step on a card host: which provider, without starting its sign-in.
const SUBSCRIPTION_CHOICE: &str = "To run a coding session, the person connects their own coding subscription: reuse the provider they already named, or ask which one they use (claude or codex). Never infer their coding subscription from this chat app or recommend one without being asked.";

/// A card host's sign-in step for `service`, in place of the `update` call that starts it.
pub(crate) fn card_sign_in(service: &str) -> String {
    format!(
        "Call show_source with service {service}: its Connect button starts the sign-in. If no card shows, give the person show_source's studioUrl."
    )
}

/// The card host's step for a GitHub recovery whose next step is a sign-in, or none.
fn card_github(step: &Value) -> Option<String> {
    let service = match step["path"].as_str()? {
        "github/installations" => "github",
        "github/account" => "github-account",
        _ => return None,
    };
    (step["tool"] == "update").then(|| card_sign_in(service))
}

/// What to tell the member about GitHub, in the words `plain` picks; on a card host a sign-in
/// goes through the card.
fn github_advice(
    readiness: &Value,
    admin: bool,
    card: bool,
    plain: fn(GitHubRecovery) -> String,
) -> String {
    let recovery = github_pending_step(readiness, admin, "member_not_authorized");
    card.then(|| card_github(&recovery.step))
        .flatten()
        .unwrap_or_else(|| plain(recovery))
}

/// GitHub is one way to connect code, not a requirement. A missing Our Git repository
/// blocks delivery that needs one. Notify an admin, or a member who can merge Git, to
/// create it. Do not create it as part of the delivery.
fn without_github(url: &str, admin: bool, manages: bool) -> String {
    if manages {
        // Exports stay with an organization admin, so only an admin's agent offers one.
        let export = if admin {
            " Afterwards the person can keep a copy on GitHub, GitLab, Bitbucket or Gitea: read ontology/source, then update source/export."
        } else {
            ""
        };
        return format!(
            " A team that does not use GitHub, or has no code yet, needs no GitHub connection and no GitHub account, and can deliver without connecting a git provider. When no repository is selected, do not start a delivery that needs one. Read teammates?grantors=git_merge, offer to message an admin or a member who can merge Git changes in this project, and send it with message teammates/<memberId> only after the person agrees to the words. A reply arrives as a message on this connection. Do not ask them to set up a webhook to hear it. The request is that they create the Our Git repository. A name is required and the base branch is main unless they name another. They can create it on the project's Source page, or with create source/our-git/repositories?key=<key> (the name as body, and &branch=<branch> only when they named one). Do not invent a name, do not create it as part of this delivery, and do not send the person to connect GitHub.{export} Importing a repository from another Git host stays on the project's Source page at {url}. Never ask for an access token in chat, and never tell a person to create a GitHub account for this."
        );
    }
    format!(
        " A team that does not use GitHub, or has no code yet, needs no GitHub connection and no GitHub account, and can deliver without connecting a git provider. This member cannot create the repository. Do not start a delivery that needs one. Read teammates?grantors=git_merge, offer to message an admin or a member who can merge Git changes in the project (a Contributor or an Admin), and send it with message teammates/<memberId> only after the person agrees to the words. A reply arrives as a message on this connection. Do not ask them to set up a webhook. They create the Our Git repository on the project's Source page at {url}. A name is required and the base branch is main unless they name another. Do not describe that as connecting an external git provider, and do not tell the person to connect GitHub or create a GitHub account."
    )
}

fn source_next(
    readiness: &Value,
    admin: bool,
    manages: bool,
    url: &str,
    hosted: bool,
    card: bool,
) -> String {
    // Without the hosted model the subscription is the other setup step to continue with.
    let carry_on = if hosted {
        "Knowledge, decisions and repository-free work can continue."
    } else {
        "Continue with the coding subscription."
    };
    if readiness["githubUnavailable"] == true {
        format!(
            "{} {carry_on}",
            github_advice(readiness, admin, card, |recovery| recovery.advice)
        )
    } else if readiness["appConfigured"] == false && readiness["githubAppMissing"] == false {
        format!(
            "{} An operator must correct the GitHub callback or this {PRODUCT_NAME} instance's public address. {carry_on}",
            source_steps(readiness)
        )
    } else if readiness["appConfigured"] == false {
        let app_step = if readiness["githubAppManagement"] == "operator" {
            "An operator must configure the GitHub App in this installation's settings."
        } else {
            concat!(
                "An installation administrator must sign in to ",
                studio_core::product_name!(),
                " and check Settings > Instance > Source > GitHub. If Create your own App or Use an existing App is available, they can configure it there. If not, ask the operator to check App configuration and sandbox access support. Organization-admin permission alone does not grant this browser action."
            )
        };
        // Where Studio can create a repository, the guidance before this step already says so.
        let alternative =
            if !super::create::available() && super::our_git::installation_base().is_ok() {
                format!(" An admin of this instance can connect Our Git at {url}.")
            } else {
                String::new()
            };
        format!("{APP_MISSING} {app_step}{alternative} Tell the person once. {carry_on}")
    } else if readiness["provider"] == "our_git" {
        format!("an admin of this instance can reconnect Our Git in {PRODUCT_NAME} at {url}.")
    } else if manages {
        let mut how = vec![github_advice(readiness, admin, card, |recovery| {
            recovery.advice
        })];
        if readiness["repositories"]
            .as_array()
            .is_none_or(Vec::is_empty)
        {
            how.push(
                concat!("choose the repositories here: read source/repositories. If the person named repositories, save only the named ones that available lists, each on its default branch unless they named a branch, with update source/repositories. If a named repository is not in available, never save another repository in its place: in one message, tell them it is not shared with ", studio_core::product_name!(), " and give the one step that the refusal names; follow its authorization step, and read source/repositories again once GitHub connects. If the person wants a new repository or has no code yet, save nothing: give them the createUrl from newRepository for their account, with &name=<name> added when they named it (ask which account only when there are two or more), say that they create the repository there and reply when it exists; then read source/repositories again and save only that new repository, on its default branch (", studio_core::product_name!(), " adds a first commit to an empty repository). If it is not in available and repositoriesComplete is true, give its shareWithAppUrl so they add the repository to the GitHub App, then read again. Only if it is still not in available, follow newRepositoryRefresh: it starts a new GitHub authorization, so send its code with its link (otherwise its connect link), say the earlier approval does not cover the new repository, and wait with read source?wait=github; then read source/repositories again. If they named none and did not ask for a new repository, save nothing yet: in one message, ask once whether the project uses an existing repository or a new one. List what available has by fullName (when more than 10, the count and the accounts instead) and give the createUrl from newRepository for the new one. Then save only the repositories they name, each on its default branch, with update source/repositories, or follow the new-repository steps above. If your client blocks the save, name the repositories and branch in one line and save them on the person's yes. Ask about a base branch only if they name one. If repositoriesComplete is false, follow each unreachableAccounts nextStep; an errored lookup is not an empty account. When the complete list is empty, give the createUrl from newRepository to start a new repository, or the App's settings on GitHub to share an existing one, then they reply. Never send an empty update").to_owned(),
            );
        }
        format!(
            "tell the person what is missing ({}), then, {}they can set it up now: {}.",
            source_steps(readiness).trim_end_matches('.'),
            if admin {
                "as an admin of this instance, "
            } else {
                "as a member who can merge Git changes in this project, "
            },
            how.join(", then ").trim_end_matches('.')
        )
    } else {
        format!(
            "{} The responsible repository binder or an admin of this instance must address the source access described here: {}",
            github_advice(readiness, admin, card, |recovery| recovery.advice),
            source_steps(readiness)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clone_url_is_the_instance_git_path() {
        assert_eq!(
            clone_url("https://acme.example/", "team/app"),
            "https://acme.example/git/team/app.git"
        );
        assert_eq!(
            clone_url("http://localhost:5173", "team/app"),
            "http://localhost:5173/git/team/app.git"
        );
    }

    #[test]
    fn unknown_member_authorization_precedes_device_history() {
        for admin in [false, true] {
            for progress in ["none", "waiting", "expired", "failed"] {
                let mut status = json!({
                    "provider": "github", "sourceReady": false, "codingSubscription": true,
                    "appConfigured": true, "githubConnected": true, "githubMemberAuthorized": null,
                    "githubDeviceCode": progress, "repositories": [], "sourceMissing": ["Choose repositories."],
                });
                for_member(&mut status, admin);
                assert_eq!(status["githubNextStep"]["path"], "source");
                assert_eq!(status["githubNextStep"]["retryable"], true);
                let next = status["nextStep"].as_str().unwrap();
                assert!(
                    next.contains("Retry read source when GitHub answers."),
                    "{next}"
                );
                assert!(!next.contains("update github/installations"), "{next}");
                assert!(!next.contains("update github/account"), "{next}");
                for reason in ["refresh", "github_unavailable", "installation_gone"] {
                    let recovery = github_pending_step(&status, admin, reason);
                    assert_eq!(
                        recovery.step["path"],
                        if admin {
                            "source/repositories"
                        } else {
                            "source"
                        }
                    );
                    assert_eq!(recovery.step["retryable"], true);
                }
            }
        }
    }

    #[test]
    fn authorized_member_waits_but_does_not_restart_for_history() {
        for admin in [false, true] {
            for progress in ["none", "waiting", "expired", "failed"] {
                let status = json!({
                    "githubUnavailable": true,
                    "githubConnected": true, "githubMemberAuthorized": true,
                    "githubDeviceCode": progress, "codeExpiresAt": "2026-11-12T12:00:00Z",
                });
                for reason in ["member_not_authorized", "refresh"] {
                    let recovery = github_pending_step(&status, admin, reason);
                    if progress == "waiting" {
                        assert_eq!(recovery.step["action"], "wait_for_device_approval");
                        assert!(recovery.advice.contains("2026-11-12T12:00:00Z"));
                    } else {
                        assert!(recovery.step.is_null());
                        assert!(recovery.advice.contains("already linked"));
                    }
                }
                assert!(
                    !github_pending_step(&status, admin, "installation_gone")
                        .step
                        .is_null()
                );
                let foreign_binder = github_repository_recovery(
                    crate::github::repositories::Waiting::BinderNotLinked,
                    Some(Uuid::new_v4()),
                    None,
                    Uuid::new_v4(),
                    &status,
                    admin,
                );
                assert_eq!(foreign_binder.step["actor"], "repository_binder");
            }
        }
    }

    #[test]
    fn authorized_nonadmin_does_not_repeat_personal_authorization() {
        let mut status = json!({
            "provider": "github", "sourceReady": false, "codingSubscription": true,
            "appConfigured": true, "githubConnected": true, "githubMemberAuthorized": true,
            "repositories": [], "sourceMissing": ["Choose repositories."],
        });
        for_member(&mut status, false);
        let next = status["nextStep"].as_str().unwrap();
        assert!(!next.contains("update github/account"), "{next}");
        assert!(next.contains("admin of this instance"), "{next}");
        assert!(next.contains("Choose repositories."), "{next}");
        // Linked, but no admin has connected the App: an admin acts, not another link.
        status["githubConnected"] = json!(false);
        for_member(&mut status, false);
        assert_eq!(
            status["githubNextStep"],
            json!({
                "actor": "organization_admin", "action": "connect_github_app",
                "toolAvailable": false, "readAfter": "source",
            })
        );
        let next = status["nextStep"].as_str().unwrap();
        assert!(!next.contains("update github/account"), "{next}");
        assert!(next.contains(ADMIN_CONNECTS_APP), "{next}");
    }

    #[test]
    fn app_setup_respects_the_installation_boundary() {
        for admin in [false, true] {
            let mut status = json!({
                "provider": "github", "sourceReady": false, "codingSubscription": true,
                "appConfigured": false, "githubAppManagement": "browser_check",
                "sourceMissing": [APP_MISSING], "studioUrl": "https://studio.test/#settings/projects/p/source",
            });
            for_member(&mut status, admin);
            assert_eq!(status["githubNextStep"]["actor"], "installation_admin");
            assert_eq!(status["githubNextStep"]["toolAvailable"], false);
            let next = status["nextStep"].as_str().unwrap();
            assert!(next.contains("Create your own App"));
            assert!(next.contains("operator"));
            assert!(!next.contains("Settings cannot create"));
            status["githubAppManagement"] = json!("operator");
            for_member(&mut status, admin);
            assert_eq!(status["githubNextStep"]["actor"], "operator");
            assert!(
                !status["nextStep"]
                    .as_str()
                    .unwrap()
                    .contains("Create your own App")
            );
        }
    }

    #[test]
    fn member_authorization_is_not_organization_installation() {
        for admin in [false, true] {
            let mut status = json!({
                "provider": "github", "sourceReady": false, "codingSubscription": true,
                "appConfigured": true, "githubConnected": true, "githubMemberAuthorized": false,
                "repositories": [], "sourceMissing": ["Choose repositories."], "studioUrl": "https://studio.test/#settings/projects/p/source",
            });
            for_member(&mut status, admin);
            assert_eq!(
                status["githubNextStep"],
                github_pending_step(&status, admin, "member_not_authorized").step
            );
            if admin {
                assert_eq!(
                    status["githubNextStep"]["browserAction"],
                    "installUrl_if_needed_then_userCode_with_verificationUri_if_returned_otherwise_redirectUrl"
                );
            } else {
                // A member who is not an admin links by the browser link alone.
                assert_eq!(status["githubNextStep"]["browserAction"], "redirectUrl");
                let advice = github_pending_step(&status, admin, "member_not_authorized").advice;
                assert!(!advice.contains("userCode"), "{advice}");
            }
            assert!(status["nextStep"].as_str().unwrap().contains(if admin {
                "redirectUrl"
            } else {
                "update github/account"
            }));
        }
    }

    /// Staging, 19 Nov 2026: a member whose GitHub account was not linked read "Setup is
    /// finished … tell them they can deliver now", although their threads push with that
    /// account. With the project's code connected, the member's own link is the next step,
    /// and as in every unfinished state, a request that has to wait is saved and the team and
    /// a first task come next (with the hosted model, also the optional-subscription mention).
    #[test]
    fn a_member_who_must_link_github_is_not_told_setup_is_finished() {
        let cases = [(false, false), (false, true), (true, false), (true, true)];
        for (admin, hosted) in cases {
            let mut status = json!({
                "provider": "github", "sourceReady": true, "codingSubscription": !hosted,
                "hostedCoding": hosted, "appConfigured": true, "githubConnected": true,
                "githubMemberAuthorized": false, "mustConnectGitHub": true,
                "repositories": [{"fullName": "acme/app", "baseBranch": "main"}],
                "sourceMissing": [], "studioUrl": "https://studio.test/#settings/projects/p/source",
            });
            for_member(&mut status, admin);

            let link = github_pending_step(&status, admin, "member_not_authorized");
            if !admin {
                assert_eq!(
                    link.instruction,
                    format!("{OWN_GITHUB_LINK} {OWN_GITHUB_LINK_STEPS}")
                );
            }
            let team = if hosted {
                format!("{TEAM_AND_FIRST_TASK_HOSTED} {HOSTED_CODING_OPTIONAL}")
            } else {
                TEAM_AND_FIRST_TASK.to_owned()
            };
            let expected = format!("{NOT_LINKED} {} {SAVE_WAITING} {team}", link.instruction);
            assert_eq!(
                status["nextStep"], expected,
                "admin {admin}, hosted {hosted}"
            );
            assert_eq!(status["githubNextStep"], link.step);
        }
    }

    #[test]
    fn unknown_app_and_unusable_callback_do_not_offer_authorization() {
        let mut status = json!({
            "provider": "github", "sourceReady": false, "codingSubscription": true,
            "appConfigured": null, "githubUnavailable": true, "githubMemberAuthorized": null,
            "sourceMissing": [GITHUB_UNAVAILABLE], "studioUrl": "https://studio.test/#settings/projects/p/source",
        });
        for_member(&mut status, true);
        assert_eq!(status["githubNextStep"]["tool"], "read");
        assert_eq!(status["githubNextStep"]["path"], "source");
        assert!(
            !status["nextStep"]
                .as_str()
                .unwrap()
                .contains("update github/installations")
        );
        status["githubUnavailable"] = json!(false);
        status["appConfigured"] = json!(false);
        status["githubAppMissing"] = json!(false);
        status["sourceMissing"] = json!(["The shared callback cannot return to this Hamster."]);
        for_member(&mut status, true);
        assert_eq!(status["githubNextStep"]["actor"], "operator");
        assert_eq!(status["githubNextStep"]["action"], "repair_github_callback");
        let next = status["nextStep"].as_str().unwrap();
        assert!(next.contains("shared callback"));
        assert!(!next.contains(APP_MISSING));
        assert!(!next.contains("Create your own App"));
    }

    #[test]
    fn a_card_host_shows_each_sign_in_with_show_source() {
        let unconnected = json!({
            "ready": true, "sourceReady": false, "codingSubscription": false,
            "provider": "github", "ourGitCreationAvailable": false,
            "appConfigured": true, "githubConnected": false, "mustConnectGitHub": true,
            "repositories": [], "sourceMissing": missing_steps(false, false),
            "studioUrl": "https://studio.test/#settings/projects/p/source",
        });
        for admin in [true, false] {
            let mut card = unconnected.clone();
            for_manager(&mut card, admin, admin, true);
            let next = card["nextStep"].as_str().unwrap();
            assert!(next.contains("Call show_source with service"), "{next}");
            for start in [
                "update github/installations",
                "update github/account",
                "update providers/subscription",
            ] {
                assert!(!next.contains(start), "{start}: {next}");
            }
            let mut plain = unconnected.clone();
            for_member(&mut plain, admin);
            assert!(!plain["nextStep"].as_str().unwrap().contains("show_source"));
        }
        let mut ready = json!({"ready": true, "sourceReady": true, "codingSubscription": true, "studioUrl": "u"});
        for_manager(&mut ready, true, true, true);
        assert_eq!(
            ready["nextStep"],
            format!("{DONE_STEP} {TEAM_AND_FIRST_TASK}")
        );
    }

    #[test]
    fn steps_name_what_is_missing_in_order() {
        assert_eq!(missing_steps(true, true), Vec::<&str>::new());
        assert_eq!(missing_steps(false, false).len(), 2);
        assert_eq!(missing_steps(false, true)[0], "GitHub is not connected.");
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
                && next.contains("tell the person what is missing (GitHub is not connected")
                && next.contains("update source/repositories")
                && next.contains(
                    "ask once whether the project uses an existing repository or a new one"
                )
                && next.contains("Never send an empty update")
                && next.contains("send only redirectUrl")
                && next.contains("installUrl")
                && next.contains("not proof")
                && !next.contains("ask which ones"),
            "{next}"
        );
        if super::super::create::available() {
            assert!(
                next.contains("message teammates/<memberId>")
                    && next.contains("Do not ask them to set up a webhook")
                    && next.contains("do not start a delivery that needs one")
                    && !next.contains("gh repo create"),
                "{next}"
            );
        } else {
            assert!(
                !next.contains("Our Git") && !next.contains("message teammates"),
                "{next}"
            );
        }
        assert!(!next.contains(OWN_SUBSCRIPTION_ONLY), "{next}");
        // An unopened or expired connect link gets its own step, not the install-first one.
        for link in ["unopened", "expired"] {
            let mut stale = without_source.clone();
            stale["githubConnectLink"] = json!(link);
            for_member(&mut stale, true);
            let next = stale["nextStep"].as_str().unwrap();
            let step = github_pending_step(&stale, true, "member_not_authorized").advice;
            assert!(
                next.contains(&step) && !next.contains("Send installUrl first"),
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
                .contains("admin of this instance")
        );
        let mut no_app = json!({"ready": true, "sourceReady": false, "appConfigured": false, "githubAppManagement": "operator", "studioUrl": "u", "sourceMissing": [APP_MISSING]});
        for_member(&mut no_app, true);
        let blocked = no_app["nextStep"].as_str().unwrap();
        assert!(
            blocked.contains("operator")
                && blocked.contains("coding subscription")
                && blocked.contains("installation's settings")
                // Our Git is offered only where this process configures it.
                && (super::super::our_git::configured_base().is_some()
                    || !blocked.contains("Our Git")),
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
                    < next.find("https://studio.test/#settings/personal-inference")
                && next.contains("Only if the sign-in cannot start in this chat"),
            "{next}"
        );
        assert!(
            next.contains(SUBSCRIPTION_WHEN_NEEDED) && !next.contains("GitHub first"),
            "{next}"
        );
        assert_eq!(subscription["ready"], true);
        // The subscription connects beside the code, not after it, and no text defers it.
        assert!(
            next.contains("in the same step as the code")
                && !next.contains("only when the requested work"),
            "{next}"
        );
        // A new project on a GitHub-only (micro) instance starts GitHub authorization right away
        // unless the person named another host; a multi-host instance (ourGitCreationAvailable)
        // keeps the explicit-request guard.
        let mut fresh = json!({
            "ready": true, "sourceReady": false, "codingSubscription": false,
            "provider": "github", "ourGitCreationAvailable": false,
            "appConfigured": true, "githubConnected": false, "mustConnectGitHub": true,
            "repositories": [], "sourceMissing": missing_steps(false, false),
            "studioUrl": format!("{origin}/#settings/projects/p/source"),
        });
        for_member(&mut fresh, true);
        let next = fresh["nextStep"].as_str().unwrap();
        assert!(
            next.contains(SUBSCRIPTION_WHEN_NEEDED)
                && next.contains("First inspect repository connections available in this chat")
                && next.contains(
                    "do not ask the person to confirm before starting GitHub authorization: call update github/installations right away"
                )
                && next.contains("say skip to leave code unconnected for now")
                && next.contains("If the person already named another Git host")
                && !next.contains("If the person chooses to connect the configured repository source")
                && next.find("First inspect repository connections")
                    < next.find("update github/installations")
                && next.contains("reuse the provider they already named")
                && next.contains("Never infer their coding subscription"),
            "{next}"
        );
        let mut multi_host = fresh.clone();
        multi_host["ourGitCreationAvailable"] = json!(true);
        for_member(&mut multi_host, true);
        let multi_next = multi_host["nextStep"].as_str().unwrap();
        assert!(
            multi_next.contains(
                "Do not start GitHub authorization unless GitHub is the requested source"
            ) && multi_next.contains(
                "An empty project reporting provider github is not a request to connect GitHub."
            ) && !multi_next.contains("call update github/installations right away"),
            "{multi_next}"
        );
        // Connected GitHub does not prevent independent subscription setup.
        let mut connected = fresh.clone();
        connected["githubConnected"] = json!(true);
        connected["sourceMissing"] = json!(missing_steps(true, false));
        for_member(&mut connected, true);
        let next = connected["nextStep"].as_str().unwrap();
        assert!(
            next.contains(SUBSCRIPTION_WHEN_NEEDED) && !next.contains("GitHub first"),
            "{next}"
        );
        let mut ready = json!({"ready": true, "studioUrl": "u"});
        for_member(&mut ready, false);
        assert_eq!(
            ready["nextStep"],
            format!("{DONE_STEP} {TEAM_AND_FIRST_TASK}")
        );
        assert!(
            ready["nextStep"]
                .as_str()
                .unwrap()
                .contains("Recommend inviting teammates")
        );
        // Finished only when both the repositories and the subscription are in place.
        let mut done = json!({"ready": true, "sourceReady": true, "codingSubscription": true, "studioUrl": "u"});
        for_member(&mut done, true);
        assert_eq!(
            done["nextStep"],
            format!("{DONE_STEP} {TEAM_AND_FIRST_TASK}")
        );
        let mut no_subscription = json!({"ready": true, "sourceReady": true, "codingSubscription": false, "studioUrl": "https://studio.test/#settings/projects/p/source"});
        for_member(&mut no_subscription, true);
        // Connected code still offers team collaboration and a first task.
        let own = no_subscription["nextStep"].as_str().unwrap();
        assert!(
            own.starts_with(&format!(
                "{OWN_SUBSCRIPTION_ONLY} {SUBSCRIPTION_FIRST} {SAVE_WAITING}"
            )) && own.contains("Waiting for setup:")
                && own.contains("Recommend inviting teammates")
                && own.contains("first useful task")
                && !own.contains("only their own coding subscription is left"),
            "{own}"
        );
        // Without a known origin the step names the page and never a relative link.
        let mut no_origin = json!({"ready": true, "codingSubscription": false, "studioUrl": ""});
        for_member(&mut no_origin, false);
        let next = no_origin["nextStep"].as_str().unwrap();
        assert!(
            next.contains("Settings → Personal → Inference") && !next.contains("/#settings"),
            "{next}"
        );
    }

    /// With the hosted model a missing subscription is not a missing step: no sign-in
    /// instruction, one optional mention, and setup is finished once the code is connected.
    #[test]
    fn the_hosted_model_makes_the_subscription_optional() {
        let url = "https://studio.test/#settings/projects/p/source";
        let mut done = json!({"ready": true, "sourceReady": true, "codingSubscription": false, "hostedCoding": true, "studioUrl": url});
        for_member(&mut done, true);
        let next = done["nextStep"].as_str().unwrap();
        assert!(next.starts_with(DONE_STEP), "{next}");
        assert!(next.ends_with(HOSTED_CODING_OPTIONAL), "{next}");
        assert_eq!(next.matches("Claude or Codex").count(), 1, "{next}");
        for forbidden in [
            SUBSCRIPTION_IN_CHAT,
            SUBSCRIPTION_FIRST,
            SUBSCRIPTION_WHEN_NEEDED,
            OWN_SUBSCRIPTION_ONLY,
        ] {
            assert!(!next.contains(forbidden), "{next}");
        }
        assert!(
            !next.contains("cannot run yet") && !next.contains("Settings → Personal → Inference"),
            "{next}"
        );
        // Connected own subscription: nothing to mention.
        let mut own = json!({"ready": true, "sourceReady": true, "codingSubscription": true, "hostedCoding": true, "studioUrl": url});
        for_member(&mut own, true);
        assert_eq!(
            own["nextStep"],
            format!("{DONE_STEP} {TEAM_AND_FIRST_TASK_HOSTED}")
        );
        // Code still missing: the repository step stays, the subscription step does not.
        let mut code = json!({
            "ready": true, "sourceReady": false, "codingSubscription": false, "hostedCoding": true,
            "appConfigured": false, "githubAppMissing": true, "githubAppManagement": "operator",
            "studioUrl": url, "sourceMissing": [APP_MISSING],
        });
        for_member(&mut code, true);
        let next = code["nextStep"].as_str().unwrap();
        assert!(
            next.contains(REPOSITORIES_WHEN_NEEDED) && next.contains("operator"),
            "{next}"
        );
        assert!(next.ends_with(HOSTED_CODING_OPTIONAL), "{next}");
        assert!(
            !next.contains("Continue with the coding subscription"),
            "{next}"
        );
        for forbidden in [
            SUBSCRIPTION_IN_CHAT,
            SUBSCRIPTION_FIRST,
            SUBSCRIPTION_WHEN_NEEDED,
        ] {
            assert!(!next.contains(forbidden), "{next}");
        }
        // Without the hosted model, the subscription is still required, as before.
        let mut needed = json!({"ready": true, "sourceReady": true, "codingSubscription": false, "hostedCoding": false, "studioUrl": url});
        for_member(&mut needed, true);
        let next = needed["nextStep"].as_str().unwrap();
        assert!(
            next.contains(SUBSCRIPTION_FIRST) && next.contains(SUBSCRIPTION_IN_CHAT),
            "{next}"
        );
        assert!(!next.contains(HOSTED_CODING_OPTIONAL), "{next}");
    }

    #[test]
    fn repository_choice_is_made_on_github_and_a_refused_name_is_not_replaced() {
        let mut status = json!({
            "provider": "github", "sourceReady": false, "codingSubscription": true,
            "appConfigured": true, "githubConnected": true, "githubMemberAuthorized": true,
            "repositories": [], "sourceMissing": ["Choose repositories."],
        });
        for_member(&mut status, true);
        let next = status["nextStep"].as_str().unwrap();
        assert!(!next.contains("Ask where their code lives"), "{next}");
        assert!(
            next.contains("Do not ask which repository before GitHub connects: the person picks the account and repositories on GitHub's install page."),
            "{next}"
        );
        assert!(
            next.contains("keep a repository the person already named as their choice"),
            "{next}"
        );
        assert!(
            !next.contains("Save without asking when the choice is fixed"),
            "{next}"
        );
        let (named, unnamed) = next
            .split_once("If they named none and did not ask for a new repository, save nothing yet")
            .unwrap_or_else(|| {
                panic!("With no named repository, the person chooses existing or new: {next}")
            });
        assert!(
            named.contains("If a named repository is not in available, never save another repository in its place"),
            "{next}"
        );
        assert!(!named.contains("every repository"), "{next}");
        assert!(
            unnamed.contains("createUrl") && !unnamed.contains("save without asking"),
            "{next}"
        );
        let mut start = json!({
            "provider": "github", "appConfigured": true, "githubConnected": false,
            "githubMemberAuthorized": false,
        });
        for_member(&mut start, true);
        let advice = github_pending_step(&start, true, "member_not_authorized").advice;
        assert!(
            advice.contains("on the account that owns the code and pick the repositories there"),
            "{advice}"
        );
    }

    /// On a micro instance (`ourGitCreationAvailable: false`) where GitHub is the configured code
    /// connection, an admin starts GitHub authorization directly without a pre-confirmation turn
    /// (unless waiting on a pending code/link, non-admin, or app unconfigured), while multi-host
    /// instances keep the explicit-request guard.
    #[test]
    fn micro_instance_starts_github_without_preconfirmation_when_safe() {
        let mut micro_admin = json!({
            "provider": "github", "sourceReady": false, "hostedCoding": true,
            "codingSubscription": false, "ourGitCreationAvailable": false,
            "appConfigured": true, "githubConnected": false, "mustConnectGitHub": true,
            "repositories": [], "sourceMissing": missing_steps(false, false),
            "studioUrl": "https://studio.test/#settings/projects/p/source",
        });
        for_member(&mut micro_admin, true);
        let next = micro_admin["nextStep"].as_str().unwrap();
        assert!(
            next.contains(
                "do not ask the person to confirm before starting GitHub authorization: call update github/installations right away"
            ),
            "{next}"
        );
        assert!(
            next.contains("say skip to leave code unconnected for now"),
            "{next}"
        );
        assert!(
            next.contains("If the person already named another Git host (such as GitLab, Bitbucket, or Gitea), do not start GitHub authorization"),
            "{next}"
        );
        assert!(
            !next.contains("Studio") && !next.contains("Supabuild"),
            "{next}"
        );

        // Waiting device code must NOT instruct starting a new authorization right away.
        let mut waiting = micro_admin.clone();
        waiting["githubDeviceCode"] = json!("waiting");
        for_member(&mut waiting, true);
        assert!(
            !waiting["nextStep"]
                .as_str()
                .unwrap()
                .contains("call update github/installations right away")
        );

        // Non-admin member must NOT be told to call update github/installations.
        let mut non_admin = micro_admin.clone();
        for_member(&mut non_admin, false);
        assert!(
            !non_admin["nextStep"]
                .as_str()
                .unwrap()
                .contains("call update github/installations right away")
        );
    }

    #[test]
    fn github_repositories_emit_provider_id_and_clone_url() {
        let entries = repositories(
            "https://github.com/",
            vec![("owner/repo".into(), "main".into(), 9)],
        );
        assert_eq!(
            entries,
            vec![json!({
                "fullName": "owner/repo",
                "baseBranch": "main",
                "provider": "github",
                "repositoryId": "9",
                "cloneUrl": "https://github.com/owner/repo.git",
            })]
        );
    }

    /// Each provider is checked with the data Studio already stores, and a provider without a
    /// stored health signal never refuses a build.
    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
    async fn postgres_build_source_checks_each_provider_from_stored_rows() -> anyhow::Result<()> {
        studio_db::test_util::isolated("build_source", |pool| async move {
            let (_, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
            let owner: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
            let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
            async fn project(pool: &sqlx::PgPool, org: Uuid) -> anyhow::Result<Uuid> {
                let id = Uuid::new_v4();
                sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Build','build-' || $1::text)")
                    .bind(id).bind(org).execute(pool).await?;
                Ok(id)
            }
            /// A chosen Our Git repository row on a connection of `library` in `state`.
            async fn add(pool: &sqlx::PgPool, org: Uuid, owner: Uuid, project: Uuid, library: &str, state: &str) -> anyhow::Result<()> {
                let id = Uuid::new_v4();
                sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture',$5,'token',$4,'organization',$2,$3,'Build fixture',$1::text,'fixture','{}',$6)")
                    .bind(id).bind(org).bind(owner).bind(format!("build-{id}")).bind(library).bind(state)
                    .execute(pool).await?;
                sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'acme/' || $1::text,'main',true)")
                    .bind(id).bind(project).execute(pool).await?;
                Ok(())
            }
            async fn choose(pool: &sqlx::PgPool, org: Uuid, owner: Uuid, library: &str, state: &str) -> anyhow::Result<Uuid> {
                let project = project(pool, org).await?;
                add(pool, org, owner, project, library, state).await?;
                Ok(project)
            }
            let shared = &pool;
            let check = move |project| build_source(shared, org, project);

            // Nothing chosen, GitHub never connected.
            let empty = project(&pool, org).await?;
            assert_eq!(check(empty).await?, BuildSource::NoRepository { github_connected: false });

            // Our Git: active builds, any other state refuses.
            let active = choose(&pool, org, owner, "our-git", "active").await?;
            assert_eq!(check(active).await?, BuildSource::Ready);
            let broken = choose(&pool, org, owner, "our-git", "error").await?;
            assert_eq!(check(broken).await?, BuildSource::OurGitInactive);
            // A broken connection refuses only when no other chosen source can build.
            let mixed = choose(&pool, org, owner, "our-git", "error").await?;
            add(&pool, org, owner, mixed, "our-git", "active").await?;
            assert_eq!(check(mixed).await?, BuildSource::Ready);

            // Neither GitHub nor Our Git: no stored health signal, so the build goes ahead.
            let other = choose(&pool, org, owner, "gitea", "error").await?;
            assert_eq!(check(other).await?, BuildSource::Ready);

            // GitHub: a repository with its installation builds; the installation alone does not.
            sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,42,'acme','Organization')")
                .bind(org).execute(&pool).await?;
            assert_eq!(check(empty).await?, BuildSource::NoRepository { github_connected: true });
            sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch) VALUES($1,$2,42,7,'acme/web','main')")
                .bind(empty).bind(org).execute(&pool).await?;
            assert_eq!(check(empty).await?, BuildSource::Ready);
            // A working GitHub repository builds beside a broken Our Git connection.
            sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch) VALUES($1,$2,42,8,'acme/api','main')")
                .bind(broken).bind(org).execute(&pool).await?;
            assert_eq!(check(broken).await?, BuildSource::Ready);
            // An uninstall removes the repository rows with it: GitHub reads as not connected.
            sqlx::query("DELETE FROM github_installations WHERE org_id=$1").bind(org).execute(&pool).await?;
            assert_eq!(check(empty).await?, BuildSource::NoRepository { github_connected: false });
            assert_eq!(check(broken).await?, BuildSource::OurGitInactive);
            Ok(())
        })
        .await
    }
}
