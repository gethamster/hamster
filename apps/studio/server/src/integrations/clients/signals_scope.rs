use crate::error::{AppError, AppResult};
use serde_json::Value;

pub(super) fn query<'a>(query: &[(&'a str, &'a str)]) -> AppResult<Vec<(&'a str, &'a str)>> {
    if query
        .iter()
        .any(|(key, value)| *key == "scope" && *value != "product")
    {
        return Err(AppError::Forbidden);
    }
    let mut scoped = query.to_vec();
    if !scoped.iter().any(|(key, _)| *key == "scope") {
        scoped.push(("scope", "product"));
    }
    Ok(scoped)
}

pub(crate) fn product_record(record: &Value, tenant: &str, project: &str) -> bool {
    record["scope"] == "product"
        && record.get("tenant_id").is_none_or(|value| value == tenant)
        && record
            .get("project_id")
            .is_none_or(|value| value == project)
}

fn finding_record(record: &Value, tenant: &str, project: &str) -> bool {
    record
        .get("scope")
        .is_some_and(|scope| scope.is_null() || scope == "product")
        && record["tenant_id"] == tenant
        && record["project_id"] == project
}

pub(super) fn response(
    mut data: Value,
    segments: &[&str],
    tenant: &str,
    project: &str,
) -> AppResult<Value> {
    match segments {
        ["v1", "findings"] => {
            if let Some(items) = data["items"].as_array_mut() {
                items.retain(|record| finding_record(record, tenant, project));
            }
        }
        ["v1", "findings", _] => {
            if !finding_record(&data, tenant, project) {
                return Err(AppError::NotFound);
            }
        }
        ["v1", "issues", _] => {
            if !product_record(&data["issue"], tenant, project) {
                return Err(AppError::NotFound);
            }
            for key in ["occurrences", "incidents", "investigations"] {
                if let Some(items) = data[key].as_array_mut() {
                    items.retain(|record| product_record(record, tenant, project));
                }
            }
        }
        ["v1", "incidents", _] | ["v1", "telemetry", "credentials", _] => {
            if !product_record(&data, tenant, project) {
                return Err(AppError::NotFound);
            }
        }
        [
            "v1",
            "telemetry",
            "sources" | "credentials" | "traces" | "errors",
        ]
        | [
            "v1",
            "issues" | "incidents" | "investigations" | "inference",
        ] => {
            if let Some(items) = data["items"].as_array_mut() {
                items.retain(|record| product_record(record, tenant, project));
            }
        }
        ["v1", "telemetry", "traces", _] => {
            if let Some(spans) = data["spans"].as_array_mut() {
                spans.retain(|record| product_record(record, tenant, project));
            }
        }
        _ => {}
    }
    Ok(data)
}

/// Stored evidence is reused only while it stays within the Product boundary.
pub(crate) fn contains_internal_scope(value: &Value) -> bool {
    match value {
        Value::Array(values) => values.iter().any(contains_internal_scope),
        Value::Object(fields) => fields.iter().any(|(key, value)| {
            (key == "scope" && value.as_str().is_some_and(|scope| scope != "product"))
                || contains_internal_scope(value)
        }),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn product_filters_refuse_internal_scope_and_preserve_environment() {
        assert_eq!(
            query(&[("environment", "prod")]).unwrap(),
            vec![("environment", "prod"), ("scope", "product")]
        );
        for scope in ["system", "inference", "delivery", ""] {
            assert!(matches!(
                query(&[("scope", scope)]),
                Err(AppError::Forbidden)
            ));
        }
    }

    #[test]
    fn customer_issue_details_exclude_cross_scope_records() {
        let data = json!({"issue":{"scope":"product","tenant_id":"t","project_id":"p"},
            "incidents":[{"scope":"product"},{"scope":"system"}],
            "occurrences":[{"scope":"product"},{"scope":"inference"}],
            "investigations":[{"scope":"product"},{"scope":"product","project_id":"foreign"}]});
        let shown = response(data, &["v1", "issues", "issue"], "t", "p").unwrap();
        for field in ["incidents", "occurrences", "investigations"] {
            assert_eq!(shown[field].as_array().unwrap().len(), 1, "{field}");
        }
        assert!(contains_internal_scope(
            &json!({"evidence":{"items":[{"scope":"system"}]}})
        ));
        assert!(!contains_internal_scope(
            &json!({"evidence":{"items":[{"scope":"product"}]}})
        ));
    }
    #[test]
    fn findings_keep_product_and_nontelemetry_records_with_proven_scope() {
        let data = json!({"items":[
            {"id":"native","tenant_id":"t","project_id":"p","scope":null},
            {"id":"product","tenant_id":"t","project_id":"p","scope":"product"},
            {"id":"internal","tenant_id":"t","project_id":"p","scope":"system"},
            {"id":"unknown","tenant_id":"t","project_id":"p"},
            {"id":"foreign","tenant_id":"t","project_id":"other","scope":null}
        ]});
        let shown = response(data, &["v1", "findings"], "t", "p").unwrap();
        assert_eq!(shown["items"].as_array().unwrap().len(), 2);
        assert_eq!(shown["items"][0]["id"], "native");
        assert_eq!(shown["items"][1]["id"], "product");
    }
}
