//! A telemetry batch records spans only under the caller's own signed scope: ids a span names
//! are dropped and replaced, every span is checked, and one refused span refuses the batch.
use super::agent::agent_spans;
use super::inference_spans;
use crate::intelligence::TelemetryScope;
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

const SESSION: &str = "caller-session";

fn scope() -> TelemetryScope {
    TelemetryScope {
        organization_id: Uuid::new_v4(),
        project_id: Some(Uuid::new_v4()),
        conversation_id: Some(Uuid::new_v4()),
    }
}

fn now() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

fn text(key: &str, value: &str) -> Value {
    json!({"key":key,"value":{"stringValue":value}})
}

fn inference(attributes: Vec<Value>) -> Value {
    let now = now();
    json!({"name":"gen_ai.client.inference","traceId":"a".repeat(32),"spanId":"b".repeat(16),
        "startTimeUnixNano":(now - 1_000_000).to_string(),"endTimeUnixNano":now.to_string(),
        "attributes":attributes})
}

fn agent(attributes: Vec<Value>) -> Value {
    let now = now();
    json!({"name":"chat model","traceId":"c".repeat(32),"spanId":"d".repeat(16),
        "startTimeUnixNano":(now - 1_000_000).to_string(),"endTimeUnixNano":now.to_string(),
        "status":{"code":1},"attributes":attributes})
}

/// Ids of another organisation, conversation and session that a forged span names.
fn forged_inference_ids() -> Vec<Value> {
    vec![
        text("app.organization_id", &Uuid::new_v4().to_string()),
        text("conversation.id", &Uuid::new_v4().to_string()),
        text("agent.session.id", "someone-elses-session"),
        text("agent.invocation.id", "someone-elses-run"),
        json!({"key":"gen_ai.usage.input_tokens","value":{"intValue":"10"}}),
    ]
}

fn forged_agent_ids() -> Vec<Value> {
    vec![
        text("gen_ai.conversation.id", &Uuid::new_v4().to_string()),
        text("conversation.id", &Uuid::new_v4().to_string()),
        text("agent.session.id", "someone-elses-session"),
        text("agent.root_session.id", "someone-elses-root"),
        text("agent.role", "delivery"),
        text("gen_ai.operation.name", "chat"),
    ]
}

