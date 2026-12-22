//! What a member's agent does with Our Git through the System MCP: create a repository and
//! connect or remove an export. Each call runs the operation the browser admin API runs,
//! under the member's own `manage_org`. The person enters an export's access token in
//! Supabuild, or their agent passes it once to `export_save`; `export::save_in` stores it.
use super::{
    create::{self, Creation},
    export::{self, Kind},
    readiness,
    selection::{self, Selection},
};
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
    variables::secret_store,
};
use serde_json::{Value, json};
use uuid::Uuid;

fn user(actor: Uuid) -> CurrentUser {
    CurrentUser {
        user_id: actor,
        session_id: Uuid::nil(),
    }
}

async fn require_admin(state: &AppState, actor: Uuid, org: Uuid) -> AppResult<()> {
    state.authz.check(actor, org, org, "manage_org").await
}

/// Whether this installation can create a repository in Our Git.
pub(crate) fn creation_available() -> bool {
    create::available()
}

/// Create a repository in Our Git with a first commit, enroll it and select it for the
/// project: what the Source settings "Create repository" flow does. `operation` names the
/// creation, so a retry with the same key applies once.
pub(crate) async fn create_repository(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    operation: Uuid,
    name: &str,
    branch: Option<&str>,
) -> AppResult<Value> {
    state.authz.check(actor, org, project, "git_merge").await?;
    if !create::available() {
        return Err(AppError::NotConfigured(
            concat!(
                "Our Git is not available on this installation, so ",
                studio_core::product_name!(),
                " cannot create a repository there. Ask an installation administrator to set it up."
            )
            .into(),
        ));
    }
    // Selecting an Our Git repository would switch a GitHub project off its repositories.
    let uses_github: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM project_repositories WHERE project_id=$1 AND org_id=$2)
         AND NOT EXISTS(SELECT 1 FROM our_git_repositories WHERE project_id=$1 AND selected)",
    )
    .bind(project)
    .bind(org)
    .fetch_one(&state.pool)
    .await?;
    if uses_github {
        return Err(AppError::Conflict(
            concat!(
                "This project uses GitHub. Switching it to Our Git is done in ",
                studio_core::product_name!(),
                " Settings, not here."
            )
            .into(),
        ));
    }
    let user = user(actor);
    let mut creation = Creation::named(operation, name);
    if let Some(branch) = branch.map(str::trim).filter(|branch| !branch.is_empty()) {
        if !super::config::valid_branch(branch) {
            return Err(AppError::Invalid(
                "Use a base branch of up to 255 letters, numbers, and . - _ /, or leave it unset for main.".into(),
            ));
        }
        creation = creation.on_branch(branch);
    }
    let created = create::create_in(state, user, org, project, creation)
        .await?
        .0;
    let id: Uuid = serde_json::from_value(created["repositoryId"].clone())
        .map_err(|_| AppError::Internal(anyhow::anyhow!("created repository has no id")))?;
    let _selected = selection::select_in(state, user, org, project, Selection::add(id)).await?;
    Ok(json!({
        "repository": created["fullName"],
        "repositoryId": id,
        "baseBranch": created["defaultBranch"],
        "provider": "our_git",
        "sourceReady": true,
    }))
}

/// The project's selected, active Our Git repository. The calls here name none, so they are
/// refused while the project has more than one.
async fn selected_repository(
    state: &AppState,
    org: Uuid,
    project: Uuid,
) -> AppResult<Option<Uuid>> {
    let selected: Vec<Uuid> = sqlx::query_scalar(
        "SELECT r.id FROM our_git_repositories r JOIN provider_connections c ON c.id=r.id
         JOIN projects p ON p.id=r.project_id
         WHERE r.project_id=$1 AND p.org_id=$2 AND p.archived_at IS NULL AND r.selected
           AND c.library_id='our-git' AND c.state='active' LIMIT 2",
    )
    .bind(project)
    .bind(org)
    .fetch_all(&state.pool)
    .await?;
    if selected.len() > 1 {
        return Err(AppError::ConflictWithRecovery {
            message: "This project has more than one repository, and this path can't say which."
                .into(),
            recovery: format!(
                "Read settings/project/source and use the changes it lists, or send the person to {}.",
                readiness::settings_url(state.config.origin(), project)
            ),
        });
    }
    Ok(selected.first().copied())
}

/// `{origin}/#settings/projects/<id>/source?export=<kind>&remote=<address>`: the Source
/// settings page with the export form filled in. The person adds the access token there.
pub(crate) fn connect_url(origin: &str, project: Uuid, kind: &str, remote: &str) -> String {
    let remote: String = url::form_urlencoded::byte_serialize(remote.as_bytes()).collect();
    format!(
        "{}?export={kind}&remote={remote}",
        readiness::settings_url(origin, project)
    )
}

