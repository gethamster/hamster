//! The project's Variables and secrets page as settings rows: one entry per saved variable or
//! secret, keyed by the row's own id and carrying its revision. A plain variable's form is its
//! value and consumers; a secret shows presence only, and a person replaces its value on the page.
use super::*;
use crate::variables::agent;
// The parent module names the sqlx trait `Row`; the contract's row type is `SettingsRow` here.
use sqlx::Row;
use std::collections::BTreeMap;
use studio_identity::settings::{
    Authority, Availability, Caller, Definition, Entries, Field, Form, InputValue,
    Row as SettingsRow, Rows, SafeValue, Scope, Target, ValueKind,
};

const CONSUMERS: &[&str] = &["delivery", "build", "publication", "deployment"];

/// A plain variable's form: its value, and the consumers that read it.
const VARIABLE: ValueKind = ValueKind::Fields {
    fields: &[
        Field {
            name: "value",
            kind: ValueKind::TextBytes {
                max_bytes: MAX_VARIABLE_BYTES,
            },
        },
        Field {
            name: "consumers",
            kind: ValueKind::Choices {
                options: CONSUMERS,
                min: 0,
                max: CONSUMERS.len(),
            },
        },
    ],
};

pub(crate) const VARIABLES: Definition = Definition {
    key: "variables",
    scope: Scope::Project,
    page: "variables",
    label: "Variables and secrets",
    search_words: &[
        "variable",
        "variables",
        "secret",
        "secrets",
        "environment",
        "env",
        "variables and secrets",
        "project variable",
        "environment variable",
        "project secret",
    ],
    entries: Entries::Rows(Rows {
        read: |state, caller, id| Box::pin(async move { read_row(state, caller, id).await }),
        list: |state, caller| Box::pin(async move { list_rows(state, caller).await }),
        // The owner reads the saved row back after the write commits, so the receipt is the
        // committed row with its new revision.
        change: |state, caller, id, revision, form| {
            Box::pin(async move { change_row(state, caller, id, revision, form).await })
        },
        end: Some(|state, caller, id, revision| {
            Box::pin(async move { end_row(state, caller, id, revision).await })
        }),
        opens: |state, caller| Box::pin(async move { opens(state, caller).await }),
        empty: "No variables or secrets are saved yet. Add a plain variable with create variables; adding a secret stays with the person on the page.",
    }),
};

