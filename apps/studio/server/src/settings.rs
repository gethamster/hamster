use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::extract::{Path, State};
use axum::routing::get;
use axum::{
    Json, Router,
    http::{HeaderMap, header},
};
use serde::Serialize;
use studio_identity::settings::{Authority, Caller, Definition, Entry, Target};
use studio_identity::settings::{
    Availability, Entries, InputValue, Resolution, Row, SafeValue, ValueKind,
};
use uuid::Uuid;

mod pages;

pub(crate) use pages::{OWN_ACCESS, covers_organization};

pub(crate) const SEARCH: &str = "settings.search";
pub(crate) const READ: &str = "settings.read";
pub(crate) const UPDATE: &str = "settings.update";

/// A change answered with the page as needing the person's recent sign-in: nothing changed.
pub(crate) fn needs_sign_in(answer: &serde_json::Value) -> bool {
    answer["state"] == "needs_person" && answer["reason"] == pages::SIGN_IN
}
pub(crate) const OPERATIONS: &[&str] = &[SEARCH, READ, UPDATE];

/// Whether `setting` is `key` or a change or row under it.
fn names(key: &str, setting: &str) -> bool {
    setting
        .strip_prefix(key)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// `label` is what Activity shows. `setting` is the path as the agent sent it, which can hold
/// anything, so nothing publishes it.
pub(crate) fn audit_subject(
    scope: &str,
    setting: &str,
) -> serde_json::Map<String, serde_json::Value> {
    let label = pages::label(scope, setting).or_else(|| {
        definitions()
            .find(|row| row.scope.as_str() == scope && names(row.key, setting))
            .map(|row| row.label)
    });
    serde_json::Map::from_iter([
        ("scope".into(), serde_json::json!(scope)),
        ("setting".into(), serde_json::json!(setting)),
        ("label".into(), serde_json::json!(label)),
    ])
}

pub(crate) fn definitions() -> impl Iterator<Item = &'static Definition> {
    crate::auth::identity_admin::SETTINGS
        .iter()
        .chain(crate::web_research::settings::definitions())
        .chain([&crate::variables::rows::VARIABLES])
}

fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
}

fn alias_score(phrase: &str, query: &[String]) -> usize {
    let phrase: Vec<_> = words(phrase).collect();
    if phrase.is_empty() || !query.windows(phrase.len()).any(|window| window == phrase) {
        return 0;
    }
    phrase.len()
}

fn score(label: &str, search_words: &[&str], query: &[String]) -> usize {
    let label = words(label).filter(|word| query.contains(word)).count();
    let alias = search_words
        .iter()
        .map(|phrase| alias_score(phrase, query))
        .max()
        .unwrap_or_default();
    label.max(alias)
}

pub async fn search(
    state: &AppState,
    caller: Caller<'_>,
    query: &str,
) -> AppResult<Vec<serde_json::Value>> {
    caller.recheck(state).await?;
    let words: Vec<_> = words(query).collect();
    // No words lists every page in the scope the person can open.
    let every = words.is_empty();
    let mut matches = Vec::new();
    for definition in definitions() {
        if definition.scope != caller.target.scope() {
            continue;
        }
        let score = score(definition.label, definition.search_words, &words);
        match &definition.entries {
            Entries::One { .. } if score > 0 || every => {
                if let Some(entry) = definition.entry(state, caller).await? {
                    matches.push((score, serde_json::json!(entry)));
                }
            }
            Entries::One { .. } => {}
            Entries::Rows(rows) => {
                let listed = (rows.list)(state, caller).await?;
                if listed.is_empty() && (score > 0 || every) && (rows.opens)(state, caller).await? {
                    matches.push((score, empty_rows(state, caller, definition)));
                }
                for row in listed {
                    let rank = score
                        + self::words(&row.label)
                            .filter(|word| words.contains(word))
                            .count();
                    if rank > 0 || every {
                        matches.push((rank, serde_json::json!(row_entry(definition, row)?)));
                    }
                }
            }
        }
    }
    for page in pages::PAGES {
        let score = score(page.label, page.search_words, &words);
        if page.scope != caller.target.scope() || (score == 0 && !every) {
            continue;
        }
        if let Some(entry) = pages::found(state, caller, page).await? {
            matches.push((score, entry));
        }
    }
    matches.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    Ok(matches.into_iter().map(|(_, entry)| entry).collect())
}

