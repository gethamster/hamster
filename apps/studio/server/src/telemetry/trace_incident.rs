//! The open incident a trace investigation starts with. A trace alone can hold one span with
//! no cause, while Signals already counted the same failure for its route.
use super::{Search, records};
use crate::{AppState, system_mcp::links};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::LazyLock;
use uuid::Uuid;

/// The investigation goes on without the incident after this.
const READ_LIMIT: std::time::Duration = std::time::Duration::from_secs(3);
const ROUTE_MAX: usize = 200;
/// A part of a route template: a word, a version, or a placeholder such as `{id}` or `:id`.
/// Some applications send a raw path as the route, so any other part, such as a number or an
/// ID, is hidden, and so is a part with three or more digits. Signals names traces by the same
/// rule.
static ROUTE_PART: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:[A-Za-z][A-Za-z_-]*|v[0-9]+|[*]+|[\[{(<:$][A-Za-z0-9_.:<>(){}\[\]*-]*)$")
        .expect("route part pattern")
});

/// The newest open incident of this project whose evidence names `trace`, from one bounded
/// read made as `actor`. `None` when there is none or it cannot be read within
/// [`READ_LIMIT`]: the investigation then starts without it, so a slow read can delay the start
/// by that long but never fails it.
pub(super) async fn matching(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    trace: &str,
    window: &Search,
) -> Option<Value> {
    let read = records(state, actor, org, project, Some("incidents"));
    let Ok(Ok(incidents)) = tokio::time::timeout(READ_LIMIT, read).await else {
        tracing::info!(%project, "A trace investigation starts without its incident");
        return None;
    };
    let same = |incident: &Value, key: &str| {
        window
            .get(key)
            .is_none_or(|value| value.is_empty() || incident[key] == value.as_str())
    };
    incidents
        .iter()
        .find(|incident| {
            incident["status"] == "open"
                && same(incident, "scope")
                && same(incident, "environment")
                && errors(incident).iter().any(|error| {
                    error["trace_id"]
                        .as_str()
                        .is_some_and(|id| id.eq_ignore_ascii_case(trace))
                })
        })
        .and_then(|incident| summary(&state.config.public_origin, project, incident))
}

/// The error groups Signals stored with the incident, each with one trace ID.
fn errors(incident: &Value) -> &[Value] {
    let evidence = &incident["evidence"];
    [&evidence["product"], &evidence["fleet"]]
        .into_iter()
        .find_map(|group| group["errors"].as_array())
        .map_or(&[], Vec::as_slice)
}

fn summary(origin: &str, project: Uuid, incident: &Value) -> Option<Value> {
    let id: Uuid = incident["id"].as_str()?.parse().ok()?;
    let evidence = &incident["evidence"];
    let product = &evidence["product"];
    let mut summary = Map::new();
    summary.insert("id".into(), json!(id));
    let link = links::incident(origin, project, &id.to_string());
    summary.insert("link".into(), json!(link));
    if let Some(route) = product["route"].as_str().filter(|route| !route.is_empty()) {
        summary.insert("route".into(), json!(masked(route)));
    }
    for (name, key) in [("window_start", "start"), ("window_end", "end")] {
        if let Some(time) = evidence[key].as_str()
            && chrono::DateTime::parse_from_rfc3339(time).is_ok()
        {
            summary.insert(name.into(), json!(time));
        }
    }
    if let Some(requests) = product["requests"].as_u64() {
        summary.insert("requests".into(), json!(requests));
    }
    // A shortened list of groups would give too low a count.
    if product["errors_truncated"] != true && evidence["fleet"]["errors_truncated"] != true {
        let count = errors(incident)
            .iter()
            .filter_map(|error| error["count"].as_u64())
            .sum::<u64>();
        summary.insert("errors".into(), json!(count));
    }
    Some(Value::Object(summary))
}

/// A route without its query or anything in it that is not part of a template.
fn masked(route: &str) -> String {
    let path = route.split(['?', '#']).next().unwrap_or_default();
    let parts = path.split('/').map(|part| {
        let digits = part.bytes().filter(u8::is_ascii_digit).count();
        if part.is_empty() || (digits < 3 && ROUTE_PART.is_match(part)) {
            part
        } else {
            "*"
        }
    });
    let masked = parts.collect::<Vec<_>>().join("/");
    masked[..masked.floor_char_boundary(ROUTE_MAX)].to_owned()
}