/// Check the export address and host kind, as `export::save_in` does but without an access
/// token and without contacting the other host. Stores nothing.
pub(crate) async fn export_connect(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    kind: &str,
    remote: &str,
) -> AppResult<Value> {
    require_admin(state, actor, org).await?;
    let kind = Kind::parse(kind).ok_or_else(|| {
        AppError::Invalid("Use one of these hosts: github, gitlab, bitbucket, gitea.".into())
    })?;
    let development = export::development(state);
    let address = export::parse_remote(remote, development)?;
    export::public_host(&address, development)?;
    if selected_repository(state, org, project).await?.is_none() {
        return Err(AppError::NotConfigured(
            "This project has no Our Git repository. Create one first, then connect the export."
                .into(),
        ));
    }
    if !secret_store::available() {
        return Err(AppError::NotConfigured(
            "This installation has no credential storage, so it cannot keep an access token for another Git host.".into(),
        ));
    }
    let kind = kind.name();
    Ok(json!({
        "state": "waiting_for_token",
        "kind": kind,
        "remote": address.as_str(),
        "host": address.host_str().unwrap_or_default(),
        "connectUrl": connect_url(state.config.origin(), project, kind, address.as_str()),
    }))
}

/// Connect the selected repository's export with an access token the person gave their
/// agent: what the Source settings form does on save. A token for the address already
/// connected replaces the stored one. Another address is refused, so one call cannot move
/// the team's export without the removal step.
pub(crate) async fn export_save(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    kind: &str,
    remote: &str,
    token: &str,
) -> AppResult<Value> {
    require_admin(state, actor, org).await?;
    let kind = Kind::parse(kind).ok_or_else(|| {
        AppError::Invalid("Use one of these hosts: github, gitlab, bitbucket, gitea.".into())
    })?;
    export::access_token(token)?;
    let development = export::development(state);
    let address = export::parse_remote(remote, development)?;
    export::public_host(&address, development)?;
    let Some(repository) = selected_repository(state, org, project).await? else {
        return Err(AppError::NotConfigured(
            "This project has no Our Git repository. Create one first, then connect the export."
                .into(),
        ));
    };
    let connected: Option<String> =
        sqlx::query_scalar("SELECT remote FROM source_export_targets WHERE repository_id=$1")
            .bind(repository)
            .fetch_optional(&state.pool)
            .await?;
    if let Some(connected) = connected.filter(|connected| connected != address.as_str()) {
        return Err(AppError::Conflict(format!(
            "This repository already has an export to {connected}. Remove it first with update source/export/removal, then connect the new address."
        )));
    }
    let mut saved = export::save_in(
        state,
        user(actor),
        org,
        project,
        repository,
        kind,
        address.as_str(),
        token,
        None,
    )
    .await?;
    saved["host"] = json!(address.host_str().unwrap_or_default());
    Ok(saved)
}

/// Set the selected repository's export sync mode to `mirror_only`. `two_way` brings in commits
/// nobody reviewed here, so the person turns it on.
pub(crate) async fn export_mode(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    mode: &str,
) -> AppResult<Value> {
    require_admin(state, actor, org).await?;
    let mode = export::SyncMode::parse(mode)
        .ok_or_else(|| AppError::Invalid("Use mirror_only.".into()))?;
    if mode == export::SyncMode::TwoWay {
        return Err(AppError::Invalid(format!(
            "Merges on the other host skip review here with two_way, so the person turns it on at {}.",
            readiness::settings_url(state.config.origin(), project)
        )));
    }
    let Some(repository) = selected_repository(state, org, project).await? else {
        return Err(AppError::NotConfigured(
            "This project has no Our Git repository. Create one first, then connect the export."
                .into(),
        ));
    };
    let already: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM source_export_targets WHERE repository_id=$1 AND sync_mode='mirror_only')",
    )
    .bind(repository)
    .fetch_one(&state.pool)
    .await?;
    if already {
        return Err(AppError::Conflict(
            "This export is already mirror_only.".into(),
        ));
    }
    export::set_mode_in(state, user(actor), org, project, repository, mode).await
}

/// Import commits from the selected repository's remote host into Our Git without force.
pub(crate) async fn export_import(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
) -> AppResult<Value> {
    let Some(repository) = selected_repository(state, org, project).await? else {
        return Err(AppError::NotConfigured(
            "This project has no Our Git repository.".into(),
        ));
    };
    state.authz.check(actor, org, project, "git_merge").await?;
    let rewritten: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM source_export_targets WHERE repository_id=$1 AND reason='remote_rewritten')",
    )
    .bind(repository)
    .fetch_one(&state.pool)
    .await?;
    if rewritten {
        return Err(AppError::Conflict(format!(
            "The other host's branch was rewritten, so importing also brings back commits removed there. The person can import them at {}.",
            readiness::settings_url(state.config.origin(), project)
        )));
    }
    super::export_import::import_in(state, user(actor), org, project, repository).await
}

