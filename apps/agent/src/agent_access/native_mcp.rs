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

/// Keep SDK routing, OAuth metadata and the named System tools. The SDK always mounts
/// its generic `agent_*` invocation tools, which would run an agent in this front door;
/// they are hidden from `tools/list` and refused, so the Discovery agent only ever runs
/// in the team workspace (through `discovery_ask`).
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
                            match screen(&request).await {
                                Ok(Screen::Pass) => original(request, args).await,
                                Ok(Screen::Answer(body)) => {
                                    Ok(ChannelResponse::json(http::StatusCode::OK, &body))
                                }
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

enum Screen {
    Pass,
    Answer(Value),
}

const HIDDEN: [&str; 4] = ["agent_start", "agent_get", "agent_update", "agent_cancel"];

/// Unambiguous JSON only; `tools/list` is answered here and hidden tools are refused.
/// Authentication still applies: a list without verified access falls through to the SDK,
/// which answers it with its usual challenge.
async fn screen(request: &ChannelRequest) -> anyhow::Result<Screen> {
    anyhow::ensure!(
        request.body.len() <= adam::channels::mcp::MCP_REQUEST_BODY_MAX_BYTES,
        "MCP request exceeds its bound"
    );
    let StrictValue(body) = serde_json::from_slice::<StrictValue>(&request.body)?;
    anyhow::ensure!(body.is_object(), "MCP batch requests are unsupported");
    let id = body.get("id").cloned().unwrap_or(Value::Null);
    match body["method"].as_str() {
        Some("tools/call")
            if body["params"]["name"]
                .as_str()
                .is_some_and(|name| HIDDEN.contains(&name)) =>
        {
            Ok(Screen::Answer(
                json!({"jsonrpc":"2.0","id":id,"error":{"code":-32602,"message":"Unknown tool. Ask the Discovery agent with discovery_ask."}}),
            ))
        }
        Some("tools/list") if authenticated(request).await => Ok(Screen::Answer(
            json!({"jsonrpc":"2.0","id":id,"result":{"tools":crate::mcp_tools::definitions()}}),
        )),
        _ => Ok(Screen::Pass),
    }
}

/// Only a caller with a live grant gets the list from here.
async fn authenticated(request: &ChannelRequest) -> bool {
    match FoundryAccess::configured() {
        Ok(access) => matches!(access.authenticate(request).await, Ok(Some(_))),
        Err(_) => false,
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
    #[tokio::test]
    async fn hides_generic_invocation_tools_and_rejects_ambiguous_json() {
        for body in [
            r#"[{"method":"tools/call"}]"#,
            r#"{"method":"tools/call","method":"ping"}"#,
        ] {
            assert!(screen(&request(body)).await.is_err(), "{body}");
        }
        let hidden = r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"agent_start","arguments":{"message":"x"}}}"#;
        match screen(&request(hidden)).await.unwrap() {
            Screen::Answer(body) => {
                assert_eq!(body["id"], 5);
                assert_eq!(body["error"]["code"], -32602);
            }
            Screen::Pass => panic!("agent_start must not reach the SDK"),
        }
        let named = r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"knowledge_search","arguments":{"query":"x"}}}"#;
        assert!(matches!(
            screen(&request(named)).await.unwrap(),
            Screen::Pass
        ));
        // Without verified access the list is left to the SDK's authentication.
        let list = r#"{"jsonrpc":"2.0","id":7,"method":"tools/list"}"#;
        assert!(matches!(
            screen(&request(list)).await.unwrap(),
            Screen::Pass
        ));
    }
}
