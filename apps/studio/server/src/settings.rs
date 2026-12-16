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
#[cfg(test)]
use studio_identity::settings::{Availability, InputValue, ValueKind};
use uuid::Uuid;

pub(crate) fn definitions() -> impl Iterator<Item = &'static Definition> {
    [crate::auth::identity_admin::SETTINGS]
        .into_iter()
        .flatten()
}

#[cfg(test)]
fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
}

#[cfg(test)]
fn alias_score(phrase: &str, query: &[String]) -> usize {
    let phrase: Vec<_> = words(phrase).collect();
    if phrase.is_empty() || !query.windows(phrase.len()).any(|window| window == phrase) {
        return 0;
    }
    phrase.len()
}

#[cfg(test)]
fn score(definition: &Definition, query: &[String]) -> usize {
    let label = words(definition.label)
        .filter(|word| query.contains(word))
        .count();
    let alias = definition
        .search_words
        .iter()
        .map(|phrase| alias_score(phrase, query))
        .max()
        .unwrap_or_default();
    label.max(alias)
}

#[cfg(test)]
pub async fn search(state: &AppState, caller: Caller<'_>, query: &str) -> AppResult<Vec<Entry>> {
    caller.recheck(state).await?;
    let words: Vec<_> = words(query).collect();
    let mut matches = Vec::new();
    for definition in definitions() {
        let score = score(definition, &words);
        if score == 0 {
            continue;
        }
        if let Some(entry) = definition.entry(state, caller).await? {
            matches.push((score, entry));
        }
    }
    matches.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    Ok(matches.into_iter().map(|(_, entry)| entry).collect())
}

#[cfg(test)]
pub async fn read(state: &AppState, caller: Caller<'_>, key: &str) -> AppResult<Entry> {
    caller.recheck(state).await?;
    definition(caller, key)?
        .entry(state, caller)
        .await?
        .ok_or(AppError::NotFound)
}

#[cfg(test)]
pub async fn update(
    state: &AppState,
    caller: Caller<'_>,
    key: &str,
    value: InputValue,
    expected: InputValue,
) -> AppResult<Entry> {
    caller.recheck(state).await?;
    let definition = definition(caller, key)?;
    let entry = definition
        .entry(state, caller)
        .await?
        .ok_or(AppError::NotFound)?;
    let change = definition
        .change
        .filter(|_| matches!(entry.availability, Availability::Changeable { .. }))
        .filter(|_| !matches!(definition.kind, ValueKind::Secret))
        .ok_or(AppError::Forbidden)?;
    change(state, caller, value, expected).await?;
    definition
        .entry(state, caller)
        .await?
        .ok_or(AppError::NotFound)
}

#[cfg(test)]
fn definition(caller: Caller<'_>, key: &str) -> AppResult<&'static Definition> {
    definitions()
        .find(|definition| definition.scope == caller.target.scope() && definition.key == key)
        .ok_or(AppError::NotFound)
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
        if let Some(entry) = definition.entry(&state, caller).await? {
            entries.push(entry);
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
mod tests;