/// Every row this caller may see. A caller who cannot manage the organization sees none, so a
/// key read of this page answers the same not-found an unknown key does.
pub(super) async fn list_rows(state: &AppState, caller: Caller<'_>) -> AppResult<Vec<SettingsRow>> {
    let (org, project) = match page_of(state, caller).await {
        Ok(page) => page,
        Err(AppError::NotFound) => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    if !may_manage(state, caller, org, project).await? {
        return Ok(Vec::new());
    }
    Ok(rows_on(&state.pool, project)
        .await?
        .iter()
        .map(|row| row_of(state, project, row))
        .collect())
}

async fn opens(state: &AppState, caller: Caller<'_>) -> AppResult<bool> {
    match page_of(state, caller).await {
        Ok((org, project)) => may_manage(state, caller, org, project).await,
        Err(AppError::NotFound) => Ok(false),
        Err(error) => Err(error),
    }
}

async fn read_row(
    state: &AppState,
    caller: Caller<'_>,
    id: &str,
) -> AppResult<Option<SettingsRow>> {
    let Ok(id) = Uuid::parse_str(id) else {
        return Ok(None);
    };
    let (org, project) = match page_of(state, caller).await {
        Ok(page) => page,
        Err(AppError::NotFound) => return Ok(None),
        Err(error) => return Err(error),
    };
    if !may_manage(state, caller, org, project).await? {
        return Ok(None);
    }
    Ok(row_on(state, project, id)
        .await?
        .map(|row| row_of(state, project, &row)))
}

/// Changes one row's form at `revision` through the write the page uses, then reads the row back
/// so the caller gets what was committed, including its new revision.
pub(super) async fn change_row(
    state: &AppState,
    caller: Caller<'_>,
    id: &str,
    revision: i64,
    form: Form,
) -> AppResult<SettingsRow> {
    let (org, project) = page_of(state, caller).await?;
    let id = Uuid::parse_str(id).map_err(|_| AppError::NotFound)?;
    let value = match form.get("value") {
        Some(InputValue::Text(value)) => value.as_str(),
        _ => {
            return Err(AppError::Invalid(
                "Enter the variable's value as text.".into(),
            ));
        }
    };
    let consumers = match form.get("consumers") {
        Some(InputValue::Many(names)) => Some(names.as_slice()),
        _ => None,
    };
    let saved = agent::update(
        state,
        caller.actor(),
        org,
        project,
        (id, revision),
        value,
        consumers,
        grant(caller),
    )
    .await?;
    let consumers =
        serde_json::from_value(saved["consumers"].clone()).map_err(anyhow::Error::from)?;
    let revision = saved["revision"]
        .as_i64()
        .ok_or_else(|| anyhow::anyhow!("saved variable has no revision"))?;
    let row = SettingsRow {
        id: id.to_string(),
        label: row_label(
            saved["name"].as_str().unwrap_or_default(),
            saved["environment"].as_str().unwrap_or_default(),
        ),
        kind: VARIABLE,
        revision,
        can_remove: true,
        availability: variable_value(
            saved["value"].as_str().unwrap_or_default().to_owned(),
            consumers,
        ),
    };
    Ok(row)
}

/// Ends one row at `revision`: a variable through its own delete, a secret through the revoke and
/// delete the page uses.
pub(super) async fn end_row(
    state: &AppState,
    caller: Caller<'_>,
    id: &str,
    revision: i64,
) -> AppResult<()> {
    let (org, project) = page_of(state, caller).await?;
    let id = Uuid::parse_str(id).map_err(|_| AppError::NotFound)?;
    authorize(state, caller.actor(), org, project).await?;
    let kind: Option<String> =
        sqlx::query_scalar("SELECT kind FROM project_variables WHERE id=$1 AND project_id=$2")
            .bind(id)
            .bind(project)
            .fetch_optional(&state.pool)
            .await?;
    match kind.as_deref() {
        Some("secret") => {
            secrets::remove_in(
                state,
                caller.actor(),
                org,
                project,
                id,
                revision,
                grant(caller),
            )
            .await
        }
        Some(_) => {
            remove_in(
                state,
                caller.actor(),
                org,
                project,
                id,
                revision,
                grant(caller),
            )
            .await
        }
        None => Err(AppError::Conflict(
            "The variable changed or no longer exists; reload it.".into(),
        )),
    }
}

/// The project's rows in the order the page shows them, read by the page's own list too.
pub(super) async fn rows_on<'e, E: sqlx::PgExecutor<'e>>(
    executor: E,
    project: Uuid,
) -> AppResult<Vec<PgRow>> {
    Ok(sqlx::query(
        "SELECT id,name,environment,kind,value,consumers,revision FROM project_variables \
         WHERE project_id=$1 ORDER BY environment,name",
    )
    .bind(project)
    .fetch_all(executor)
    .await?)
}

pub(super) async fn row_on(state: &AppState, project: Uuid, id: Uuid) -> AppResult<Option<PgRow>> {
    Ok(sqlx::query(
        "SELECT id,name,environment,kind,value,consumers,revision FROM project_variables \
         WHERE id=$1 AND project_id=$2",
    )
    .bind(id)
    .bind(project)
    .fetch_optional(&state.pool)
    .await?)
}

async fn page_of(state: &AppState, caller: Caller<'_>) -> AppResult<(Uuid, Uuid)> {
    let Target::Project(project) = caller.target else {
        return Err(AppError::NotFound);
    };
    let org: Option<Uuid> = sqlx::query_scalar("SELECT org_id FROM projects WHERE id=$1")
        .bind(project)
        .fetch_optional(&state.pool)
        .await?;
    org.map(|org| (org, project)).ok_or(AppError::NotFound)
}

async fn may_manage(
    state: &AppState,
    caller: Caller<'_>,
    org: Uuid,
    project: Uuid,
) -> AppResult<bool> {
    match authorize(state, caller.actor(), org, project).await {
        Ok(()) => Ok(true),
        Err(AppError::Forbidden | AppError::NotFound) => Ok(false),
        Err(error) => Err(error),
    }
}

fn row_of(state: &AppState, project: Uuid, row: &PgRow) -> SettingsRow {
    let name: String = row.get("name");
    let environment: String = row.get("environment");
    let secret = row.get::<String, _>("kind") == "secret";
    SettingsRow {
        id: row.get::<Uuid, _>("id").to_string(),
        label: row_label(&name, &environment),
        kind: if secret { ValueKind::Secret } else { VARIABLE },
        revision: row.get("revision"),
        can_remove: !secret || secret_store::available(),
        availability: if secret {
            Availability::NeedsPerson {
                value: SafeValue::SecretPresence { present: true },
                reason: "A secret's value is replaced in Studio.",
                url: crate::system_mcp::links::ProjectSettingsPage::Variables
                    .url(state.config.origin(), project),
            }
        } else {
            variable_value(
                row.get::<Option<String>, _>("value").unwrap_or_default(),
                row.get("consumers"),
            )
        },
    }
}

fn grant(caller: Caller<'_>) -> Option<WriteGrant<'_>> {
    match caller.authority {
        Authority::Agent(grant) => Some(WriteGrant::Settings(grant)),
        Authority::Browser(_) => None,
    }
}

fn row_label(name: &str, environment: &str) -> String {
    if environment.is_empty() {
        name.to_owned()
    } else {
        format!("{name} ({environment})")
    }
}

fn variable_value(value: String, consumers: Vec<String>) -> Availability {
    Availability::Changeable {
        value: SafeValue::Fields(BTreeMap::from([
            ("value", SafeValue::Text(value)),
            ("consumers", SafeValue::Many(consumers)),
        ])),
    }
}
