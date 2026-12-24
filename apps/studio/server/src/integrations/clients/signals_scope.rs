use crate::error::{AppError, AppResult};
use serde_json::Value;

/// Signals' lists end at this many records, newest first.
pub(crate) const LIST_LIMIT: usize = 500;
/// The telemetry sources a project on the private platform Signals can filter by.
pub(crate) const PLATFORM_SCOPES: [&str; 4] = ["system", "inference", "delivery", "product"];
/// The one source a project on shared Signals can filter by: its own Product telemetry.
pub(crate) const PRODUCT_SCOPES: [&str; 1] = ["product"];
/// The instance's own telemetry: a project on shared Signals reads only the spans of it that
/// name the project.
const PLATFORM_ONLY: [&str; 3] = ["system", "inference", "delivery"];
/// Why a shared-Signals read with another source is refused. It is not a missing permission:
/// the project holds no other telemetry, whoever asks.
pub(crate) const PRODUCT_ONLY: &str =
    "This project's Signals hold only its Product telemetry. Choose All sources or Product.";
/// Why a platform source is refused for a record other than telemetry.
pub(crate) const PLATFORM_TELEMETRY_ONLY: &str = "System, Inference and Delivery show this project's traces, metrics and errors only. Choose All sources or Product.";

/// A shared-Signals read: the project's own Product telemetry, or its share of the instance's
/// platform telemetry.
pub(super) enum Shared<'a> {
    Product(Vec<(&'a str, &'a str)>),
    Platform(Vec<(&'a str, &'a str)>),
}

/// `platform` says whether this instance's platform telemetry is readable for the project.
pub(super) fn query<'a>(query: &[(&'a str, &'a str)], platform: bool) -> AppResult<Shared<'a>> {
    match query.iter().find(|(key, _)| *key == "scope") {
        None => {
            let mut scoped = query.to_vec();
            scoped.push(("scope", "product"));
            Ok(Shared::Product(scoped))
        }
        Some((_, "product")) => Ok(Shared::Product(query.to_vec())),
        Some((_, scope)) if platform && PLATFORM_ONLY.contains(scope) => {
            Ok(Shared::Platform(query.to_vec()))
        }
        Some(_) => Err(AppError::Invalid(PRODUCT_ONLY.into())),
    }
}

/// What a platform-telemetry read answers before it reaches Signals: `None` sends a trace read
/// to Signals; metrics and errors are counted for the whole instance and name no project, so
/// they answer empty; any other record is refused.
pub(super) fn platform_request(segments: &[&str]) -> AppResult<Option<Value>> {
    match segments {
        ["v1", "telemetry", "traces"] | ["v1", "telemetry", "traces", _] => Ok(None),
        ["v1", "telemetry", "metrics" | "errors"] => {
            Ok(Some(serde_json::json!({"items": [], "next_cursor": null})))
        }
        ["v1", "telemetry", "metrics", "series"] => Ok(Some(
            serde_json::json!({"series": [], "attributes": [], "step_seconds": 60}),
        )),
        _ => Err(AppError::Invalid(PLATFORM_TELEMETRY_ONLY.into())),
    }
}

/// Keeps a platform trace read to the spans that name this Studio project. Signals filters by
/// the same attribute; a row without it, or naming another project, is still dropped.
pub(super) fn platform_response(
    mut data: Value,
    segments: &[&str],
    studio: &str,
) -> AppResult<Value> {
    let named = |row: &Value| {
        row["attributed_project_id"] == studio
            && row["scope"]
                .as_str()
                .is_some_and(|scope| PLATFORM_ONLY.contains(&scope))
    };
    let key = match segments {
        ["v1", "telemetry", "traces"] => "items",
        ["v1", "telemetry", "traces", _] => "spans",
        _ => return Err(AppError::Forbidden),
    };
    let continuation_present = data["next_cursor"]
        .as_str()
        .is_some_and(|cursor| !cursor.is_empty());
    if let Some(rows) = data[key].as_array_mut() {
        let rows_returned = rows.len();
        let mut rows_missing_attribution = 0;
        let mut rows_wrong_attribution = 0;
        let mut rows_bad_scope = 0;
        rows.retain(|row| {
            if named(row) {
                return true;
            }
            match row["attributed_project_id"].as_str() {
                None | Some("") => rows_missing_attribution += 1,
                Some(project) if project != studio => rows_wrong_attribution += 1,
                Some(_) => rows_bad_scope += 1,
            }
            false
        });
        let rows_kept = rows.len();
        if rows_returned != rows_kept {
            tracing::warn!(
                rows_returned,
                rows_kept,
                rows_missing_attribution,
                rows_wrong_attribution,
                rows_bad_scope,
                continuation_present,
                "Studio filtered out platform trace rows"
            );
        }
        if rows_returned > 0 && rows_kept == 0 {
            if let Some(page) = data.as_object_mut() {
                page.remove("next_cursor");
            }
        }
    }
    Ok(data)
}

