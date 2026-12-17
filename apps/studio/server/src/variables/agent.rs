//! What a member's agent does with project variables through the System MCP. Each call runs
//! the code Settings > Variables and secrets runs, under the member's own `manage_org`. No
//! call takes or returns a secret value: a person adds or replaces a secret in Supabuild.
use super::*;

pub(crate) use super::Saved;

/// The project's variables, its secrets as metadata only, and its delivery settings.
pub(crate) async fn list(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
) -> AppResult<Value> {
    list_in(state, actor, org, project).await
}

/// Creates the plain variable `name` in `environment` as the row `id`. A retry with the
/// same `id` returns that row; another row with this name and environment is `Taken`.
/// Without `consumers`, delivery threads read it.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn create(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    id: Uuid,
    (name, environment): (&str, &str),
    value: &str,
    consumers: Option<&[String]>,
) -> AppResult<Saved> {
    let consumers = match consumers {
        Some(names) => parse(names)?,
        None => BTreeSet::from([Consumer::Delivery]),
    };
    let input = Input {
        name: name.into(),
        environment: environment.into(),
        value: value.into(),
        consumers,
        expected_revision: None,
    };
    save_in(state, actor, org, project, input, Mode::Create(id), None).await
}

/// Changes the value of the plain variable `id` at `revision`, and its consumers when given.
pub(crate) async fn update(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    (id, revision): (Uuid, i64),
    value: &str,
    consumers: Option<&[String]>,
    grant: Option<&crate::agent_access::Grant>,
) -> AppResult<Value> {
    authorize(state, actor, org, project).await?;
    let row = sqlx::query("SELECT name,environment,consumers FROM project_variables WHERE id=$1 AND project_id=$2 AND kind='variable'")
        .bind(id).bind(project).fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?;
    let consumers = match consumers {
        Some(names) => parse(names)?,
        None => parse(&row.get::<Vec<String>, _>("consumers"))?,
    };
    let input = Input {
        name: row.get("name"),
        environment: row.get("environment"),
        value: value.into(),
        consumers,
        expected_revision: Some(revision),
    };
    match save_in(state, actor, org, project, input, Mode::Update(id), grant).await? {
        Saved::Written(row) => Ok(row),
        Saved::Replayed(_) | Saved::Taken { .. } => Err(AppError::Internal(anyhow::anyhow!(
            "a variable update by id reported a create outcome"
        ))),
    }
}

/// Deletes the plain variable `id` at `revision`.
pub(crate) async fn remove(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    (id, revision): (Uuid, i64),
    grant: Option<&crate::agent_access::Grant>,
) -> AppResult<()> {
    remove_in(state, actor, org, project, id, revision, grant).await
}

/// Revokes and deletes the secret `id` at `revision`.
pub(crate) async fn remove_secret(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    (id, revision): (Uuid, i64),
    grant: Option<&crate::agent_access::Grant>,
) -> AppResult<()> {
    secrets::remove_in(state, actor, org, project, id, revision, grant).await
}

fn parse(names: &[String]) -> AppResult<BTreeSet<Consumer>> {
    names
        .iter()
        .map(|name| {
            serde_json::from_value(json!(name)).map_err(|_| {
                AppError::Invalid(format!(
                    "{name} is not a consumer. Use one of: delivery, build, publication, deployment."
                ))
            })
        })
        .collect()
}
