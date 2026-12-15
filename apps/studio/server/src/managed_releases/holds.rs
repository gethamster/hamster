//! The project's thread holds, read by trusted release controllers (`studio-release-holds`).
//!
//! Only the Studio that owns the project's Releases scope answers, with that scope's
//! managed credential, as for build execution. Level 1 is
//! `contracts/v1/release-holds-read.schema.json`: the holds in force on that one Releases scope
//! (`thread_holds`), never another project's or tenant's.
use super::*;
use axum::http::{HeaderMap, header};

pub(super) async fn read(
    State(state): State<AppState>,
    Path((tenant, backend)): Path<(String, String)>,
    headers: HeaderMap,
) -> AppResult<impl axum::response::IntoResponse> {
    let scope = source_credentials::authorize_service(&state, &tenant, &backend, &headers).await?;
    let holds = super::thread_holds::in_force(&state, scope.org, &tenant, &backend).await?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(projection(&tenant, &backend, chrono::Utc::now(), holds)),
    ))
}

fn projection(
    tenant: &str,
    backend: &str,
    read_at: chrono::DateTime<chrono::Utc>,
    holds: Vec<Value>,
) -> Value {
    json!({
        "schema_version": 1,
        "tenant_id": tenant,
        "project_id": backend,
        "read_at": read_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "holds": holds,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_matches_the_level_one_contract() {
        let schema: Value = serde_json::from_str(include_str!(
            "../../../../../contracts/v1/release-holds-read.schema.json"
        ))
        .unwrap();
        let example: Value =
            serde_json::from_str(include_str!("../../../../../contracts/examples.json")).unwrap();
        let validator = jsonschema::options()
            .with_draft(jsonschema::Draft::Draft202012)
            .should_validate_formats(true)
            .build(&schema)
            .unwrap();
        let at = chrono::DateTime::parse_from_rfc3339("2026-12-07T08:03:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let empty = projection("tenant-1", "project-1", at, Vec::new());
        assert!(validator.is_valid(&empty), "{empty}");
        let holds = example["release-holds-read"]["holds"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(
            projection("tenant-1", "project-1", at, holds),
            example["release-holds-read"]
        );
    }
}
