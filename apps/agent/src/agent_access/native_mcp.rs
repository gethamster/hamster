//! Guard public SDK invocation operations before its persisted-output reads.
use super::StudioAccess;
use adam::channel::ChannelMethod;
use adam::channel::{
    compiled_channel::{Channel, CompiledChannel},
    http::{ChannelRequest, ChannelResponse, ResponseBody},
    invocation::{InvocationRunError, idempotent_invocation_run_id, prepare_invocation_metadata},
    route_context::{RouteChannelName, RouteInvocationRuns},
    routes::{HttpRouteDefinition, RouteDefinition, RouteHandlerArgs, route_handler},
};
use adam_protocol::{AuthAttributeValue, SessionAuthContext, UserContent};
use futures::StreamExt;
use serde::{
    Deserialize,
    de::{self, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Value, json};
use std::{collections::HashSet, fmt, sync::Arc};

/// Keep SDK routing, OAuth metadata, schemas and owning execution unchanged.
/// The authored wrapper adds only a live owner check before native tool calls.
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
                            let authority = match preflight(&request, &args).await {
                                Ok(authority) => authority,
                                Err(error) => return Ok(denied(error)),
                            };
                            let publication_request = request.clone();
                            let response = original(request, args).await?;
                            match authority {
                                Some(authority) => {
                                    publish(response, publication_request, authority).await
                                }
                                None => Ok(response),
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

fn denied(error: anyhow::Error) -> ChannelResponse {
    ChannelResponse::json(
        http::StatusCode::FORBIDDEN,
        &json!({"error":error.to_string()}),
    )
}

struct Authority {
    root: String,
    grant: String,
    revision: String,
    access: StudioAccess,
}

/// SDK80c executes MCP calls lazily in the SSE body, after the route returns.
/// Revalidate after each awaited chunk and before exposing any of its bytes.
async fn publish(
    mut response: ChannelResponse,
    request: ChannelRequest,
    authority: Authority,
) -> Result<ChannelResponse, adam::channel::BoxError> {
    match response.body {
        ResponseBody::Bytes(_) => {
            if let Err(error) = authority.revalidate(&request).await {
                return Ok(denied(error));
            }
        }
        ResponseBody::Stream(stream) => {
            response.body = ResponseBody::Stream(Box::pin(futures::stream::try_unfold(
                (stream, authority, request),
                |(mut stream, authority, request)| async move {
                    // The owning SDK invocation is lazy: do not poll it with
                    // authority that expired after the route was constructed.
                    authority.revalidate(&request).await?;
                    match stream.next().await {
                        Some(chunk) => {
                            let chunk = chunk?;
                            authority.revalidate(&request).await?;
                            Ok(Some((chunk, (stream, authority, request))))
                        }
                        None => Ok(None),
                    }
                },
            )));
        }
    }
    Ok(response)
}
impl Authority {
    async fn revalidate(&self, request: &ChannelRequest) -> anyhow::Result<()> {
        let auth = authenticate(&self.access, request).await?;
        anyhow::ensure!(
            grant(&auth)? == self.grant,
            "Native grant changed before publication"
        );
        let revision = configured_revision(&auth)?;
        anyhow::ensure!(
            revision == self.revision,
            "Native runtime changed before publication"
        );
        check_existing(&self.access, &self.grant, &self.root, &revision).await
    }
}

async fn authenticate(
    access: &StudioAccess,
    request: &ChannelRequest,
) -> anyhow::Result<SessionAuthContext> {
    access
        .authenticate(request)
        .await
        .map_err(|_| anyhow::anyhow!("Native lifecycle authorization unavailable"))?
        .ok_or_else(|| anyhow::anyhow!("Native lifecycle authorization required"))
}

fn grant(auth: &SessionAuthContext) -> anyhow::Result<&str> {
    match auth.attributes.get("agent_connection_id") {
        Some(AuthAttributeValue::One(grant)) => Ok(grant),
        _ => anyhow::bail!("Exact native grant unavailable"),
    }
}

/// This process's installation-supplied mapping is the same authority used by
/// external_native::admit_root and signed Studio conversation authentication.
/// Neither MCP arguments nor a lifecycle result may choose this revision.
#[allow(clippy::disallowed_methods)] // Installation configuration, outside durable workflow bodies.
fn configured_revision(auth: &SessionAuthContext) -> anyhow::Result<String> {
    let organization = match auth.attributes.get("browser_tenant_id") {
        Some(AuthAttributeValue::One(organization)) => organization,
        _ => anyhow::bail!("Verified native organization unavailable"),
    };
    revision_from_config(
        &crate::integration_config::var("ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON")?,
        organization,
    )
}

fn revision_from_config(config: &str, organization: &str) -> anyhow::Result<String> {
    anyhow::ensure!(
        config.len() <= adam::channels::mcp::MCP_REQUEST_BODY_MAX_BYTES,
        "Native runtime configuration exceeds its bound"
    );
    let StrictValue(config) = serde_json::from_str::<StrictValue>(config)?;
    let runtime = &config[organization];
    anyhow::ensure!(
        runtime["applicationId"] == "system-agent",
        "Native organization runtime is not configured"
    );
    let revision = runtime["revision"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("Native organization revision unavailable"))?;
    anyhow::ensure!(
        !revision.trim().is_empty()
            && revision.len() <= 256
            && !revision.chars().any(char::is_control),
        "Invalid native organization revision"
    );
    Ok(revision.into())
}

async fn check_existing(
    access: &StudioAccess,
    grant: &str,
    root: &str,
    revision: &str,
) -> anyhow::Result<()> {
    let (status, response) = access
        .private_operation(
            "internal/agent/external-native/lifecycle",
            json!({"grantId":grant,"rootSessionId":root}),
        )
        .await?;
    validate_existing(status, &response, grant, root, revision)
}

fn validate_existing(
    status: u16,
    response: &Value,
    grant: &str,
    root: &str,
    revision: &str,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        status == 200
            && response["grant"]["id"] == grant
            && response["rootSessionId"] == root
            && response["applicationRevision"] == revision
            && response["conversationId"].as_str().is_some(),
        "Studio denied exact native root authority"
    );
    Ok(())
}

struct Call {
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
    // A lifecycle notification is unverifiable and cannot admit a native root.
    anyhow::ensure!(
        body.get("id").is_some() && body["jsonrpc"] == "2.0",
        "Native lifecycle requires an exact JSON-RPC request"
    );
    let arguments = body["params"]["arguments"]
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("Native lifecycle requires typed arguments"))?
        .clone();
    Ok(Some(Call {
        name: name.into(),
        arguments,
    }))
}