pub async fn read(state: &AppState, caller: Caller<'_>, key: &str) -> AppResult<serde_json::Value> {
    caller.recheck(state).await?;
    if let Some(page) = pages::find(caller, key) {
        return pages::read(state, caller, page).await;
    }
    if let Some(definition) = definitions().find(|definition| {
        definition.scope == caller.target.scope()
            && definition.key == key
            && matches!(definition.entries, Entries::Rows(_))
    }) {
        return rows_page(state, caller, definition).await;
    }
    let (definition, row) = definition(caller, key)?;
    let entry = match (&definition.entries, row) {
        (Entries::Rows(rows), Some(id)) => {
            let row = (rows.read)(state, caller, id)
                .await?
                .ok_or(AppError::NotFound)?;
            row_entry(definition, row)?
        }
        _ => definition
            .entry(state, caller)
            .await?
            .ok_or(AppError::NotFound)?,
    };
    Ok(serde_json::json!(entry))
}

pub async fn update(
    state: &AppState,
    caller: Caller<'_>,
    key: &str,
    value: Option<&str>,
    expected: Option<&str>,
) -> AppResult<serde_json::Value> {
    caller.recheck(state).await?;
    if let Some(changed) = pages::update(state, caller, key, value, expected).await {
        return changed;
    }
    let (setting, removal) = key
        .strip_suffix("/removal")
        .map_or((key, false), |key| (key, true));
    let (definition, row) = definition(caller, setting)?;
    let entry = match (&definition.entries, row) {
        (Entries::Rows(rows), Some(id)) => {
            let revision = expected
                .and_then(|value| value.parse::<i64>().ok())
                .filter(|value| *value > 0)
                .ok_or_else(|| AppError::Invalid("Use the row revision you last read.".into()))?;
            if removal {
                if value.is_some() {
                    return Err(AppError::Invalid(
                        "Provide only expectedValue when removing a row.".into(),
                    ));
                }
                (rows.end.ok_or(AppError::Forbidden)?)(state, caller, id, revision).await?;
                return Ok(serde_json::json!({"removed":true}));
            }
            let row = (rows.read)(state, caller, id)
                .await?
                .ok_or(AppError::NotFound)?;
            if !matches!(row.availability, Availability::Changeable { .. }) {
                return Err(AppError::Forbidden);
            }
            let value = value
                .map(serde_json::from_str)
                .transpose()
                .map_err(|_| AppError::Invalid("Provide the whole row form as JSON.".into()))?;
            let form = form(row.kind, value)?;
            row_entry(
                definition,
                (rows.change)(state, caller, id, revision, form).await?,
            )?
        }
        (Entries::One { change, kind, .. }, None) if !removal => {
            let entry = definition
                .entry(state, caller)
                .await?
                .ok_or(AppError::NotFound)?;
            let change = change
                .filter(|_| {
                    matches!(entry.availability, Availability::Changeable { .. })
                        && !matches!(kind, ValueKind::Secret)
                })
                .ok_or(AppError::Forbidden)?;
            let value = value.ok_or_else(|| {
                AppError::Invalid("Provide the new setting value as the body.".into())
            })?;
            if value.chars().count() > 4096 {
                return Err(AppError::Invalid("The setting value is too long.".into()));
            }
            let expected = expected.ok_or_else(|| {
                AppError::Invalid("Provide expectedValue from the last read.".into())
            })?;
            let value = change(
                state,
                caller,
                InputValue::Text(value.to_owned()),
                InputValue::Text(expected.to_owned()),
            )
            .await?;
            definition
                .entry_for(Resolution::Changeable { value })?
                .ok_or(AppError::NotFound)?
        }
        _ => return Err(AppError::NotFound),
    };
    Ok(serde_json::json!(entry))
}

fn definition<'a>(
    caller: Caller<'_>,
    key: &'a str,
) -> AppResult<(&'static Definition, Option<&'a str>)> {
    definitions()
        .filter(|definition| definition.scope == caller.target.scope())
        .find_map(|definition| match &definition.entries {
            Entries::One { .. } if key == definition.key => Some((definition, None)),
            Entries::Rows(_) => key
                .strip_prefix(definition.key)
                .and_then(|tail| tail.strip_prefix('/'))
                .filter(|id| !id.is_empty() && !id.contains('/'))
                .map(|id| (definition, Some(id))),
            _ => None,
        })
        .ok_or(AppError::NotFound)
}

/// A rows page read by its own key: its rows as search lists them, or while it has none, the
/// entry search finds for it.
async fn rows_page(
    state: &AppState,
    caller: Caller<'_>,
    definition: &Definition,
) -> AppResult<serde_json::Value> {
    let Entries::Rows(rows) = &definition.entries else {
        return Err(AppError::NotFound);
    };
    let listed = (rows.list)(state, caller).await?;
    if listed.is_empty() {
        return if (rows.opens)(state, caller).await? {
            Ok(empty_rows(state, caller, definition))
        } else {
            Err(AppError::NotFound)
        };
    }
    let items = listed
        .into_iter()
        .map(|row| row_entry(definition, row).map(|entry| serde_json::json!(entry)))
        .collect::<AppResult<Vec<_>>>()?;
    Ok(serde_json::json!({
        "key": definition.key,
        "scope": definition.scope,
        "label": definition.label,
        "items": items,
    }))
}

