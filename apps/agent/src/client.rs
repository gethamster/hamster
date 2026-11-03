//! Private service transport. Every call revalidates its conversation in Studio.
use crate::contracts::ExecutionContext;
use adam_protocol::{AuthAttributeValue, SessionAuthContext};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// A definitive capability response, distinguished from an uncertain transport failure.
#[derive(Debug)]
pub struct CapabilityError {
    pub capability: String,
    pub status: reqwest::StatusCode,
    pub message: String,
}

impl std::fmt::Display for CapabilityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Studio {} {}: {}. Preserve the original operation ID when reconciling.",
            self.capability, self.status, self.message
        )
    }
}
impl std::error::Error for CapabilityError {}

/// This listener's immutable package affinity, never an organization-default or model choice.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RuntimeOwner {
    runtime_url: String,
    application_id: String,
    application_revision: String,
}

impl RuntimeOwner {
    pub(crate) fn configured() -> anyhow::Result<Self> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let options = if args.first().is_some_and(|arg| {
            matches!(
                arg.as_str(),
                "serve" | "worker" | "adam-worker" | "invoke" | "adam-invoke"
            )
        }) {
            adam::serve::ServeOptions::parse(&args[1..]).map_err(anyhow::Error::msg)?
        } else {
            adam::serve::ServeOptions::default()
        };
        let origin = options
            .public_url
            .or_else(|| std::env::var("ADAM_PUBLIC_URL").ok())
            .ok_or_else(|| anyhow::anyhow!("Native runtime owner origin is not configured"))?;
        Self::from_config(
            &origin,
            &crate::integration_config::var("ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON")?,
        )
    }

    fn from_config(origin: &str, execution: &str) -> anyhow::Result<Self> {
        let mut url = url::Url::parse(origin)?;
        anyhow::ensure!(
            matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "Invalid native runtime owner origin"
        );
        if !url.path().ends_with('/') {
            url.set_path(&format!("{}/", url.path()));
        }
        let entries: std::collections::BTreeMap<String, Value> = serde_json::from_str(execution)?;
        let revision = entries
            .values()
            .next()
            .and_then(|value| value["revision"].as_str())
            .filter(|revision| {
                !revision.is_empty()
                    && revision.len() <= 256
                    && !revision.chars().any(char::is_control)
            })
            .ok_or_else(|| anyhow::anyhow!("Native package revision is not configured"))?;
        anyhow::ensure!(
            entries
                .values()
                .all(|value| value["applicationId"] == "system-agent"
                    && value["revision"] == revision),
            "Native package revision configuration differs"
        );
        Ok(Self {
            runtime_url: url.to_string(),
            application_id: "system-agent".into(),
            application_revision: revision.into(),
        })
    }

    pub(crate) fn require_self(&self) -> anyhow::Result<()> {
        self.require_matches(&Self::configured()?)
    }

    fn require_matches(&self, listener: &Self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self == listener,
            "Native work belongs to a different runtime owner"
        );
        Ok(())
    }

    fn require_broker_result(&self, capability: &str, result: &Value) -> anyhow::Result<()> {
        let required = capability == "conversation.work"
            || (capability == "channel.admit" && result["accepted"] == true);
        match result.get("runtimeOwner") {
            Some(value) => serde_json::from_value::<Self>(value.clone())?.require_matches(self),
            None if required => anyhow::bail!("Native admission has no runtime owner"),
            None => Ok(()),
        }
    }

    fn broker_claims(&self, capability: &str, _now: u64) -> Value {
        json!({"capability":capability,"runtime_url":self.runtime_url,
            "application_id":self.application_id,"application_revision":self.application_revision})
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SessionLineage {
    root_session_id: String,
    parent_session_id: Option<String>,
    parent_call_id: Option<String>,
    specialist: Option<String>,
}

impl SessionLineage {
    fn derive(
        session: &str,
        parent: Option<&adam_protocol::SessionParent>,
        specialist: Option<&str>,
    ) -> anyhow::Result<Self> {
        let valid_id =
            |id: &str| !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control);
        anyhow::ensure!(valid_id(session), "Invalid session identity");
        match (parent, specialist) {
            (None, None) => Ok(Self {
                root_session_id: session.into(),
                parent_session_id: None,
                parent_call_id: None,
                specialist: None,
            }),
            (Some(parent), Some(name)) => {
                anyhow::ensure!(
                    matches!(
                        name,
                        "researcher"
                            | "signals-investigator"
                            | "product-author"
                            | "architect"
                            | "planner"
                            | "delivery-steward"
                            | "knowledge-curator"
                    ),
                    "Undeclared specialist"
                );
                anyhow::ensure!(
                    valid_id(&parent.root_session_id)
                        && valid_id(&parent.session_id)
                        && valid_id(&parent.call_id),
                    "Invalid native parent lineage"
                );
                anyhow::ensure!(
                    parent.root_session_id == parent.session_id && session != parent.session_id,
                    "Only directly declared specialist sessions are authorized"
                );
                Ok(Self {
                    root_session_id: parent.root_session_id.clone(),
                    parent_session_id: Some(parent.session_id.clone()),
                    parent_call_id: Some(parent.call_id.clone()),
                    specialist: Some(name.into()),
                })
            }
            _ => anyhow::bail!("Specialist identity requires exact native parent lineage"),
        }
    }
}

