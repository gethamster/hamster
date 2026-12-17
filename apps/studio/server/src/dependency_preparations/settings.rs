use super::project_overview;
use crate::{
    AppState,
    error::{AppError, AppResult},
    system_mcp::links::ProjectSettingsPage,
};
use serde_json::Value;
use studio_identity::settings::{
    Authority, Caller, Definition, Entries, Field, Resolution, SafeValue, Scope, Target, ValueKind,
    Visibility,
};

const TEXT: ValueKind = ValueKind::Text { max_chars: None };

const CACHE: ValueKind = ValueKind::Records {
    fields: &[
        Field {
            name: "repository",
            kind: TEXT,
        },
        Field {
            name: "workspace",
            kind: TEXT,
        },
        Field {
            name: "ecosystem",
            kind: TEXT,
        },
        Field {
            name: "platform",
            kind: TEXT,
        },
        Field {
            name: "state",
            kind: TEXT,
        },
    ],
};

pub(crate) const SETTING: Definition = Definition {
    key: "delivery/dependencies",
    scope: Scope::Project,
    page: "dependencies",
    label: "Delivery dependencies",
    search_words: &[
        "cache",
        "caches",
        "preparations",
        "packages",
        "dependency cache",
        "dependency caches",
        "preparation",
        "rebuild caches",
        "cache status",
    ],
    entries: Entries::One {
        kind: ValueKind::Fields {
            fields: &[
                Field {
                    name: "available",
                    kind: ValueKind::Boolean,
                },
                Field {
                    name: "caches",
                    kind: CACHE,
                },
            ],
        },
        visibility: Visibility::Hidden,
        resolve: |state, caller| Box::pin(read_setting(state, caller)),
        change: None,
    },
};

async fn read_setting(state: &AppState, caller: Caller<'_>) -> AppResult<Resolution> {
    let (Authority::Agent(grant), Target::Project(project)) = (caller.authority, caller.target)
    else {
        return Ok(Resolution::Refused);
    };
    if project != grant.project_id {
        return Ok(Resolution::Refused);
    }
    let overview = match project_overview(state, grant.actor_id, grant.org_id, project).await {
        Ok(overview) => overview,
        Err(AppError::Forbidden | AppError::NotFound) => return Ok(Resolution::Refused),
        Err(error) => return Err(error),
    };
    let caches = if overview.available {
        overview.preparations.iter().map(cache_record).collect()
    } else {
        Vec::new()
    };
    Ok(Resolution::NeedsPerson {
        value: SafeValue::Fields(
            [
                ("available", SafeValue::Boolean(overview.available)),
                ("caches", SafeValue::Records(caches)),
            ]
            .into(),
        ),
        reason: "Open Delivery → Dependencies in signed-in Studio to see preparation details or rebuild caches when available.",
        url: ProjectSettingsPage::Dependencies.url(state.config.origin(), project),
    })
}

fn cache_record(record: &Value) -> std::collections::BTreeMap<&'static str, SafeValue> {
    let safe = |key: &str| {
        record[key]
            .as_str()
            .map_or(SafeValue::Absent, |value| SafeValue::Text(value.to_owned()))
    };
    let status = &record["status"];
    let outcome = status["result"]["outcome"]["status"].as_str();
    let state = match outcome.or_else(|| status["build"]["state"].as_str()) {
        Some("failed") => "failed",
        _ if outcome == Some("succeeded") => "ready",
        _ if outcome == Some("unsupported") => "unsupported",
        _ => "preparing",
    };
    [
        (
            "repository",
            record["repository"]
                .as_str()
                .or_else(|| record["repositoryId"].as_str())
                .map_or(SafeValue::Absent, |value| SafeValue::Text(value.to_owned())),
        ),
        ("workspace", safe("workspace")),
        ("ecosystem", safe("ecosystem")),
        ("platform", safe("platform")),
        ("state", SafeValue::Text(state.into())),
    ]
    .into()
}