/// The one value each identity key carries; panics when a key is missing or repeated.
fn only(span: &Value, key: &str) -> String {
    let values: Vec<_> = span["attributes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["key"] == key)
        .map(|a| a["value"]["stringValue"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(values.len(), 1, "{key} in {span}");
    values[0].clone()
}

fn absent(span: &Value, key: &str) {
    assert!(
        !span["attributes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["key"] == key),
        "{key} in {span}"
    );
}

#[test]
fn every_inference_span_in_a_full_batch_lands_under_the_callers_scope() {
    let scope = scope();
    let binding = Uuid::new_v4();
    let spans: Vec<_> = (0..super::MAX_NATIVE_TELEMETRY_BATCH)
        .map(|_| inference(forged_inference_ids()))
        .collect();
    let safe = inference_spans(&scope, SESSION, Some(binding), json!({ "spans": spans })).unwrap();
    assert_eq!(safe.len(), super::MAX_NATIVE_TELEMETRY_BATCH);
    for span in &safe {
        assert_eq!(
            only(span, "app.organization_id"),
            scope.organization_id.to_string()
        );
        assert_eq!(
            only(span, "app.project_id"),
            scope.project_id.unwrap().to_string()
        );
        assert_eq!(
            only(span, "conversation.id"),
            scope.conversation_id.unwrap().to_string()
        );
        assert_eq!(only(span, "agent.session.id"), SESSION);
        assert_eq!(only(span, "service.instance.id"), binding.to_string());
        absent(span, "agent.invocation.id");
        assert!(!span.to_string().contains("someone-elses"));
    }
}

#[test]
fn an_inference_span_naming_a_project_or_sandbox_refuses_the_batch() {
    let scope = scope();
    for key in ["app.project_id", "service.instance.id"] {
        let forged = inference(vec![text(key, &Uuid::new_v4().to_string())]);
        assert!(inference_spans(&scope, SESSION, None, forged.clone()).is_err());
        let batch = json!({"spans":[inference(vec![]), forged]});
        assert!(
            inference_spans(&scope, SESSION, None, batch).is_err(),
            "{key}"
        );
    }
}

#[test]
fn a_mixed_inference_batch_is_refused_whole_wherever_the_bad_span_sits() {
    let scope = scope();
    let good = inference(forged_inference_ids());
    let bad = inference(vec![text("prompt", "secret")]);
    for spans in [
        vec![good.clone(), bad.clone()],
        vec![bad.clone(), good.clone()],
        vec![good.clone(), good.clone(), bad.clone()],
    ] {
        assert!(inference_spans(&scope, SESSION, None, json!({ "spans": spans })).is_err());
    }
}

#[test]
fn every_agent_span_in_a_full_batch_lands_under_the_callers_scope() {
    let scope = scope();
    let spans: Vec<_> = (0..super::MAX_NATIVE_TELEMETRY_BATCH)
        .map(|_| agent(forged_agent_ids()))
        .collect();
    let safe = agent_spans(&scope, SESSION, None, false, json!({ "spans": spans })).unwrap();
    assert_eq!(safe.len(), super::MAX_NATIVE_TELEMETRY_BATCH);
    for (span, inference) in &safe {
        assert!(inference);
        assert_eq!(
            only(span, "app.organization_id"),
            scope.organization_id.to_string()
        );
        assert_eq!(
            only(span, "app.project_id"),
            scope.project_id.unwrap().to_string()
        );
        assert_eq!(
            only(span, "gen_ai.conversation.id"),
            scope.conversation_id.unwrap().to_string()
        );
        assert_eq!(only(span, "agent.session.id"), SESSION);
        // The role comes from the caller's own sign-in, not from the span.
        assert_eq!(only(span, "agent.role"), "discovery");
        absent(span, "conversation.id");
        absent(span, "agent.root_session.id");
        absent(span, "service.instance.id");
        assert!(!span.to_string().contains("someone-elses"));
    }
}

#[test]
fn an_agent_span_naming_another_scope_refuses_the_batch() {
    let scope = scope();
    for key in [
        "app.organization_id",
        "app.project_id",
        "service.instance.id",
    ] {
        let forged = agent(vec![text(key, &Uuid::new_v4().to_string())]);
        let batch = json!({"spans":[agent(vec![]), agent(vec![]), forged]});
        assert!(
            agent_spans(&scope, SESSION, None, true, batch).is_err(),
            "{key}"
        );
    }
}

#[test]
fn a_mixed_agent_batch_is_refused_whole_wherever_the_bad_span_sits() {
    let scope = scope();
    let good = agent(forged_agent_ids());
    let bad = agent(vec![text("prompt", "secret")]);
    for spans in [vec![good.clone(), bad.clone()], vec![bad, good]] {
        assert!(agent_spans(&scope, SESSION, None, true, json!({ "spans": spans })).is_err());
    }
}

#[test]
fn studios_model_call_records_name_studios_release() {
    let resource = |revision| {
        super::inference_request(revision, json!({"name": "gen_ai.authority.call"}))
            ["resourceSpans"][0]["resource"]["attributes"]
            .clone()
    };
    assert_eq!(
        resource(Some("abc123")),
        json!([
            text("service.name", "studio"),
            text("source.revision", "abc123")
        ])
    );
    assert_eq!(resource(None), json!([text("service.name", "studio")]));
}

#[test]
fn agent_records_name_the_agents_own_release() {
    let span = |revision: Option<&str>| {
        let attributes: Vec<_> = revision
            .map(|r| text("source.revision", r))
            .into_iter()
            .collect();
        json!({"name": "agent.turn", "attributes": attributes})
    };
    let release = |spans| {
        let resource = &super::agent::envelope(spans)["resourceSpans"][0]["resource"]["attributes"];
        assert_eq!(resource[0]["value"]["stringValue"], "system-agent");
        resource[1]["value"]["stringValue"]
            .as_str()
            .map(str::to_owned)
    };
    assert_eq!(
        release(vec![span(Some("abc")), span(Some("abc"))]).as_deref(),
        Some("abc")
    );
    assert_eq!(release(vec![span(Some("abc")), span(Some("def"))]), None);
    assert_eq!(release(vec![span(Some("abc")), span(None)]), None);
    assert_eq!(release(vec![span(None)]), None);
}