#[cfg(test)]
mod lineage_tests {
    use super::{SessionLineage, StudioClient};
    fn parent() -> adam_protocol::SessionParent {
        adam_protocol::SessionParent {
            call_id: "call-1".into(),
            root_session_id: "root".into(),
            session_id: "root".into(),
            turn: adam_protocol::SessionTurn {
                id: "turn-1".into(),
                sequence: 1,
            },
        }
    }
    #[test]
    fn declared_children_keep_the_exact_root_and_parent_call() {
        let lineage = SessionLineage::derive("child", Some(&parent()), Some("researcher")).unwrap();
        assert_eq!(lineage.root_session_id, "root");
        assert_eq!(lineage.parent_call_id.as_deref(), Some("call-1"));
        assert_eq!(lineage.specialist.as_deref(), Some("researcher"));
    }
    #[test]
    fn lineage_does_not_allow_arbitrary_or_nested_delegation() {
        for name in [None, Some("copied-worker"), Some("agent")] {
            assert!(SessionLineage::derive("child", Some(&parent()), name).is_err());
        }
        assert!(SessionLineage::derive("child", None, Some("researcher")).is_err());
        assert!(SessionLineage::derive("root", Some(&parent()), Some("researcher")).is_err());
        let nested = adam_protocol::SessionParent {
            session_id: "child".into(),
            ..parent()
        };
        assert!(SessionLineage::derive("grandchild", Some(&nested), Some("researcher")).is_err());
    }

    #[test]
    fn callback_cannot_replace_the_runtime_session_or_actor() {
        let auth = adam_protocol::SessionAuthContext {
            attributes: Default::default(),
            authenticator: "studio-service".into(),
            issuer: None,
            principal_id: "runtime-actor".into(),
            principal_type: "service".into(),
            subject: None,
        };
        assert!(StudioClient::from_managed_session(&auth, "actual", None).is_err());
        let mut context = adam::context::ContextContainer::new();
        context.set(&adam::context::SESSION_ID_KEY, "actual".to_string());
        context.set(&adam::context::AUTH_KEY, Some(auth.clone()));
        let context = adam::context::share(context);
        adam::context::with_context(&context, || {
            assert!(StudioClient::from_managed_session(&auth, "forged", None).is_err());
            let forged = adam_protocol::SessionAuthContext {
                principal_id: "forged-actor".into(),
                ..auth.clone()
            };
            assert!(StudioClient::from_managed_session(&forged, "actual", None).is_err());
        });
    }

