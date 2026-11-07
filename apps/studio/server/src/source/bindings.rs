//! One immutable repository selection per delivery thread; credentials stay live.
use super::{Provider, RepositoryBinding, config::valid_branch};
use crate::error::{AppError, AppResult};
use serde_json::{Value, json};
use uuid::Uuid;

async fn retained(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    thread: Uuid,
) -> AppResult<Option<Value>> {
    Ok(sqlx::query_scalar("SELECT b.repositories FROM thread_source_bindings b JOIN resources r ON r.id=b.thread_id AND r.project_id=b.project_id WHERE b.thread_id=$1 AND r.kind='thread'")
        .bind(thread).fetch_optional(&mut **tx).await?)
}

/// Capture the current project selection once. Retries, replacement sandboxes,
/// and later project edits keep this thread's original repository identities.
pub(crate) async fn thread_repositories(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    thread: Uuid,
    actor: Uuid,
) -> AppResult<(Value, Value)> {
    let repositories = match retained(tx, thread).await? {
        Some(value) => value,
        None => {
            let repositories = json!(selected(tx, thread).await?);
            sqlx::query("INSERT INTO thread_source_bindings(thread_id,project_id,repositories) SELECT id,project_id,$2 FROM resources WHERE id=$1 AND kind='thread' ON CONFLICT(thread_id) DO NOTHING")
                .bind(thread).bind(repositories).execute(&mut **tx).await?;
            // A concurrent activation may have won. Always return its committed
            // binding rather than the selection this caller attempted to insert.
            retained(tx, thread).await?.ok_or(AppError::NotFound)?
        }
    };
    let bindings: Vec<RepositoryBinding> = serde_json::from_value(repositories)
        .map_err(|_| AppError::Unavailable("The retained source binding is invalid.".into()))?;
    if bindings.len() > 10
        || (bindings
            .iter()
            .any(|binding| binding.provider == Provider::OurGit)
            && bindings.len() != 1)
        || bindings.iter().any(|binding| {
            binding.repository_id.is_empty()
                || binding.repository_id.len() > 256
                || binding.repository_id.chars().any(char::is_control)
                || binding.full_name.split('/').count() != 2
                || binding.full_name.split('/').any(str::is_empty)
                || !binding
                    .full_name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._/".contains(&b))
                || !valid_branch(&binding.base_branch)
                || !valid_remote(binding)
        })
    {
        return Err(AppError::Unavailable(
            "The retained source binding is invalid.".into(),
        ));
    }
    Ok((json!(bindings), git_author(tx, actor).await?))
}

/// Commits are authored as the member who started the thread, for every
/// provider. A linked GitHub account wins so commits mirrored from Our Git to
/// GitHub attribute to the same person; otherwise their Studio identity.
async fn git_author(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    actor: Uuid,
) -> AppResult<Value> {
    let github: Option<(i64, String)> =
        sqlx::query_as("SELECT github_user_id,login FROM member_github_accounts WHERE user_id=$1")
            .bind(actor)
            .fetch_optional(&mut **tx)
            .await?;
    if let Some((id, login)) = github {
        return Ok(
            json!({"name": login, "email": format!("{id}+{login}@users.noreply.github.com")}),
        );
    }
    let member: Option<(String, Option<String>)> =
        sqlx::query_as("SELECT name,email FROM users WHERE id=$1 AND active")
            .bind(actor)
            .fetch_optional(&mut **tx)
            .await?;
    Ok(match member {
        Some((name, Some(email))) if !name.trim().is_empty() && !email.is_empty() => {
            json!({"name": name.trim(), "email": email})
        }
        _ => Value::Null,
    })
}

#[derive(sqlx::FromRow)]
struct SelectedOurGit {
    id: Uuid,
    full_name: String,
    base_branch: String,
    public_config: Value,
    state: String,
    org_id: Option<Uuid>,
    tenant_id: String,
    library_id: String,
}

async fn selected(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    thread: Uuid,
) -> AppResult<Vec<RepositoryBinding>> {
    let project:Option<(Uuid,Uuid)>=sqlx::query_as("SELECT p.id,p.org_id FROM projects p JOIN resources r ON r.project_id=p.id WHERE r.id=$1 AND r.kind='thread' FOR SHARE OF p")
        .bind(thread).fetch_optional(&mut **tx).await?;
    let (project, org) = project.ok_or(AppError::NotFound)?;
    project_selection(tx, project, org).await
}

/// The repositories a project's environments use now: its selected Our Git
/// repository, else its linked GitHub repositories ordered by name.
pub(crate) async fn project_selection(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    project: Uuid,
    org: Uuid,
) -> AppResult<Vec<RepositoryBinding>> {
    let selected = sqlx::query_as::<_, SelectedOurGit>("SELECT s.id,s.full_name,s.base_branch,p.public_config,p.state,p.org_id,p.tenant_id,p.library_id FROM our_git_repositories s JOIN provider_connections p ON p.id=s.id WHERE s.project_id=$1 AND s.selected")
        .bind(project).fetch_optional(&mut **tx).await?;
    if let Some(selected) = selected {
        if selected.state != "active"
            || selected.org_id != Some(org)
            || selected.library_id != "our-git"
            || studio_core::env::var("STUDIO_SANDBOX_ACCESS_TENANT")
                .ok()
                .as_deref()
                != Some(selected.tenant_id.as_str())
        {
            return Err(AppError::Unavailable(
                "The selected Our Git connection is unavailable.".into(),
            ));
        }
        let remote = selected.public_config["remote"].as_str().ok_or_else(|| {
            AppError::Unavailable("The selected Our Git remote is invalid.".into())
        })?;
        return Ok(vec![RepositoryBinding {
            provider: Provider::OurGit,
            repository_id: selected.id.to_string(),
            full_name: selected.full_name,
            base_branch: selected.base_branch,
            remote: Some(remote.into()),
        }]);
    }
    let selected:Vec<(i64,String,String)>=sqlx::query_as("SELECT repository_id,full_name,COALESCE(base_branch,default_branch) FROM project_repositories WHERE project_id=$1 ORDER BY full_name")
        .bind(project).fetch_all(&mut **tx).await?;
    Ok(selected
        .into_iter()
        .map(|(id, full_name, base_branch)| RepositoryBinding {
            provider: Provider::Github,
            repository_id: id.to_string(),
            full_name,
            base_branch,
            remote: None,
        })
        .collect())
}

fn valid_remote(binding: &RepositoryBinding) -> bool {
    if binding.provider == Provider::Github {
        return binding.remote.is_none();
    }
    if Uuid::parse_str(&binding.repository_id).is_err() {
        return false;
    }
    let Some(remote) = binding.remote.as_ref() else {
        return false;
    };
    let Ok(url) = url::Url::parse(remote) else {
        return false;
    };
    remote.len() <= 2048
        && !remote.bytes().any(|byte| byte.is_ascii_whitespace())
        && matches!(url.scheme(), "https" | "http")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && url.path() == format!("/{}.git", binding.full_name)
}
