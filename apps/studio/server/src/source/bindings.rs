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
            let selected: Vec<(i64, String, String)> = sqlx::query_as("SELECT p.repository_id,p.full_name,COALESCE(p.base_branch,p.default_branch) FROM project_repositories p JOIN resources r ON r.project_id=p.project_id WHERE r.id=$1 ORDER BY p.full_name")
                .bind(thread).fetch_all(&mut **tx).await?;
            let repositories = json!(
                selected
                    .into_iter()
                    .map(|(id, full_name, base_branch)| RepositoryBinding {
                        provider: Provider::Github,
                        repository_id: id.to_string(),
                        full_name,
                        base_branch,
                    })
                    .collect::<Vec<_>>()
            );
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
        })
    {
        return Err(AppError::Unavailable(
            "The retained source binding is invalid.".into(),
        ));
    }
    let author: Option<(i64, String)> =
        sqlx::query_as("SELECT github_user_id,login FROM member_github_accounts WHERE user_id=$1")
            .bind(actor)
            .fetch_optional(&mut **tx)
            .await?;
    Ok((json!(bindings), author.map_or(Value::Null, |(id, login)| {
        json!({"name": login, "email": format!("{id}+{login}@users.noreply.github.com")})
    })))
}