    #[test]
    fn admitted_transport_rejects_changed_callback_scope() {
        use adam_protocol::{AuthAttributeValue, SessionAuthContext};
        let expected =
            system_identity::Principal::new("https://identity.example.test", "system").unwrap();
        let auth = SessionAuthContext {
            authenticator: "studio-service".into(),
            principal_type: "service".into(),
            issuer: Some(expected.issuer().into()),
            subject: Some(expected.subject().into()),
            principal_id: expected.gateway_subject(),
            attributes: [
                (
                    "studio_organization_id".into(),
                    AuthAttributeValue::One("org".into()),
                ),
                (
                    "studio_conversation_id".into(),
                    AuthAttributeValue::One("conversation".into()),
                ),
                (
                    "studio_actor_id".into(),
                    AuthAttributeValue::One("actor".into()),
                ),
            ]
            .into(),
        };
        let client = StudioClient {
            http: crate::client_transport::scoped().unwrap(),
            base: "http://localhost/".parse().unwrap(),
            organization: "org".into(),
            conversation: "conversation".into(),
            actor: "actor".into(),
            session: "session".into(),
            turn: None,
            lineage: SessionLineage::derive("session", None, None).unwrap(),
            external_grant: None,
        };
        client.verify_identity(&auth, "session", &expected).unwrap();
        assert!(
            client
                .verify_identity(&auth, "different-session", &expected)
                .is_err()
        );
        for key in [
            "studio_organization_id",
            "studio_conversation_id",
            "studio_actor_id",
            "studio_external_grant_id",
        ] {
            let mut changed = auth.clone();
            changed
                .attributes
                .insert(key.into(), AuthAttributeValue::One("different".into()));
            assert!(
                client
                    .verify_identity(&changed, "session", &expected)
                    .is_err(),
                "{key}"
            );
        }
        let changed = SessionAuthContext {
            subject: Some("different".into()),
            ..auth
        };
        assert!(
            client
                .verify_identity(&changed, "session", &expected)
                .is_err()
        );
    }
}

#[derive(Clone)]
pub struct StudioClient {
    http: reqwest::Client,
    base: url::Url,
    organization: String,
    conversation: String,
    actor: String,
    session: String,
    turn: Option<String>,
    lineage: SessionLineage,
    external_grant: Option<String>,
}

#[derive(Serialize)]
struct Assertion<'a> {
    organization_id: &'a str,
    conversation_id: &'a str,
    actor_id: &'a str,
    session_id: &'a str,
    root_session_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_session_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_call_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    specialist: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    external_grant_id: Option<&'a str>,
}