#[cfg(test)]
mod tests {
    use super::super::investigate_tests::{TRACE, investigations};
    use super::*;

    #[test]
    fn a_route_keeps_its_template_and_hides_ids() {
        for (route, shown) in [
            ("/internal/models/claim", "/internal/models/claim"),
            ("/api/v1/orders/{id}/:item", "/api/v1/orders/{id}/:item"),
            ("/orders/48213/ann@example.com?token=x", "/orders/*/*"),
            ("/orders/v88231234/:9f8a7b6c", "/orders/*/*"),
            ("/runs/2f1c0c9e-8a55-4f0e-9d0e-5f3c1f0a7b11", "/runs/*"),
        ] {
            assert_eq!(masked(route), shown);
        }
    }

    #[test]
    fn a_shortened_list_of_errors_gives_no_count() {
        for group in ["product", "fleet"] {
            let mut incident = json!({"id":Uuid::new_v4(),"evidence":{}});
            incident["evidence"][group] = json!({"errors":[{"count":5}]});
            let count = |incident: &Value| {
                summary("http://localhost", Uuid::new_v4(), incident).unwrap()["errors"].clone()
            };
            assert_eq!(count(&incident), 5);
            incident["evidence"][group]["errors_truncated"] = json!(true);
            assert_eq!(count(&incident), Value::Null);
        }
    }

    fn incident(project: Uuid, trace: &str, status: &str, route: &str) -> Value {
        json!({"id":Uuid::new_v4(),"tenant_id":super::super::instance_scope_tests::WORKSPACE,
            "project_id":project.to_string(),"scope":"product","environment":"production",
            "status":status,"service":"foundry",
            "evidence":{"scope":"product","start":"2026-12-30T07:08:00Z","end":"2026-12-30T07:09:00Z",
                "product":{"route":route,"requests":17,"errors":[
                    {"trace_id":trace,"count":16,"error_type":"private-detail"},{"count":1}]}}})
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_a_trace_investigation_gets_only_its_own_projects_open_incident()
    -> anyhow::Result<()> {
        investigations("trace_incident", async |world| {
            // Another project's incident with this very trace, a closed one, and this
            // project's for another trace.
            let unrelated = vec![
                incident(world.other, TRACE, "open", "/theirs"),
                incident(world.project, TRACE, "closed", "/closed"),
                incident(world.project, &"a".repeat(32), "open", "/another-trace"),
            ];
            world.serve(Some(unrelated.clone()));
            let job = world.investigate(TRACE).await?;
            let input = world.evidence(job).await?;
            assert!(input.get("incident").is_none(), "{input}");
            world.end(job).await?;

            // This project's open incident for the trace, wherever it is in the list.
            let own = incident(world.project, TRACE, "open", "/internal/models/claim");
            let id = own["id"].as_str().unwrap().to_owned();
            world.serve(Some([unrelated, vec![own]].concat()));
            let job = world.investigate(TRACE).await?;
            let link = format!("http://localhost/projects/{}/incidents/{id}", world.project);
            assert_eq!(
                world.evidence(job).await?["incident"],
                json!({"id":id,"link":link,"route":"/internal/models/claim",
                    "window_start":"2026-12-30T07:08:00Z","window_end":"2026-12-30T07:09:00Z",
                    "requests":17,"errors":17})
            );
            world.end(job).await?;

            // Someone who may not read the project gets nothing from the same list.
            let window = Search::new();
            let read = async |actor| {
                matching(
                    &world.state,
                    actor,
                    world.org,
                    world.project,
                    TRACE,
                    &window,
                )
                .await
            };
            assert!(read(world.actor).await.is_some());
            assert_eq!(read(Uuid::new_v4()).await, None);

            // A list that cannot be read does not stop the investigation.
            world.serve(None);
            let job = world.investigate(TRACE).await?;
            assert!(world.evidence(job).await?.get("incident").is_none());
            Ok(())
        })
        .await
    }
}