/// Remove the selected repository's export target and revoke its token, as the Source
/// settings page does for that repository. Other repositories' exports are not changed.
/// Whether one was removed is in the result; the repository on the other host is not changed.
pub(crate) async fn export_remove(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
) -> AppResult<Value> {
    require_admin(state, actor, org).await?;
    let Some(repository) = selected_repository(state, org, project).await? else {
        return Ok(json!({"removed": false}));
    };
    let removed = match export::remove_in(state, user(actor), org, project, repository).await {
        Ok(()) => true,
        // It has no export, or a second call removed it first.
        Err(AppError::NotFound) => false,
        Err(error) => return Err(error),
    };
    Ok(json!({"removed": removed}))
}

/// The state of the project's export to `remote`, when it has one.
pub(crate) async fn export_state(
    pool: &sqlx::PgPool,
    project: Uuid,
    remote: &str,
) -> AppResult<Option<String>> {
    Ok(sqlx::query_scalar(
        "SELECT state FROM source_export_targets WHERE project_id=$1 AND remote=$2",
    )
    .bind(project)
    .bind(remote)
    .fetch_optional(pool)
    .await?)
}

/// Whether the export has finished its first push, or has failed or diverged. A `pending`
/// export is still being pushed.
pub(crate) fn export_settled(state: &str) -> bool {
    matches!(state, "current" | "failed" | "diverged")
}

/// An address as the stored export holds it, so two spellings of one address compare equal.
pub(crate) fn normal_remote(remote: &str) -> String {
    url::Url::parse(remote).map_or_else(|_| remote.to_owned(), |url| url.as_str().to_owned())
}

/// Whether to offer a copy on another Git host after a submission: the change is in an Our
/// Git repository of this project that has no export target, and this installation can keep
/// an access token.
pub(crate) async fn export_offer_due(
    pool: &sqlx::PgPool,
    project: Uuid,
    repository: &str,
) -> AppResult<bool> {
    let Ok(repository) = Uuid::parse_str(repository) else {
        return Ok(false);
    };
    if !secret_store::available() {
        return Ok(false);
    }
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM our_git_repositories WHERE id=$1 AND project_id=$2)
         AND NOT EXISTS(SELECT 1 FROM source_export_targets WHERE repository_id=$1)",
    )
    .bind(repository)
    .bind(project)
    .fetch_one(pool)
    .await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_connect_url_opens_the_export_form_for_the_address() {
        let project = Uuid::nil();
        assert_eq!(
            connect_url(
                "https://acme.example",
                project,
                "gitlab",
                "https://gitlab.com/team/app.git"
            ),
            format!(
                "https://acme.example/#settings/projects/{project}/source?export=gitlab&remote=https%3A%2F%2Fgitlab.com%2Fteam%2Fapp.git"
            )
        );
    }

    #[test]
    fn only_a_finished_push_settles_the_wait() {
        for state in ["current", "failed", "diverged"] {
            assert!(export_settled(state), "{state}");
        }
        assert!(!export_settled("pending"));
    }

    #[test]
    fn an_address_compares_as_the_stored_export_holds_it() {
        assert_eq!(
            normal_remote("https://GitLab.com/team/app.git"),
            "https://gitlab.com/team/app.git"
        );
        assert_eq!(normal_remote("not an address"), "not an address");
    }

    #[test]
    fn a_host_name_needs_a_domain_and_an_address_must_be_public() {
        let check = |remote: &str| {
            export::public_host(&export::parse_remote(remote, false).unwrap(), false)
        };
        assert!(check("https://gitlab.com/team/app.git").is_ok());
        assert!(check("https://8.8.8.8/team/app.git").is_ok());
        for remote in [
            "https://localhost/team/app.git",
            "https://intranet/team/app.git",
            "https://127.0.0.1/team/app.git",
            "https://10.0.0.5/team/app.git",
            "https://[::1]/team/app.git",
        ] {
            assert!(check(remote).is_err(), "{remote}");
        }
    }

    #[test]
    fn an_address_with_a_user_name_is_refused_with_the_step() {
        for remote in [
            "https://user@bitbucket.org/a/b.git",
            "https://user:secret@gitlab.com/a/b.git",
        ] {
            let Err(AppError::Invalid(message)) = export::parse_remote(remote, false) else {
                panic!("{remote} must be refused");
            };
            assert!(message.contains("Remove it"), "{message}");
            assert!(!message.contains("secret"), "{message}");
        }
    }
}