impl StudioClient {
    /// Trusted transport metadata for private broker calls, never a model tool input.
    pub fn broker_scope(&self) -> Value {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Scope<'a> {
            organization_id: &'a str,
            conversation_id: &'a str,
            actor_id: &'a str,
            session_id: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            external_grant_id: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            root_session_id: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            parent_session_id: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            parent_call_id: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            specialist: Option<&'a str>,
        }
        serde_json::to_value(Scope {
            organization_id: &self.organization,
            conversation_id: &self.conversation,
            actor_id: &self.actor,
            session_id: &self.session,
            external_grant_id: self.external_grant.as_deref(),
            root_session_id: self
                .lineage
                .specialist
                .as_ref()
                .map(|_| self.lineage.root_session_id.as_str()),
            parent_session_id: self.lineage.parent_session_id.as_deref(),
            parent_call_id: self.lineage.parent_call_id.as_deref(),
            specialist: self.lineage.specialist.as_deref(),
        })
        .expect("String-only broker scope is serializable")
    }
    /// Construct only from Adam's callback-owned SessionInfo, never deserialized model input.
    /// Dynamic resolver callbacks do not carry ambient context in the pinned runtime.
    pub fn from_callback_session(
        session: &adam::SessionInfo,
        specialist: Option<&str>,
    ) -> anyhow::Result<Self> {
        let auth = session
            .auth
            .current
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Verified Studio callback identity is required"))?;
        let lineage = SessionLineage::derive(&session.id, session.parent.as_ref(), specialist)?;
        let canonical = Self::canonical_auth_for_root(auth, &lineage.root_session_id)?;
        Ok(Self {
            lineage,
            turn: Some(session.turn.id.clone()),
            ..Self::from_session(&canonical, &session.id)?
        })
    }

    /// Use only within a native Adam callback. The model never supplies lineage.
    pub fn from_managed_session(
        auth: &SessionAuthContext,
        session_id: &str,
        specialist: Option<&str>,
    ) -> anyhow::Result<Self> {
        let runtime_id = adam::context::require_context(&adam::context::SESSION_ID_KEY)?;
        let runtime_auth = adam::context::require_context(&adam::context::AUTH_KEY)?;
        anyhow::ensure!(
            runtime_id == session_id && runtime_auth.as_ref() == Some(auth),
            "Managed session identity does not match the callback"
        );
        let parent = adam::context::get_context(&adam::context::PARENT_SESSION_KEY)?;
        let lineage = SessionLineage::derive(session_id, parent.as_ref(), specialist)?;
        let canonical = Self::canonical_auth_for_root(auth, &lineage.root_session_id)?;
        Ok(Self {
            lineage,
            turn: adam::context::get_context(&adam::context::SESSION_KEY)?
                .map(|session| session.turn.id),
            ..Self::from_session(&canonical, session_id)?
        })
    }
    /// Channel and schedule broker; this is never exposed as a model tool.
    pub async fn broker_execute(capability: &str, arguments: Value) -> anyhow::Result<Value> {
        // Admission, delivery and lifecycle stay with System outside the thread sandbox.
        anyhow::ensure!(
            !crate::minion::active(),
            "Thread minions have no broker authority"
        );
        anyhow::ensure!(
            matches!(
                capability,
                "conversation.work"
                    | "channel.admit"
                    | "channel.email.stage"
                    | "channel.email.ready"
                    | "channel.dispatching"
                    | "channel.ingress"
                    | "channel.reconcile"
                    | "channel.context"
                    | "channel.bind"
                    | "channel.cursor"
                    | "channel.reject"
                    | "channel.deliveries"
                    | "channel.authorize"
                    | "channel.reply"
                    | "channel.pending"
                    | "notification.bind"
                    | "notification.claim"
                    | "notification.authorize"
                    | "notification.complete"
                    | "notification.lookup"
                    | "notification.reply"
                    | "invocation.transport"
                    | "invocation.claim"
                    | "invocation.bind"
                    | "invocation.recover"
                    | "invocation.dispatching"
                    | "invocation.execute"
                    | "invocation.reconcile"
                    | "invocation.observe"
                    | "invocation.status"
                    | "invocation.cancellations"
                    | "invocation.cancelled"
                    | "invocation.completions"
                    | "invocation.dispatched"
                    | "budget.policy"
                    | "budget.reserve"
                    | "budget.settle"
                    | "routine.claim"
                    | "routine.bind"
                    | "routine.complete"
                    | "signals.ingest"
                    | "event.enqueue"
                    | "event.lease"
                    | "event.complete"
            ),
            "Unknown broker capability"
        );
        let (signer, principal) = crate::session_proof::sender()?;
        let mut base = url::Url::parse(&crate::integration_config::var("ADAM_STUDIO_TOOLS_URL")?)?;
        let local = std::env::var("ADAM_LOCAL_MODE").ok().as_deref() == Some("loopback-compose");
        let private = base.scheme() == "http"
            && base.host_str().is_some_and(|h| {
                matches!(h, "localhost" | "127.0.0.1" | "[::1]")
                    || (local && h == "host.docker.internal")
                    || h.ends_with(".svc.cluster.local")
            });
        anyhow::ensure!(
            (base.scheme() == "https" || private)
                && base.username().is_empty()
                && base.password().is_none()
                && base.path() == "/"
                && base.query().is_none()
                && base.fragment().is_none(),
            "Invalid broker URL"
        );
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs();
        let owner = RuntimeOwner::configured()?;
        let token = signer.sign(
            &principal,
            "studio-broker",
            owner.broker_claims(capability, now),
            now,
        )?;
        base.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("Invalid broker URL"))?
            .pop_if_empty()
            .extend(["internal", "agent", "broker"]);
        let response = crate::client_transport::broker()?
            .post(base)
            .bearer_auth(
                crate::integration_config::service_identity()?
                    .bearer()
                    .await?,
            )
            .header("x-system-broker-assertion", token)
            .json(&json!({"capability":capability,"arguments":arguments}))
            .send()
            .await?;
        let status = response.status();
        let result: Value = response.json().await?;
        anyhow::ensure!(
            status.is_success(),
            "Studio broker denied or unavailable ({status}); reconcile the original event identity"
        );
        owner.require_broker_result(capability, &result)?;
        Ok(result)
    }

    fn canonical_auth_for_root(
        auth: &SessionAuthContext,
        root: &str,
    ) -> anyhow::Result<SessionAuthContext> {
        if auth.authenticator == "external-agent" {
            crate::external_native::canonical_auth(auth, root)
        } else {
            Ok(auth.clone())
        }
    }
    pub(crate) fn canonical_auth(
        &self,
        auth: &SessionAuthContext,
    ) -> anyhow::Result<SessionAuthContext> {
        Self::canonical_auth_for_root(auth, &self.lineage.root_session_id)
    }

    /// Match the current callback to this admitted transport. The destination
    /// capability still performs fresh server-side authorization on every call.
    pub(crate) fn verify_callback_identity(
        &self,
        auth: &SessionAuthContext,
        session: &str,
    ) -> anyhow::Result<()> {
        let auth = self.canonical_auth(auth)?;
        let (_, expected) = crate::session_proof::receiver()?;
        self.verify_identity(&auth, session, &expected)
    }

    fn verify_identity(
        &self,
        auth: &SessionAuthContext,
        session: &str,
        expected: &system_identity::Principal,
    ) -> anyhow::Result<()> {
        let matches = |name: &str, value: &str| matches!(auth.attributes.get(name), Some(AuthAttributeValue::One(actual)) if actual == value);
        anyhow::ensure!(
            session == self.session
                && crate::session_proof::authenticated_principal(auth)? == *expected
                && matches("studio_organization_id", &self.organization)
                && matches("studio_conversation_id", &self.conversation)
                && matches("studio_actor_id", &self.actor)
                && match (
                    auth.attributes.get("studio_external_grant_id"),
                    self.external_grant.as_deref()
                ) {
                    (None, None) => true,
                    (Some(AuthAttributeValue::One(actual)), Some(expected)) => actual == expected,
                    _ => false,
                },
            "Callback identity does not match the admitted transport"
        );
        Ok(())
    }
    pub fn from_session(auth: &SessionAuthContext, session_id: &str) -> anyhow::Result<Self> {
        let canonical = Self::canonical_auth_for_root(auth, session_id)?;
        let auth = &canonical;
        let (_, principal) = crate::session_proof::receiver()?;
        anyhow::ensure!(
            auth.authenticator == "studio-service"
                && auth.principal_type == "service"
                && auth.issuer.as_deref() == Some(principal.issuer())
                && auth.subject.as_deref() == Some(principal.subject()),
            "Verified Studio identity is required"
        );
        let attribute = |name: &str| match auth.attributes.get(name) {
            Some(AuthAttributeValue::One(value)) if !value.is_empty() => Ok(value.clone()),
            _ => Err(anyhow::anyhow!(
                "Verified conversation scope is unavailable"
            )),
        };
        let organization = attribute("studio_organization_id")?;
        let conversation = attribute("studio_conversation_id")?;
        let actor = attribute("studio_actor_id")?;
        for value in [&organization, &conversation, &actor] {
            uuid::Uuid::parse_str(value)?;
        }
        anyhow::ensure!(
            auth.principal_id == principal.gateway_subject(),
            "Invalid conversation principal"
        );
        anyhow::ensure!(
            !session_id.is_empty() && session_id.len() <= 256,
            "Invalid session identity"
        );
        let base = url::Url::parse(&crate::integration_config::var("ADAM_STUDIO_TOOLS_URL")?)?;
        let local = std::env::var("ADAM_LOCAL_MODE").ok().as_deref() == Some("loopback-compose");
        let private = base.scheme() == "http"
            && base.host_str().is_some_and(|host| {
                matches!(host, "localhost" | "127.0.0.1" | "[::1]")
                    || (local && host == "host.docker.internal")
                    || host.ends_with(".svc.cluster.local")
            });
        anyhow::ensure!(
            (base.scheme() == "https" || private)
                && base.username().is_empty()
                && base.password().is_none()
                && base.path() == "/"
                && base.query().is_none()
                && base.fragment().is_none(),
            "Invalid Studio service URL"
        );
        let external_grant = match auth.attributes.get("studio_external_grant_id") {
            Some(AuthAttributeValue::One(value)) => {
                uuid::Uuid::parse_str(value)?;
                Some(value.clone())
            }
            None => None,
            _ => anyhow::bail!("Invalid external grant identity"),
        };
        Ok(Self {
            http: crate::client_transport::scoped()?,
            base,
            organization,
            conversation,
            actor,
            session: session_id.into(),
            turn: None,
            lineage: SessionLineage::derive(session_id, None, None)?,
            external_grant,
        })
    }

    pub(crate) async fn register_specialist(&self) -> anyhow::Result<()> {
        if self.lineage.specialist.is_some() {
            // Registration is idempotent for this exact native parent call.
            // Studio must reject retired handles rather than recreating them.
            self.execute("specialist.register", json!({})).await?;
        }
        Ok(())
    }

    pub async fn context(&self) -> anyhow::Result<ExecutionContext> {
        self.register_specialist().await?;
        Ok(serde_json::from_value(
            self.execute("context", json!({})).await?,
        )?)
    }

    pub async fn execute(&self, capability: &str, arguments: Value) -> anyhow::Result<Value> {
        anyhow::ensure!(
            !capability.is_empty() && capability.len() <= 100,
            "Invalid capability"
        );
        let started = std::time::Instant::now();
        let call_id = uuid::Uuid::new_v4();
        let result = self
            .execute_inner(capability, arguments, call_id, started)
            .await;
        tracing::info!(target: "system_timing", phase="studio_complete", %call_id,
            session_id=%self.session, turn_id=self.turn.as_deref().unwrap_or(""),
            conversation_id=%self.conversation, capability,
            elapsed_ms=started.elapsed().as_secs_f64()*1000.0, success=result.is_ok());
        result
    }

    async fn execute_inner(
        &self,
        capability: &str,
        arguments: Value,
        call_id: uuid::Uuid,
        started: std::time::Instant,
    ) -> anyhow::Result<Value> {
        let (signer, principal) = crate::session_proof::sender()?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs();
        let assertion = Assertion {
            organization_id: &self.organization,
            conversation_id: &self.conversation,
            actor_id: &self.actor,
            session_id: &self.session,
            root_session_id: &self.lineage.root_session_id,
            parent_session_id: self.lineage.parent_session_id.as_deref(),
            parent_call_id: self.lineage.parent_call_id.as_deref(),
            specialist: self.lineage.specialist.as_deref(),
            external_grant_id: self.external_grant.as_deref(),
        };
        let token = signer.sign(&principal, "studio-tools", &assertion, now)?;
        let mut endpoint = self.base.clone();
        endpoint
            .path_segments_mut()
            .map_err(|_| anyhow::anyhow!("Invalid service URL"))?
            .pop_if_empty()
            .extend([
                "internal",
                "agent",
                "conversations",
                &self.conversation,
                "operations",
            ]);
        let mut request = self
            .http
            .post(endpoint)
            .header("x-adam-tool-assertion", token);
        if let Some(binding) = crate::minion::binding()? {
            // Selects System's per-generation key; the binding grants nothing by itself.
            request = request.header(
                crate::minion::BINDING_HEADER,
                binding.binding_id.to_string(),
            );
        } else {
            request = request.bearer_auth(
                crate::integration_config::service_identity()?
                    .bearer()
                    .await?,
            );
        }
        let response = request
            .json(&json!({"capability":capability,"arguments":arguments}))
            .send()
            .await?;
        let status = response.status();
        tracing::info!(target: "system_timing", phase="studio_headers", %call_id,
            session_id=%self.session, turn_id=self.turn.as_deref().unwrap_or(""),
            conversation_id=%self.conversation, capability,
            elapsed_ms=started.elapsed().as_secs_f64()*1000.0, status=status.as_u16());
        let bytes = response.bytes().await?;
        anyhow::ensure!(
            bytes.len() <= 2 * 1024 * 1024,
            "Capability response exceeded context limit"
        );
        let result: Value = serde_json::from_slice(&bytes)?;
        if !status.is_success() {
            let message = result
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("Capability was denied or unavailable");
            return Err(CapabilityError {
                capability: capability.to_owned(),
                status,
                message: message.to_owned(),
            }
            .into());
        }
        Ok(result)
    }
}