/// Signals authorizes a read by its tenant only, so this is the one place that keeps a
/// project to its own records. A record is this project's when it names this project; it
/// may leave the tenant out, since Signals answered for this tenant, but never the project.
fn owned(record: &Value, tenant: &str, project: &str) -> bool {
    record["project_id"] == project && record.get("tenant_id").is_none_or(|value| value == tenant)
}

fn product_record(record: &Value, tenant: &str, project: &str) -> bool {
    record["scope"] == "product" && owned(record, tenant, project)
}

fn finding_record(record: &Value, tenant: &str, project: &str) -> bool {
    record
        .get("scope")
        .is_some_and(|scope| scope.is_null() || scope == "product")
        && record["tenant_id"] == tenant
        && owned(record, tenant, project)
}

/// A row of a telemetry read (traces, spans, metrics, errors). Signals reads these through
/// the reader it keeps for the requested `project_id` alone, and its rows carry no project;
/// a row that names another project or tenant is still refused.
fn telemetry_row(record: &Value, tenant: &str, project: &str) -> bool {
    record
        .get("project_id")
        .is_none_or(|value| value == project)
        && record.get("tenant_id").is_none_or(|value| value == tenant)
}

/// The one record `id` names, when it is this project's; otherwise not found.
fn single(record: &Value, id: &str, belongs: bool) -> AppResult<()> {
    if belongs && record["id"] == id {
        Ok(())
    } else {
        Err(AppError::NotFound)
    }
}

fn keep(data: &mut Value, key: &str, belongs: impl Fn(&Value) -> bool) {
    if let Some(items) = data[key].as_array_mut() {
        items.retain(|record| belongs(record));
    }
}

/// The Signals reads Studio makes. Any other path is refused before it is sent.
pub(super) fn named(segments: &[&str]) -> bool {
    matches!(
        segments,
        [
            "v1",
            "findings" | "issues" | "incidents" | "inference" | "events"
        ] | ["v1", "findings" | "issues" | "incidents", _]
            | ["v1", "findings", _, "resolutions"]
            | [
                "v1",
                "telemetry",
                "sources" | "credentials" | "traces" | "errors" | "metrics"
            ]
            | ["v1", "telemetry", "credentials" | "traces", _]
            | ["v1", "telemetry", "traces", _, "errors"]
            | ["v1", "telemetry", "metrics", "series"]
    )
}

/// Error text is shown for the project's own applications only: an item that does not say
/// it is Product is dropped, on the private platform Signals too.
fn trace_error(record: &Value, tenant: &str, project: &str) -> bool {
    record["scope"] == "product" && telemetry_row(record, tenant, project)
}

/// Keeps a Product read to this project's records. A read of one record answers not found
/// unless the record is this project's; a list keeps only this project's records. A read of
/// something that belongs to one record (`…/resolutions`) has read that record
/// through this gate first (`Clients::signals_read_query`), and keeps only the rows that
/// name this project.
pub(super) fn response(
    mut data: Value,
    segments: &[&str],
    tenant: &str,
    project: &str,
) -> AppResult<Value> {
    let product = |record: &Value| product_record(record, tenant, project);
    let telemetry = |record: &Value| {
        telemetry_row(record, tenant, project)
            && record.get("scope").is_none_or(|scope| scope == "product")
    };
    match segments {
        ["v1", "findings"] => keep(&mut data, "items", |r| finding_record(r, tenant, project)),
        ["v1", "findings", id] => single(&data, id, finding_record(&data, tenant, project))?,
        ["v1", "issues", id] => {
            single(&data["issue"], id, product(&data["issue"]))?;
            for key in ["occurrences", "incidents", "investigations"] {
                keep(&mut data, key, product);
            }
            keep(&mut data, "resolutions", |r| owned(r, tenant, project));
        }
        ["v1", "incidents", id] | ["v1", "telemetry", "credentials", id] => {
            single(&data, id, product(&data))?;
        }
        ["v1", "telemetry", "sources" | "credentials"]
        | ["v1", "issues" | "incidents" | "inference"] => {
            let sent = data["items"].as_array().map_or(0, Vec::len);
            keep(&mut data, "items", product);
            // Counted before the filter: a full page can miss older records.
            if sent >= LIST_LIMIT {
                data["limited"] = Value::Bool(true);
            }
        }
        ["v1", "findings", _, "resolutions"] => {
            keep(&mut data, "items", |r| owned(r, tenant, project))
        }
        // A page of events is one cursor step: one event of another project refuses it.
        ["v1", "events"] => {
            if data["items"]
                .as_array()
                .is_some_and(|items| items.iter().any(|event| !owned(event, tenant, project)))
            {
                // Only a missing saved event may trigger hand-off recovery.
                return Err(AppError::Unavailable(
                    "Signals returned events outside the requested project.".into(),
                ));
            }
        }
        ["v1", "telemetry", "traces" | "errors" | "metrics"] => keep(&mut data, "items", telemetry),
        ["v1", "telemetry", "metrics", "series"] => keep(&mut data, "series", telemetry),
        ["v1", "telemetry", "traces", _] => keep(&mut data, "spans", telemetry),
        ["v1", "telemetry", "traces", _, "errors"] => {
            keep(&mut data, "items", |r| trace_error(r, tenant, project));
        }
        _ => return Err(AppError::Forbidden),
    }
    Ok(data)
}