fn root(call: &Call, auth: &SessionAuthContext, channel: &str) -> anyhow::Result<String> {
    if call.name == "agent_start" {
        anyhow::ensure!(
            call.arguments
                .keys()
                .all(|key| ["message", "outputSchema", "idempotencyKey"].contains(&key.as_str())),
            "Unknown native start arguments"
        );
        let message = call
            .arguments
            .get("message")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("Native start requires a message"))?;
        let key = call
            .arguments
            .get("idempotencyKey")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("Native start requires a stable idempotencyKey"))?;
        let schema = call
            .arguments
            .get("outputSchema")
            .map(|schema| {
                schema
                    .as_object()
                    .ok_or_else(|| anyhow::anyhow!("Invalid output schema"))
            })
            .transpose()?;
        let metadata = prepare_invocation_metadata(
            Some(auth),
            &UserContent::text(message),
            schema,
            Some(key),
        )?;
        let token = adam::channel::channel_address::namespace_continuation_token(
            channel,
            &metadata.continuation_token,
        );
        Ok(idempotent_invocation_run_id(&token))
    } else {
        let allowed = if call.name == "agent_update" {
            &["invocationId", "responses"][..]
        } else {
            &["invocationId"][..]
        };
        anyhow::ensure!(
            call.arguments
                .keys()
                .all(|key| allowed.contains(&key.as_str())),
            "Unknown native lifecycle arguments"
        );
        let id = call
            .arguments
            .get("invocationId")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("Missing native invocation identity"))?;
        anyhow::ensure!(
            !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control),
            "Invalid native invocation identity"
        );
        Ok(id.into())
    }
}