#[cfg(test)]
mod runtime_affinity_tests {
    use super::RuntimeOwner;
    use serde_json::json;

    fn listener(origin: &str, revision: &str) -> RuntimeOwner {
        RuntimeOwner::from_config(
            origin,
            &json!({
                "synthetic-org": {"applicationId":"system-agent","revision":revision},
            })
            .to_string(),
        )
        .unwrap()
    }

    #[test]
    fn retained_owner_and_new_listener_are_never_interchangeable() {
        let retained = listener("http://localhost:17511", "package-a");
        let new = listener("http://localhost:17521/", "package-b");
        let returned: RuntimeOwner = serde_json::from_value(json!({
            "runtimeUrl":"http://localhost:17511/","applicationId":"system-agent",
            "applicationRevision":"package-a",
        }))
        .unwrap();
        assert!(returned.require_matches(&retained).is_ok());
        assert!(returned.require_matches(&new).is_err());
        assert!(
            listener("http://localhost:17511", "package-b")
                .require_matches(&retained)
                .is_err()
        );
        assert!(
            listener("http://localhost:17521", "package-a")
                .require_matches(&retained)
                .is_err()
        );
        assert!(serde_json::from_value::<RuntimeOwner>(json!({})).is_err());
        assert!(
            serde_json::from_value::<RuntimeOwner>(json!({
                "runtimeUrl":"http://localhost:17511/","applicationId":"system-agent",
                "applicationRevision":"package-a","actorId":"forged",
            }))
            .is_err()
        );
    }