/// The private platform Signals keeps its own scopes, so its lists pass as Signals sends
/// them; a read of one record still answers not found unless the record is this project's.
pub(super) fn private_response(
    mut data: Value,
    segments: &[&str],
    tenant: &str,
    project: &str,
) -> AppResult<Value> {
    match segments {
        ["v1", "issues", id] => single(&data["issue"], id, owned(&data["issue"], tenant, project))?,
        ["v1", "findings" | "incidents", id] | ["v1", "telemetry", "credentials", id] => {
            single(&data, id, owned(&data, tenant, project))?;
        }
        ["v1", "telemetry", "traces", _, "errors"] => {
            keep(&mut data, "items", |r| trace_error(r, tenant, project));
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

/// The GitHub producer has no read or diagnosis path. Its service bearer is
/// bound by Signals to one caller, tenant, project and findings:create.
pub(crate) struct GithubWriter {
    http: reqwest::Client,
    url: url::Url,
    token: String,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GithubGrant {
    tenant_id: String,
    project_id: String,
    token: String,
}

impl super::Clients {
    pub(crate) fn github_writer(&self, project: &str, tenant: &str) -> AppResult<GithubWriter> {
        let studio = self.signals_project.ok_or(AppError::Forbidden)?;
        let grant = self.signals_grant(project, tenant)?;
        let mut writers: std::collections::HashMap<uuid::Uuid, GithubGrant> = serde_json::from_str(
            &studio_core::env::var("STUDIO_SIGNALS_GITHUB_GRANTS_JSON").unwrap_or_default(),
        )
        .map_err(|_| AppError::Forbidden)?;
        let writer = writers
            .remove(&studio)
            .filter(|w| {
                w.project_id == project && w.tenant_id == tenant && !w.token.trim().is_empty()
            })
            .ok_or(AppError::Forbidden)?;
        let private = self.private_signals(grant);
        if writers.values().any(|g| g.token == writer.token)
            || [
                grant.signals_token.as_deref(),
                grant.signals_diagnosis_token.as_deref(),
                private.map(|p| p.token.as_str()),
                private.and_then(|p| p.diagnosis_token.as_deref()),
            ]
            .contains(&Some(writer.token.as_str()))
        {
            return Err(AppError::Forbidden);
        }
        let base = match private {
            Some(connection) => super::base(&connection.url)?,
            None => self.signals.clone().ok_or(AppError::Forbidden)?,
        };
        Ok(GithubWriter {
            http: self.http.clone(),
            url: super::endpoint(&base, &["v1", "findings"])?,
            token: writer.token,
        })
    }
}

impl GithubWriter {
    pub(crate) async fn create(
        &self,
        key: &str,
        thread: uuid::Uuid,
        summary: &str,
    ) -> AppResult<()> {
        let finding = serde_json::json!({
            "thread_id":thread, "kind":"github", "severity":"medium", "risk":"unknown",
            "summary":summary, "source_ref":key,
        });
        super::json_response(
            self.http
                .post(self.url.clone())
                .timeout(std::time::Duration::from_secs(5))
                .bearer_auth(&self.token)
                .header("Idempotency-Key", key)
                .json(&finding)
                .send()
                .await,
        )
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn product_filters_refuse_internal_scope_and_preserve_environment() {
        assert!(matches!(
            query(&[("environment", "prod")], true).unwrap(),
            Shared::Product(scoped) if scoped == vec![("environment", "prod"), ("scope", "product")]
        ));
        for scope in ["system", "inference", "delivery", ""] {
            assert!(matches!(
                query(&[("scope", scope)], false),
                Err(AppError::Invalid(message)) if message == PRODUCT_ONLY
            ));
        }
        for scope in ["system", "inference", "delivery"] {
            assert!(matches!(
                query(&[("scope", scope)], true),
                Ok(Shared::Platform(_))
            ));
        }
        assert!(query(&[("scope", "")], true).is_err());
    }

    #[test]
    fn platform_trace_warning_counts_each_drop_once() {
        use std::io::{self, Write};
        use std::sync::{Arc, Mutex};

        struct Log(Arc<Mutex<Vec<u8>>>);
        impl Write for Log {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().write(bytes)
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let output = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&output);
        crate::logging::keep_log_lines_for_captures();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(move || Log(Arc::clone(&captured)))
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            let segments = &["v1", "telemetry", "traces"];
            for (row, counts) in [
                (json!({"scope":"unexpected"}), [1, 0, 0]),
                (
                    json!({"scope":"system","attributed_project_id":""}),
                    [1, 0, 0],
                ),
                (
                    json!({"scope":"unexpected","attributed_project_id":"other"}),
                    [0, 1, 0],
                ),
                (
                    json!({"scope":"unexpected","attributed_project_id":"p"}),
                    [0, 0, 1],
                ),
            ] {
                output.lock().unwrap().clear();
                let page = json!({"items":[row],"next_cursor":"private-marker"});
                let shown = platform_response(page, segments, "p").unwrap();
                assert_eq!(shown, json!({"items":[]}));
                let log = String::from_utf8(output.lock().unwrap().clone()).unwrap();
                let [missing, wrong, scope] = counts;
                let fields = format!(
                    "rows_returned=1 rows_kept=0 rows_missing_attribution={missing} rows_wrong_attribution={wrong} rows_bad_scope={scope} continuation_present=true"
                );
                assert!(
                    log.contains(&format!("Studio filtered out platform trace rows {fields}")),
                    "{log}"
                );
                assert!(!log.contains("private-marker"));
                eprint!("{log}");
            }
        });
    }

    #[test]
    fn platform_traces_keep_only_spans_that_name_this_project() {
        let rows = json!([
            {"trace_id":"own","scope":"system","attributed_project_id":"p"},
            {"trace_id":"other","scope":"system","attributed_project_id":"other"},
            {"trace_id":"unnamed","scope":"inference"},
            {"trace_id":"product","scope":"product","attributed_project_id":"p"}
        ]);
        for (segments, key) in [
            (&["v1", "telemetry", "traces"][..], "items"),
            (&["v1", "telemetry", "traces", "t"], "spans"),
        ] {
            let page = json!({key: rows.clone(), "next_cursor": "more"});
            let shown = platform_response(page, segments, "p").unwrap();
            assert_eq!(shown[key], json!([rows[0]]), "{segments:?}");
            assert_eq!(shown["next_cursor"], "more", "{segments:?}");
        }
        assert!(
            platform_request(&["v1", "telemetry", "metrics"])
                .unwrap()
                .is_some()
        );
        assert!(platform_request(&["v1", "incidents"]).is_err());
    }

    #[test]
    fn platform_traces_stop_paging_when_every_row_is_dropped() {
        for (segments, key) in [
            (&["v1", "telemetry", "traces"][..], "items"),
            (&["v1", "telemetry", "traces", "t"], "spans"),
        ] {
            let page = json!({key: [{"scope": "system"}], "next_cursor": "more"});
            let shown = platform_response(page, segments, "p").unwrap();
            assert_eq!(shown, json!({key: []}), "{segments:?}");

            let empty = json!({key: [], "next_cursor": "more"});
            let shown = platform_response(empty.clone(), segments, "p").unwrap();
            assert_eq!(shown, empty, "{segments:?}");
        }
    }

    #[test]
    fn customer_issue_details_exclude_cross_scope_records() {
        let data = json!({"issue":{"id":"issue","scope":"product","tenant_id":"t","project_id":"p"},
            "incidents":[{"scope":"product","project_id":"p"},{"scope":"system","project_id":"p"}],
            "occurrences":[{"scope":"product","project_id":"p"},{"scope":"inference","project_id":"p"}],
            "investigations":[{"scope":"product","project_id":"p"},{"scope":"product","project_id":"foreign"}]});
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

    /// Every read a Studio call site sends (`Clients::signals_read_query` callers).
    const CALLED: [&[&str]; 18] = [
        &["v1", "findings"],
        &["v1", "findings", "x"],
        &["v1", "findings", "x", "resolutions"],
        &["v1", "issues"],
        &["v1", "issues", "x"],
        &["v1", "incidents"],
        &["v1", "incidents", "x"],
        &["v1", "inference"],
        &["v1", "events"],
        &["v1", "telemetry", "sources"],
        &["v1", "telemetry", "credentials"],
        &["v1", "telemetry", "credentials", "x"],
        &["v1", "telemetry", "traces"],
        &["v1", "telemetry", "traces", "x"],
        &["v1", "telemetry", "traces", "x", "errors"],
        &["v1", "telemetry", "metrics"],
        &["v1", "telemetry", "metrics", "series"],
        &["v1", "telemetry", "errors"],
    ];

    /// Signals' response to `segments` holding `record`.
    fn shaped(segments: &[&str], record: Value) -> Value {
        match segments {
            ["v1", "issues", _] => json!({"issue": record}),
            ["v1", "findings" | "incidents", _] | ["v1", "telemetry", "credentials", _] => record,
            ["v1", "telemetry", "traces", _] => json!({"spans": [record]}),
            ["v1", "telemetry", "metrics", "series"] => json!({"series": [record]}),
            _ => json!({"items": [record]}),
        }
    }

    /// Whether the record is still shown: false when it is refused or filtered down to
    /// nothing.
    fn kept(segments: &[&str], record: Value) -> bool {
        let Ok(shown) = response(shaped(segments, record), segments, "t", "p") else {
            return false;
        };
        match segments {
            ["v1", "issues", _] => true,
            ["v1", "findings" | "incidents", _] | ["v1", "telemetry", "credentials", _] => true,
            ["v1", "telemetry", "traces", _] => !shown["spans"].as_array().unwrap().is_empty(),
            ["v1", "telemetry", "metrics", "series"] => {
                !shown["series"].as_array().unwrap().is_empty()
            }
            _ => !shown["items"].as_array().unwrap().is_empty(),
        }
    }

    #[test]
    fn every_read_refuses_another_projects_record_and_one_without_a_project() {
        let record = |project: Option<&str>| {
            let mut record = json!({"id":"x","tenant_id":"t","scope":"product",
                "event_id":"e","event_type":"signal.incident.opened.v1"});
            if let Some(project) = project {
                record["project_id"] = json!(project);
            }
            record
        };
        for segments in CALLED {
            assert!(named(segments), "{segments:?} is named");
            assert!(
                kept(segments, record(Some("p"))),
                "{segments:?} keeps its own"
            );
            assert!(
                !kept(segments, record(Some("other"))),
                "{segments:?} another project"
            );
            // Telemetry rows carry no project: Signals reads them through the reader it
            // keeps for the requested project alone. Every other record must name one.
            let telemetry = matches!(
                segments,
                ["v1", "telemetry", "traces" | "metrics" | "errors", ..]
            );
            assert_eq!(
                kept(segments, record(None)),
                telemetry,
                "{segments:?} without a project"
            );
        }
    }

    #[test]
    fn a_read_the_gate_does_not_name_is_refused() {
        for segments in [
            &["v1", "actions"][..],
            &["v1", "observations"],
            &["v1", "investigations"],
            &["v1", "incidents", "x", "close"],
            &["v1", "investigations", "x", "tools"],
            &["v1", "telemetry", "alerts", "evaluate"],
        ] {
            assert!(!named(segments), "{segments:?}");
            assert!(
                response(json!({}), segments, "t", "p").is_err(),
                "{segments:?}"
            );
        }
    }

    #[test]
    fn the_private_signals_still_refuses_another_projects_single_record() {
        let foreign = json!({"id":"x","tenant_id":"t","project_id":"other","scope":"system"});
        for segments in [&["v1", "incidents", "x"][..], &["v1", "findings", "x"]] {
            assert!(private_response(foreign.clone(), segments, "t", "p").is_err());
        }
        let list = json!({"items":[foreign]});
        assert!(private_response(list, &["v1", "incidents"], "t", "p").is_ok());
    }

    #[test]
    fn error_text_is_kept_only_for_items_that_say_they_are_product() {
        let segments = &["v1", "telemetry", "traces", "x", "errors"];
        let data = json!({"items":[
            {"scope":"product","message":"own"}, {"scope":"system"}, {"message":"unnamed"},
            {"scope":"product","project_id":"other"}
        ]});
        for shown in [
            response(data.clone(), segments, "t", "p").unwrap(),
            private_response(data, segments, "t", "p").unwrap(),
        ] {
            assert_eq!(shown["items"], json!([{"scope":"product","message":"own"}]));
        }
        assert!(platform_request(segments).is_err());
    }
}
