//! "Ask Chief" over System MCP (ADR 0007/0008). The front door never runs Chief: the
//! `agent_*` invocation tools are answered by Studio, which runs each invocation as a
//! Chief conversation in the team workspace sandbox (with its on-disk knowledge) and
//! reads state from its stored transcript. Every other MCP call is left to the SDK.
use super::FoundryAccess;
use adam::channel::ChannelMethod;
use adam::channel::{
    compiled_channel::{Channel, CompiledChannel},
    http::{ChannelRequest, ChannelResponse},
    routes::{HttpRouteDefinition, RouteDefinition, route_handler},
};
use serde::{
    Deserialize,
    de::{self, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Value, json};
use std::{collections::HashSet, fmt, sync::Arc};

/// Keep SDK routing, OAuth metadata and schemas unchanged; answer the four invocation
/// tools from the team workspace instead of the front door's own runtime.
pub fn guard_channel(channel: Channel) -> Channel {
    let routes = channel
        .routes
        .iter()
        .map(|route| match route {
            RouteDefinition::Http(route) if route.method == ChannelMethod::Post => {
                let original = route.handler.clone();
                RouteDefinition::Http(HttpRouteDefinition {
                    method: route.method,
                    path: route.path.clone(),
                    handler: route_handler(move |request, args| {
                        let original = original.clone();
                        async move {
                            match lifecycle_call(&request) {
                                Ok(Some(call)) => Ok(ask_chief(&request, call).await),
                                Ok(None) => original(request, args).await,
                                Err(error) => Ok(denied(error)),
                            }
                        }
                    }),
                })
            }
            _ => route.clone(),
        })
        .collect();
    let mut guarded = CompiledChannel::new(
        routes,
        channel.adapter.clone(),
        channel.cors.clone(),
        channel.receive.clone(),
        channel.turn_policy,
    )
    .with_metadata(channel.metadata.clone());
    guarded.has_state = channel.has_state;
    guarded.event_names = channel.event_names.clone();
    Arc::new(guarded)
}

/// One public MCP surface: inside a workspace or thread sandbox the channel answers
/// nothing, so only the host front door serves `/mcp`.
pub fn front_door_only(channel: Channel) -> Channel {
    if !crate::minion::active() {
        return channel;
    }
    let routes = channel
        .routes
        .iter()
        .map(|route| match route {
            RouteDefinition::Http(route) => RouteDefinition::Http(HttpRouteDefinition {
                method: route.method,
                path: route.path.clone(),
                handler: route_handler(|_, _| async {
                    Ok(ChannelResponse::json(
                        http::StatusCode::NOT_FOUND,
                        &json!({"error":"MCP is served by the System front door, not inside a sandbox."}),
                    ))
                }),
            }),
            _ => route.clone(),
        })
        .collect();
    let mut closed = CompiledChannel::new(
        routes,
        channel.adapter.clone(),
        channel.cors.clone(),
        channel.receive.clone(),
        channel.turn_policy,
    )
    .with_metadata(channel.metadata.clone());
    closed.has_state = channel.has_state;
    closed.event_names = channel.event_names.clone();
    Arc::new(closed)
}

fn denied(error: anyhow::Error) -> ChannelResponse {
    ChannelResponse::json(
        http::StatusCode::FORBIDDEN,
        &json!({"error":error.to_string()}),
    )
}

struct Call {
    id: Value,
    name: String,
    arguments: serde_json::Map<String, Value>,
}

fn lifecycle_call(request: &ChannelRequest) -> anyhow::Result<Option<Call>> {
    anyhow::ensure!(
        request.body.len() <= adam::channels::mcp::MCP_REQUEST_BODY_MAX_BYTES,
        "MCP request exceeds its bound"
    );
    let StrictValue(body) = serde_json::from_slice::<StrictValue>(&request.body)?;
    anyhow::ensure!(body.is_object(), "MCP batch requests are unsupported");
    if body["method"] != "tools/call" {
        return Ok(None);
    }
    let name = body["params"]["name"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("Missing MCP tool name"))?;
    if !["agent_start", "agent_get", "agent_update", "agent_cancel"].contains(&name) {
        return Ok(None);
    }
    anyhow::ensure!(
        body.get("id").is_some() && body["jsonrpc"] == "2.0",
        "Chief invocation requires an exact JSON-RPC request"
    );
    let arguments = body["params"]["arguments"]
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("Chief invocation requires typed arguments"))?
        .clone();
    Ok(Some(Call {
        id: body["id"].clone(),
        name: name.into(),
        arguments,
    }))
}