/// A rows page with nothing saved yet, so search still finds it.
fn empty_rows(state: &AppState, caller: Caller<'_>, definition: &Definition) -> serde_json::Value {
    let origin = state.config.origin().trim_end_matches('/');
    let url = match caller.target {
        Target::Project(project) => {
            format!("{origin}/#settings/projects/{project}/{}", definition.page)
        }
        _ => crate::system_mcp::links::settings(origin, None),
    };
    let reason = match &definition.entries {
        Entries::Rows(rows) => rows.empty,
        _ => "",
    };
    serde_json::json!({
        "key": definition.key,
        "scope": definition.scope,
        "label": definition.label,
        "state": "needs_person",
        "reason": reason,
        "url": url,
    })
}

fn row_entry(definition: &Definition, row: Row) -> AppResult<Entry> {
    let value = match &row.availability {
        Availability::Readable { value }
        | Availability::Changeable { value }
        | Availability::NeedsPerson { value, .. } => value,
    };
    if matches!(row.kind, ValueKind::Secret) && !matches!(value, SafeValue::SecretPresence { .. }) {
        return Err(AppError::Internal(anyhow::anyhow!(
            "Secret setting returned something other than presence"
        )));
    }
    Ok(Entry {
        key: format!("{}/{}", definition.key, row.id).into(),
        scope: definition.scope,
        label: row.label.into(),
        valid_values: row.kind,
        revision: Some(row.revision),
        can_remove: Some(row.can_remove),
        availability: row.availability,
    })
}

fn form(kind: ValueKind, value: Option<InputValue>) -> AppResult<studio_identity::settings::Form> {
    let (ValueKind::Fields { fields }, Some(InputValue::Fields(mut values))) = (kind, value) else {
        return Err(AppError::Invalid("Provide the whole row form.".into()));
    };
    if fields.len() != values.len() {
        return Err(AppError::Invalid(
            "Provide exactly the fields in the row form.".into(),
        ));
    }
    fields
        .iter()
        .map(|field| {
            let value = values
                .remove(field.name)
                .ok_or_else(|| AppError::Invalid(format!("Provide {}.", field.name)))?;
            let valid = match (field.kind, &value) {
                (ValueKind::Text { max_chars }, InputValue::Text(s)) => {
                    !s.contains('\0') && max_chars.is_none_or(|max| s.chars().count() <= max)
                }
                (ValueKind::TextBytes { max_bytes }, InputValue::Text(s)) => {
                    !s.contains('\0') && s.len() <= max_bytes
                }
                (ValueKind::Choice { options }, InputValue::Text(s)) => {
                    options.contains(&s.as_str())
                }
                (ValueKind::Choices { options, min, max }, InputValue::Many(values)) => {
                    (min..=max).contains(&values.len())
                        && values.iter().all(|s| options.contains(&s.as_str()))
                        && values
                            .iter()
                            .collect::<std::collections::BTreeSet<_>>()
                            .len()
                            == values.len()
                }
                _ => false,
            };
            if !valid {
                return Err(AppError::Invalid(format!(
                    "Enter a valid value for {}.",
                    field.name
                )));
            }
            Ok((field.name, value))
        })
        .collect()
}

pub fn router() -> Router<AppState> {
    Router::new().route("/api/v1/settings/{scope}/{target}/{page}", get(page))
}

#[derive(Serialize)]
struct Page {
    entries: Vec<Entry>,
}

async fn page(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((scope, target, page)): Path<(String, String, String)>,
) -> AppResult<(HeaderMap, Json<Page>)> {
    let target = match (scope.as_str(), target.as_str()) {
        ("personal", "me") => Target::Personal,
        ("instance", "current") => Target::Instance,
        ("organization", id) => {
            Target::Organization(Uuid::parse_str(id).map_err(|_| AppError::NotFound)?)
        }
        ("project", id) => Target::Project(Uuid::parse_str(id).map_err(|_| AppError::NotFound)?),
        _ => return Err(AppError::NotFound),
    };
    let caller = Caller {
        authority: Authority::Browser(user),
        target,
    };
    let mut entries = Vec::new();
    for definition in definitions().filter(|definition| definition.page == page) {
        if definition.scope != target.scope() {
            continue;
        }
        match &definition.entries {
            Entries::One { .. } => {
                if let Some(entry) = definition.entry(&state, caller).await? {
                    entries.push(entry);
                }
            }
            Entries::Rows(rows) => {
                for row in (rows.list)(&state, caller).await? {
                    entries.push(row_entry(definition, row)?);
                }
            }
        }
    }
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    Ok((headers, Json(Page { entries })))
}

#[cfg(test)]
pub(crate) mod tests;