async fn preflight(
    request: &ChannelRequest,
    args: &RouteHandlerArgs,
) -> anyhow::Result<Option<Authority>> {
    let Some(call) = lifecycle_call(request)? else {
        return Ok(None);
    };
    let access = StudioAccess::configured()?;
    let auth = authenticate(&access, request).await?;
    let revision = configured_revision(&auth)?;
    let channel = args
        .extensions
        .get::<RouteChannelName>()
        .ok_or_else(|| anyhow::anyhow!("Host route identity unavailable"))?;
    anyhow::ensure!(channel.0 == "mcp", "Native route channel mismatch");
    let root = root(&call, &auth, &channel.0)?;
    let grant = grant(&auth)?;
    let body = json!({"grantId":grant,"rootSessionId":root});
    let (status, response) = access
        .private_operation("internal/agent/external-native/lifecycle", body.clone())
        .await?;
    if status == 404 && call.name == "agent_start" {
        let runs = args
            .extensions
            .get::<RouteInvocationRuns>()
            .ok_or_else(|| anyhow::anyhow!("Owning native run metadata unavailable"))?;
        match runs.0.get(&root).await {
            Err(InvocationRunError::NotFound(_)) => {}
            // Existing or expired generic roots are never retroactively admitted.
            _ => anyhow::bail!("Existing native root lacks its exact Studio binding"),
        }
        crate::external_native::admit_root(&auth, &root).await?;
        check_existing(&access, grant, &root, &revision).await?;
    } else {
        validate_existing(status, &response, grant, &root, &revision)?;
    }
    Ok(Some(Authority {
        root,
        grant: grant.into(),
        revision,
        access,
    }))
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
    #[test]
    fn native_lifecycle_stays_on_originating_revision() {
        let org = uuid::Uuid::new_v4().to_string();
        let grant = uuid::Uuid::new_v4().to_string();
        let config =
            json!({&org:{"applicationId":"system-agent","revision":"original-qualified-revision"}})
                .to_string();
        let revision = revision_from_config(&config, &org).unwrap();
        let response = json!({"grant":{"id":grant},"rootSessionId":"original-root","conversationId":uuid::Uuid::new_v4(),"applicationRevision":"original-qualified-revision"});
        assert!(validate_existing(200, &response, &grant, "original-root", &revision).is_ok());
        // Repointing MCP to the next configured revision cannot execute, replay
        // or publish output belonging to the original root.
        assert!(
            validate_existing(
                200,
                &response,
                &grant,
                "original-root",
                "next-qualified-revision"
            )
            .is_err()
        );
        let mut missing = response.clone();
        missing
            .as_object_mut()
            .unwrap()
            .remove("applicationRevision");
        assert!(validate_existing(200, &missing, &grant, "original-root", &revision).is_err());
        assert!(revision_from_config("{}", &org).is_err());
        assert!(
            revision_from_config(
                &json!({&org:{"applicationId":"branch-agent","revision":revision}}).to_string(),
                &org
            )
            .is_err()
        );
    }
    #[test]
    fn native_preflight_rejects_ambiguous_requests_and_unkeyed_start() {
        for body in [
            r#"[{"method":"tools/call"}]"#,
            r#"{"method":"tools/call","method":"ping"}"#,
            r#"{"method":"tools/call","params":{"name":"agent_get","arguments":{"invocationId":"one","invocationId":"two"}}}"#,
        ] {
            let request = ChannelRequest::new(
                http::Method::POST,
                url::Url::parse("http://localhost/eve/v1/mcp").unwrap(),
            )
            .with_body(body);
            assert!(lifecycle_call(&request).is_err());
        }
        let auth = SessionAuthContext {
            authenticator: "external-agent".into(),
            principal_type: "user".into(),
            principal_id: "member".into(),
            subject: Some("member".into()),
            issuer: None,
            attributes: Default::default(),
        };
        let call = Call {
            name: "agent_start".into(),
            arguments: json!({"message":"work"}).as_object().unwrap().clone(),
        };
        assert!(root(&call, &auth, "mcp").is_err());
    }
}