/// Studio's operation for each invocation tool.
fn operation(name: &str) -> &'static str {
    match name {
        "agent_start" => "chief.start",
        "agent_get" => "chief.get",
        "agent_update" => "chief.update",
        _ => "chief.cancel",
    }
}

/// A JSON-RPC tool result in the MCP invocation shape; failures are tool errors.
fn tool_result(id: Value, status: u16, body: Value) -> Value {
    let ok = (200..300).contains(&status);
    let structured = if ok {
        body
    } else {
        let message = body["error"]
            .as_str()
            .unwrap_or("Chief invocation failed.")
            .to_owned();
        json!({"error":{"code":-(i64::from(status)),"message":message}})
    };
    json!({"jsonrpc":"2.0","id":id,"result":{
        "content":[{"type":"text","text":structured.to_string()}],
        "structuredContent":structured,
        "isError":!ok,
    }})
}

async fn ask_chief(request: &ChannelRequest, call: Call) -> ChannelResponse {
    let answer = async {
        let access = FoundryAccess::configured()?;
        let auth = access
            .authenticate(request)
            .await
            .map_err(|_| anyhow::anyhow!("Chief invocation authorization unavailable"))?
            .ok_or_else(|| anyhow::anyhow!("Chief invocation authorization required"))?;
        access
            .operation(&auth, operation(&call.name), Value::Object(call.arguments))
            .await
    }
    .await;
    match answer {
        Ok((status, body)) => {
            ChannelResponse::json(http::StatusCode::OK, &tool_result(call.id, status, body))
        }
        Err(error) => denied(error),
    }
}

/// Auth and SDK parse the same unambiguous JSON. Reject duplicate keys at every
/// depth and batches before any admission, run metadata or transcript lookup.
struct StrictValue(Value);
impl<'de> Deserialize<'de> for StrictValue {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Strict;
        impl<'de> Visitor<'de> for Strict {
            type Value = StrictValue;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("JSON without duplicate object keys")
            }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
                Ok(StrictValue(json!(v)))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(StrictValue(json!(v)))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(StrictValue(json!(v)))
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
                Ok(StrictValue(json!(v)))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(StrictValue(json!(v)))
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(StrictValue(json!(v)))
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(StrictValue(Value::Null))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut result = Vec::new();
                while let Some(StrictValue(value)) = seq.next_element()? {
                    result.push(value);
                }
                Ok(StrictValue(Value::Array(result)))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut keys = HashSet::new();
                let mut result = serde_json::Map::new();
                while let Some(key) = map.next_key::<String>()? {
                    if !keys.insert(key.clone()) {
                        return Err(de::Error::custom("Duplicate MCP object key"));
                    }
                    let StrictValue(value) = map.next_value()?;
                    result.insert(key, value);
                }
                Ok(StrictValue(Value::Object(result)))
            }
        }
        deserializer.deserialize_any(Strict)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn request(body: &'static str) -> ChannelRequest {
        ChannelRequest::new(
            http::Method::POST,
            url::Url::parse("http://localhost/mcp").unwrap(),
        )
        .with_body(body)
    }
    #[test]
    fn rejects_ambiguous_requests_and_leaves_other_calls_to_the_sdk() {
        for body in [
            r#"[{"method":"tools/call"}]"#,
            r#"{"method":"tools/call","method":"ping"}"#,
            r#"{"method":"tools/call","params":{"name":"agent_get","arguments":{"invocationId":"one","invocationId":"two"}}}"#,
            r#"{"method":"tools/call","params":{"name":"agent_get","arguments":{"invocationId":"x"}}}"#,
        ] {
            assert!(lifecycle_call(&request(body)).is_err(), "{body}");
        }
        let other = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"system_workflow","arguments":{}}}"#;
        assert!(lifecycle_call(&request(other)).unwrap().is_none());
        let start = r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"agent_start","arguments":{"message":"hi","idempotencyKey":"k"}}}"#;
        let call = lifecycle_call(&request(start)).unwrap().unwrap();
        assert_eq!((call.id, operation(&call.name)), (json!(7), "chief.start"));
    }
    #[test]
    fn studio_answers_become_mcp_tool_results() {
        let ok = tool_result(
            json!(3),
            200,
            json!({"status":"working","invocationId":"i"}),
        );
        assert_eq!(ok["result"]["structuredContent"]["status"], "working");
        assert_eq!(ok["result"]["isError"], false);
        let refused = tool_result(json!(4), 409, json!({"error":"Not yet"}));
        assert_eq!(refused["result"]["isError"], true);
        assert_eq!(
            refused["result"]["structuredContent"]["error"]["message"],
            "Not yet"
        );
    }
}
