//! Committed normal closure of the exact finish tool call, not assistant prose.
use serde_json::Value;
use std::collections::HashSet;
use uuid::Uuid;

/// Stored transcripts recorded before native tools dropped their `system_` prefix
/// name the finish tool `system_invocation_finish`; both identify the same call.
fn finish_tool(name: &Value) -> bool {
    matches!(
        name.as_str(),
        Some("invocation_finish" | "system_invocation_finish")
    )
}

pub(super) fn closed(
    history: &Value,
    invocation: Uuid,
    operation: &str,
    required_deliveries: &[String],
) -> bool {
    let Some(events) = history["events"].as_array() else {
        return false;
    };
    let mut active: Option<(String, u64)> = None;
    let mut finish: Option<(String, u64, String)> = None;
    let (mut result, mut completed, mut waiting) = (false, false, false);
    let mut observed = HashSet::<String>::new();
    let mut fenced = false;
    for event in events {
        let data = &event["data"];
        if matches!(
            event["type"].as_str(),
            Some("message.received" | "turn.started")
        ) {
            for delivery in event["meta"]["deliveryIds"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                observed.insert(delivery.to_owned());
            }
        }
        let turn = || {
            Some((
                data["turnId"].as_str()?.to_owned(),
                data["sequence"].as_u64()?,
            ))
        };
        match event["type"].as_str() {
            Some("session.failed" | "turn.failed" | "turn.cancelled" | "session.cancelled") => {
                return false;
            }
            Some("turn.started") => {
                active = turn();
                finish = None;
                result = false;
                completed = false;
                waiting = false;
            }
            Some("actions.requested") => {
                if turn() != active {
                    return false;
                }
                for action in data["actions"].as_array().into_iter().flatten() {
                    if action["kind"] == "tool-call"
                        && finish_tool(&action["toolName"])
                        && action["input"]["invocationId"] == invocation.to_string()
                        && action["input"]["operationId"] == operation
                    {
                        let Some(call) = action["callId"].as_str().filter(|id| !id.is_empty())
                        else {
                            return false;
                        };
                        let Some((id, sequence)) = active.clone() else {
                            return false;
                        };
                        finish = Some((id, sequence, call.to_owned()));
                        fenced = required_deliveries.iter().all(|id| observed.contains(id));
                        result = false;
                        completed = false;
                        waiting = false;
                    }
                }
            }
            Some("action.result") => {
                if let Some((id, sequence, call)) = &finish {
                    let output = &data["result"];
                    if output["callId"] == *call {
                        result = data["status"] == "completed"
                            && output["kind"] == "tool-result"
                            && finish_tool(&output["toolName"])
                            && output["isError"] != true
                            && data["turnId"] == *id
                            && data["sequence"] == *sequence
                            && output["output"]["state"] == "completion_pending"
                            && output["output"]["invocationId"] == invocation.to_string()
                            && output["output"]["operationId"] == operation;
                    }
                }
            }
            Some("turn.completed") => {
                completed = result
                    && finish.as_ref().is_some_and(|(id, seq, _)| {
                        data["turnId"] == *id && data["sequence"] == *seq
                    });
            }
            Some("session.waiting") => waiting = completed && data["wait"] == "next-user-message",
            Some("message.received") if finish.is_some() => return false,
            _ => {}
        }
    }
    result && completed && waiting && fenced
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    pub(super) fn history(id: Uuid) -> Value {
        json!({"events":[
            {"type":"turn.started","data":{"turnId":"turn_0","sequence":0}},
            {"type":"actions.requested","data":{"turnId":"turn_0","sequence":0,"actions":[{"kind":"tool-call","callId":"finish-call","toolName":"invocation_finish","input":{"invocationId":id,"operationId":"finish-op"}}]}},
            {"type":"action.result","data":{"turnId":"turn_0","sequence":0,"status":"completed","result":{"kind":"tool-result","callId":"finish-call","toolName":"invocation_finish","output":{"state":"completion_pending","invocationId":id,"operationId":"finish-op"}}}},
            {"type":"turn.completed","data":{"turnId":"turn_0","sequence":0}},
            {"type":"session.waiting","data":{"wait":"next-user-message"}}
        ]})
    }
    #[test]
    fn exact_finish_requires_matching_result_normal_turn_and_wait() {
        let id = Uuid::new_v4();
        let good = history(id);
        assert!(closed(&good, id, "finish-op", &[]));
        let mut recorded = good.clone();
        for path in [
            "/events/1/data/actions/0/toolName",
            "/events/2/data/result/toolName",
        ] {
            *recorded.pointer_mut(path).unwrap() = json!("system_invocation_finish");
        }
        assert!(
            closed(&recorded, id, "finish-op", &[]),
            "transcripts stored under the former tool name still close"
        );
        for (path, value) in [
            ("/events/1/data/actions/0/toolName", json!("invocation_get")),
            (
                "/events/1/data/actions/0/input/operationId",
                json!("other-op"),
            ),
            ("/events/2/data/result/callId", json!("other-call")),
            (
                "/events/2/data/result/output/invocationId",
                json!(Uuid::new_v4()),
            ),
            ("/events/3/data/turnId", json!("foreign-turn")),
            ("/events/3/type", json!("turn.failed")),
            ("/events/4/type", json!("session.failed")),
        ] {
            let mut bad = good.clone();
            *bad.pointer_mut(path).unwrap() = value;
            assert!(!closed(&bad, id, "finish-op", &[]), "{path}");
        }
        let mut pending = good.clone();
        pending["events"].as_array_mut().unwrap().truncate(3);
        assert!(!closed(&pending, id, "finish-op", &[]));
        assert!(!closed(&good, id, "finish-op", &["saved-sdk-input".into()]));
        let mut admitted = good.clone();
        admitted["events"][0]["meta"] = json!({"deliveryIds":["saved-sdk-input"]});
        assert!(closed(
            &admitted,
            id,
            "finish-op",
            &["saved-sdk-input".into()]
        ));
        let mut late = good.clone();
        late["events"].as_array_mut().unwrap().insert(
            3,
            json!({"type":"message.received","meta":{"deliveryIds":["saved-sdk-input"]},"data":{}}),
        );
        assert!(!closed(&late, id, "finish-op", &["saved-sdk-input".into()]));
        let mut changed = good;
        changed["events"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type":"turn.started","data":{"turnId":"turn_1","sequence":1}}));
        assert!(!closed(&changed, id, "finish-op", &[]));
    }
}