    #[test]
    fn admission_cannot_create_or_resume_without_exact_returned_owner() {
        let retained = listener("http://localhost:17511", "package-a");
        let new = listener("http://localhost:17521", "package-b");
        let accepted = json!({"accepted":true,"runtimeOwner":retained});
        assert!(
            retained
                .require_broker_result("channel.admit", &accepted)
                .is_ok()
        );
        assert!(
            new.require_broker_result("channel.admit", &accepted)
                .is_err()
        );
        assert!(
            new.require_broker_result("conversation.work", &accepted)
                .is_err()
        );
        assert!(
            new.require_broker_result("invocation.status", &accepted)
                .is_err()
        );
        assert!(
            retained
                .require_broker_result("channel.admit", &json!({"accepted":true}))
                .is_err()
        );
        assert!(
            retained
                .require_broker_result("conversation.work", &json!({"auth":{}}))
                .is_err()
        );
        assert!(
            retained
                .require_broker_result("channel.admit", &json!({"accepted":false}))
                .is_ok()
        );
        assert!(
            new.require_broker_result("conversation.work", &json!({"runtimeOwner":new}))
                .is_ok()
        );
    }

    #[test]
    fn broker_owner_claims_are_signed_and_independent_of_model_arguments() {
        let owner = listener("http://localhost:17511", "package-a");
        let key = "synthetic-signature-fixture-only-not-a-runtime-secret";
        let signer = system_identity::proof::SigningKey::derive(key, "agent-to-system").unwrap();
        let principal =
            system_identity::Principal::new("https://identity.example", "runtime").unwrap();
        let token = signer
            .sign(
                &principal,
                "studio-broker",
                owner.broker_claims("invocation.claim", 100),
                100,
            )
            .unwrap();
        let decoded: serde_json::Value = system_identity::proof::verify(
            &token,
            &signer.public_key(),
            &principal,
            "studio-broker",
            100,
        )
        .unwrap();
        assert_eq!(decoded["runtime_url"], "http://localhost:17511/");
        assert_eq!(decoded["application_id"], "system-agent");
        assert_eq!(decoded["application_revision"], "package-a");
        assert_eq!(decoded["capability"], "invocation.claim");
        assert!(decoded.get("arguments").is_none());
        assert!(
            RuntimeOwner::from_config(
                "http://localhost:17511/",
                &json!({
                    "one":{"applicationId":"system-agent","revision":"package-a"},
                    "two":{"applicationId":"system-agent","revision":"package-b"},
                })
                .to_string()
            )
            .is_err()
        );
    }
}
