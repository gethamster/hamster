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
    let our_git: Vec<(String, String)> = sqlx::query_as(
        "SELECT s.full_name,s.base_branch FROM our_git_repositories s JOIN provider_connections p ON p.id=s.id
         WHERE s.project_id=$1 AND s.selected AND p.state='active' AND p.org_id=$2",
    )
    .bind(project)
    .bind(org)
    .fetch_all(pool)
    .await?;
    if !our_git.is_empty() {
        return Ok(json!({
            "ready": true,
            "provider": "our_git",
            "githubConnected": null,
            "repositories": repositories(our_git),
            "missing": [],
            "studioUrl": studio_url,
        }));
    }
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
    let missing = missing_steps(connected, !linked.is_empty());
    Ok(json!({
        "ready": missing.is_empty(),
        "provider": "github",
        "githubConnected": connected,
        "repositories": repositories(linked),
        "missing": missing,
        "studioUrl": studio_url,
    }))
}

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

fn steps(readiness: &Value) -> String {
    readiness["missing"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Adds `canConfigure` (the member is an organization admin) and `nextStep`, what to tell
/// them: an admin sets it up themselves, anyone else asks an admin.
pub(crate) fn for_member(readiness: &mut Value, admin: bool) {
    readiness["canConfigure"] = json!(admin);
    let url = readiness["studioUrl"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    readiness["nextStep"] = if readiness["ready"] == true {
        Value::Null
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
        json!(format!(
            "The person is an organization admin and can set this up now: {}.",
            how.join(", then ")
        ))
    } else {
        json!(format!(
            "Only an organization admin can set this up. Tell the person an admin has to do it in Studio at {url}: {}",
            steps(readiness)
        ))
    };
}

/// The refusal `team.delegate` gives while the project can't start delivery.
pub(crate) fn not_ready_message(readiness: &Value) -> String {
    format!(
        "This project can't start delivery yet. An organization admin has to set it up: {} GitHub is connected in Studio at {}; an admin can choose the repositories there or from their own agent through System MCP. Tell the person, and if they aren't an admin, that an admin has to do it; delegate again once it is done.",
        steps(readiness),
        readiness["studioUrl"].as_str().unwrap_or_default(),
    )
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
            "missing": missing_steps(true, false),
            "studioUrl": "https://studio.test/#settings/projects/p/source",
        }));
        assert!(message.contains("https://studio.test/#settings/projects/p/source"));
        assert!(message.contains("base branch"));
        let not_ready = json!({
            "ready": false, "githubConnected": false, "repositories": [],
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
        let mut ready = json!({"ready": true, "studioUrl": "u"});
        for_member(&mut ready, false);
        assert!(ready["nextStep"].is_null());
    }
}
