//! Private service transport. Every call revalidates its conversation in Studio.
use crate::contracts::ExecutionContext;
use adam_protocol::{AuthAttributeValue, SessionAuthContext};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use system_identity::RUNTIME_CAPABILITIES;
use system_service_lifecycle::wait::{self, Call, Failed, Reach, Wait};

/// A definitive capability response, distinguished from an uncertain transport failure.
#[derive(Debug)]
pub struct CapabilityError {
    pub capability: String,
    pub status: reqwest::StatusCode,
    pub message: String,
    pub code: Option<String>,
    pub retryable: Option<bool>,
}

impl std::fmt::Display for CapabilityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = self.message.trim_end_matches('.');
        write!(f, "Studio {} {}: {message}.", self.capability, self.status)?;
        // Only a write has an operation to reconcile. On a refused read the advice sent the
        // model back to the same call.
        if self.writes() {
            f.write_str(" Preserve the original operation ID when reconciling.")?;
        }
        Ok(())
    }
}
impl std::error::Error for CapabilityError {}

/// Studio's codes for a tool call it refused, kept for telemetry
/// (`telemetry::failures::code`). Any other code of a non-admission call is dropped.
const TOOL_REASONS: [&str; 4] = [
    "project_unclear",
    "search_query_missing",
    "search_query_too_long",
    "verdict_contract_incomplete",
];

/// Studio's code when no model fits a key this thread's sandbox holds, on `model.selection`
/// alone (`ModelRefusal::ThreadHasNoModel`). The turn fails with Studio's sentence.
pub(crate) const THREAD_HAS_NO_MODEL: &str = "thread_has_no_model";

/// The message of an answer without words: a relay gives it when Studio's own is lost.
const NO_WORDS: &str = "Capability was denied or unavailable";

/// What a refusal with a next step tells the model. The text is for it alone.
const NEXT_STEP: &str = " Tell the person this refusal as written and give this next step unchanged, keeping its link; give no other reason: ";

impl CapabilityError {
    /// Why Studio refused, without the words meant for the model.
    pub(crate) fn reason(&self) -> &str {
        self.message
            .split_once(NEXT_STEP)
            .map_or(self.message.as_str(), |(reason, _)| reason)
    }

    /// Whether the answer says nothing, so that Studio may have done what was asked.
    pub(crate) fn says_nothing(&self) -> bool {
        self.message == NO_WORDS
    }

    /// `workspace.command` runs reads and writes under one name, so it counts as a write here.
    fn writes(&self) -> bool {
        self.capability == "workspace.command"
            || crate::capabilities::capability_effect(&self.capability)
                != crate::capabilities::Effect::Read
    }

    /// The sandbox relay or the lifecycle owner did not hand this call to Studio.
    fn unreached(&self) -> bool {
        self.status == reqwest::StatusCode::SERVICE_UNAVAILABLE
            && self.code.as_deref() == Some(wait::UNREACHED_CODE)
    }

    /// Studio's code for a refusal a person can act on, when it is one of
    /// [`ADMISSION_REASONS`] on an admission call. Any other refusal has no reason.
    pub(crate) fn admission_reason(&self) -> Option<&str> {
        let code = self.code.as_deref()?;
        (self.admission_conflict() && ADMISSION_REASONS.contains(&code)).then_some(code)
    }

    /// Studio's sentence when it has no model for this thread ([`THREAD_HAS_NO_MODEL`]).
    pub(crate) fn no_model_sentence(&self) -> Option<&str> {
        (self.capability == "model.selection"
            && self.status == reqwest::StatusCode::CONFLICT
            && self.code.as_deref() == Some(THREAD_HAS_NO_MODEL))
        .then_some(self.message.as_str())
    }

    /// An earlier Studio's sentence for an admission refusal it sent without a code, exactly
    /// as written (`EARLIER_STUDIO_SENTENCES`). Any other text has none.
    pub(crate) fn earlier_studio_sentence(&self) -> Option<&'static str> {
        (self.admission_conflict() && self.code.is_none())
            .then(|| {
                EARLIER_STUDIO_SENTENCES
                    .iter()
                    .copied()
                    .find(|sentence| *sentence == self.message)
            })
            .flatten()
    }

    fn admission_conflict(&self) -> bool {
        matches!(self.capability.as_str(), "budget.policy" | "budget.reserve")
            && self.status == reqwest::StatusCode::CONFLICT
    }
}

/// The codes of Studio's model refusals a person can act on (Studio's `ModelRefusal`, in its
/// order). Only these reach the person, as their sentence in the web app; every other refusal
/// reads as the agent's own fixed sentence. The build sees the whole repository, but this list
/// stays a constant so the agent does not compile against a file of Studio's web app; its test
/// checks it against that map (`apps/studio/web/src/model-refusals.json`).
pub(crate) const ADMISSION_REASONS: &[&str] = &[
    "hosted_model_not_enrolled",
    "provider_not_supported_on_hosted_transport",
    "hosted_provider_transport_not_configured",
    "hosted_model_not_turned_on",
    "platform_connection_not_added",
    "conversation_model_budget_used",
    "instance_model_budget_used",
    "model_request_too_large",
];

/// The agent's own reasons for the person, which no Studio answers a model call with: a hosted
/// call still rate limited when its wait is used up (`model_rate_limit::exhausted`). With
/// [`ADMISSION_REASONS`] they are exactly the codes of the web app's refusal map.
#[cfg(test)]
pub(crate) const AGENT_REASONS: &[&str] = &[
    // Only an earlier agent sends this one.
    "model_provider_rate_limited",
    crate::model_rate_limit::TEAM_MODEL_CALLS_FULL_REASON,
    crate::model_rate_limit::INSTALLATION_CREDIT_HELD_REASON,
    "team_model_out_of_credit",
    "team_model_key_invalid",
    "team_model_busy",
    "team_model_provider_problems",
    "team_model_not_offered",
    "team_model_unreachable",
    "installation_model_billing",
    "installation_billing_ended",
    "personal_model_out_of_credit",
    "personal_model_key_invalid",
    "personal_model_not_offered",
    // `external_native::NotAdmitted`; both travel as their sentence, not as a code.
    "outside_agent_not_allowed",
    "outside_agent_check_failed",
    // Studio's answer to the model choice (`model_selection::NoModel`), also as its sentence.
    THREAD_HAS_NO_MODEL,
];

/// The only call the built-in coding session makes to Studio: a model call's reservation.
pub(crate) const CODING_CAPABILITIES: &[&str] = &["budget.reserve"];

/// The sentences a Studio from before `studio-agent-api` level 3 answered admission refusals
/// with, without a code. The agent passes exactly these on as its error, as it did before, so
/// a person on an older Studio still reads them there; any other uncoded text never reaches
/// the person. Kept until every Studio serves level 3 (`contracts/interfaces.json`).
pub(crate) const EARLIER_STUDIO_SENTENCES: &[&str] = &[
    "The hosted model budget is exhausted.",
    "The model call or byte budget is exhausted.",
    "This organization has no hosted model turned on. Ask your Hamster administrator to turn one on.",
    "This installation used its model budget. Ask an administrator to raise the budget.",
    "Studio can’t add this organization’s AI model connection. Ask your instance operator.",
    "The hosted model isn’t enrolled on this installation. Ask the people who run this Studio installation to enroll it.",
    "Your provider is connected, but this installation isn’t set up to use personal API keys. Ask the people who run this Studio installation to set that up.",
    "This organization has no AI model selected. Ask the people who run this Studio installation.",
    "Studio can’t use this organization’s AI model connection. Ask the people who run this Studio installation.",
    "This installation has used its model allowance for now. Try again later. If it keeps happening, ask the people who run this Studio installation to raise it.",
    "This conversation has used its model allowance for now. Try again later.",
    "This installation has used its model allowance for now. Try again later. If it keeps happening, ask the people who run this Hamster installation to raise it.",
    "This message and the conversation before it are too large for one model call.",
];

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

    fn require_matches(&self, listener: &Self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self == listener,
            "Native work belongs to a different runtime owner"
        );
        Ok(())
    }

    fn require_broker_result(&self, capability: &str, result: &Value) -> anyhow::Result<()> {
        let required = capability == "channel.admit" && result["accepted"] == true;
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
}

impl SessionLineage {
    /// Every System session is a root session. Child agent sessions (Adam subagents) are
    /// not part of System and are refused.
    fn derive(
        session: &str,
        parent: Option<&adam_protocol::SessionParent>,
    ) -> anyhow::Result<Self> {
        let valid_id =
            |id: &str| !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control);
        anyhow::ensure!(valid_id(session), "Invalid session identity");
        anyhow::ensure!(parent.is_none(), "Child agent sessions are not authorized");
        Ok(Self {
            root_session_id: session.into(),
        })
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
    fn only_root_sessions_are_authorized() {
        let lineage = SessionLineage::derive("root", None).unwrap();
        assert_eq!(lineage.root_session_id, "root");
        assert!(SessionLineage::derive("child", Some(&parent())).is_err());
        assert!(SessionLineage::derive("", None).is_err());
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
        assert!(StudioClient::from_managed_session(&auth, "actual").is_err());
        let mut context = adam::context::ContextContainer::new();
        context.set(&adam::context::SESSION_ID_KEY, "actual".to_string());
        context.set(&adam::context::AUTH_KEY, Some(auth.clone()));
        let context = adam::context::share(context);
        adam::context::with_context(&context, || {
            assert!(StudioClient::from_managed_session(&auth, "forged").is_err());
            let forged = adam_protocol::SessionAuthContext {
                principal_id: "forged-actor".into(),
                ..auth.clone()
            };
            assert!(StudioClient::from_managed_session(&forged, "actual").is_err());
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
            lineage: SessionLineage::derive("session", None).unwrap(),
            external_grant: None,
            allowed: None,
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
            ..auth.clone()
        };
        assert!(
            client
                .verify_identity(&changed, "session", &expected)
                .is_err()
        );

        // A participant's turn: the session stays the owner's, the turn acts as the speaker.
        let mut spoken = auth;
        spoken.attributes.insert(
            "studio_actor_id".into(),
            AuthAttributeValue::One("owner".into()),
        );
        spoken.attributes.insert(
            "studio_speaker_id".into(),
            AuthAttributeValue::One("actor".into()),
        );
        assert_eq!(super::acting_actor(&spoken), Some("actor"));
        client
            .verify_identity(&spoken, "session", &expected)
            .unwrap();
        let owner = StudioClient {
            actor: "owner".into(),
            ..client.clone()
        };
        assert!(
            owner
                .verify_identity(&spoken, "session", &expected)
                .is_err(),
            "a turn sent by a participant never acts as the owner"
        );
    }
}

const TURN_CONTEXT_CACHE_MAX_ENTRIES: usize = 256;
const TURN_CONTEXT_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct TurnContextKey {
    pub(crate) base: String,
    pub(crate) organization: String,
    pub(crate) conversation: String,
    pub(crate) actor: String,
    pub(crate) session: String,
    pub(crate) turn: String,
    pub(crate) external_grant: Option<String>,
}

struct CachedTurnContext {
    cell: std::sync::Arc<tokio::sync::OnceCell<ExecutionContext>>,
    created: std::time::Instant,
}

fn turn_context_cache()
-> &'static std::sync::Mutex<std::collections::BTreeMap<TurnContextKey, CachedTurnContext>> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::BTreeMap<TurnContextKey, CachedTurnContext>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::BTreeMap::new()))
}

pub(crate) fn evict_turn_context(session_id: &str, turn_id: &str) {
    if session_id.is_empty() || turn_id.is_empty() {
        return;
    }
    let Ok(mut cache) = turn_context_cache().lock() else {
        return;
    };
    cache.retain(|key, _| !(key.session == session_id && key.turn == turn_id));
}

#[cfg(test)]
pub(crate) fn clear_turn_context_cache() {
    if let Ok(mut cache) = turn_context_cache().lock() {
        cache.clear();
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
    /// `Some` for the runtime's own calls outside a model turn: only these capabilities.
    allowed: Option<&'static [&'static str]>,
}

#[derive(Serialize)]
struct Assertion<'a> {
    organization_id: &'a str,
    conversation_id: &'a str,
    actor_id: &'a str,
    session_id: &'a str,
    root_session_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    turn_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    external_grant_id: Option<&'a str>,
}

impl StudioClient {
    /// Stable scope key for coalescing metadata-only telemetry spans belonging to
    /// the exact same authenticated conversation, actor, session, and grant.
    pub(crate) fn telemetry_scope_key(&self) -> (String, String, String, String, Option<String>) {
        (
            self.organization.clone(),
            self.conversation.clone(),
            self.actor.clone(),
            self.session.clone(),
            self.external_grant.clone(),
        )
    }

    /// The member this conversation works for.
    pub(crate) fn actor(&self) -> &str {
        &self.actor
    }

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
        }
        serde_json::to_value(Scope {
            organization_id: &self.organization,
            conversation_id: &self.conversation,
            actor_id: &self.actor,
            session_id: &self.session,
            external_grant_id: self.external_grant.as_deref(),
        })
        .expect("String-only broker scope is serializable")
    }
    /// Construct only from Adam's callback-owned SessionInfo, never deserialized model input.
    /// Dynamic resolver callbacks do not carry ambient context in the pinned runtime.
    pub fn from_callback_session(session: &adam::SessionInfo) -> anyhow::Result<Self> {
        let auth = session
            .auth
            .current
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Verified Studio callback identity is required"))?;
        let lineage = SessionLineage::derive(&session.id, session.parent.as_ref())?;
        let canonical = Self::canonical_auth_for_root(auth, &lineage.root_session_id)?;
        Ok(Self {
            lineage,
            turn: (!session.turn.id.is_empty()).then(|| session.turn.id.clone()),
            ..Self::from_session(&canonical, &session.id)?
        })
    }

    /// Use only within a native Adam callback. The model never supplies lineage.
    pub fn from_managed_session(
        auth: &SessionAuthContext,
        session_id: &str,
    ) -> anyhow::Result<Self> {
        let runtime_id = adam::context::require_context(&adam::context::SESSION_ID_KEY)?;
        let runtime_auth = adam::context::require_context(&adam::context::AUTH_KEY)?;
        anyhow::ensure!(
            runtime_id == session_id && runtime_auth.as_ref() == Some(auth),
            "Managed session identity does not match the callback"
        );
        let parent = adam::context::get_context(&adam::context::PARENT_SESSION_KEY)?;
        let lineage = SessionLineage::derive(session_id, parent.as_ref())?;
        let canonical = Self::canonical_auth_for_root(auth, &lineage.root_session_id)?;
        Ok(Self {
            lineage,
            turn: adam::context::get_context(&adam::context::SESSION_KEY)?
                .map(|session| session.turn.id)
                .filter(|id| !id.is_empty()),
            ..Self::from_session(&canonical, session_id)?
        })
    }
    /// Channel and schedule broker; this is never exposed as a model tool.
    pub async fn broker_execute(capability: &str, arguments: Value) -> anyhow::Result<Value> {
        if !waits_for_studio(capability) {
            return Self::broker_execute_once(capability, arguments).await;
        }
        wait::ride_through(Wait::CALLER, Call::Plain, || async {
            Self::broker_execute_once(capability, arguments.clone())
                .await
                .map_err(|error| waiting(capability, error))
        })
        .await
    }

    async fn broker_execute_once(capability: &str, arguments: Value) -> anyhow::Result<Value> {
        // Admission, delivery and lifecycle stay with System outside the thread sandbox.
        anyhow::ensure!(
            !crate::minion::active(),
            "A delivery sandbox has no broker authority"
        );
        anyhow::ensure!(
            matches!(
                capability,
                "channel.admit"
                    | "channel.email.stage"
                    | "channel.email.ready"
                    | "channel.context"
                    | "channel.bind"
                    | "channel.cursor"
                    | "channel.reject"
                    | "channel.deliveries"
                    | "budget.policy"
                    | "budget.reserve"
                    | "budget.settle"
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
        // A model call's admission is read as the scoped route reads every answer, so its
        // refusal keeps its status and code. The host route's other capabilities (staged
        // email, channel context, events) are served only here and keep their reading.
        let result = if capability.starts_with("budget.") {
            capability_response(capability, response).await?
        } else {
            let status = response.status();
            let result: Value = response.json().await?;
            anyhow::ensure!(
                status.is_success(),
                "Studio broker denied or unavailable ({status}); reconcile the original event identity"
            );
            result
        };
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
                && acting_actor(auth) == Some(self.actor.as_str())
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
        let actor = acting_actor(auth)
            .map(str::to_owned)
            .ok_or_else(|| anyhow::anyhow!("Verified conversation scope is unavailable"))?;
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
        let base = tools_url()?;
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
            lineage: SessionLineage::derive(session_id, None)?,
            external_grant,
            allowed: None,
        })
    }

    /// The thread conversation's scope the owner placed in this generation's boot, for
    /// runtime calls outside any turn, so limited to [`RUNTIME_CAPABILITIES`]. Studio
    /// checks it against the binding's own record.
    pub fn from_minion_session(scope: &crate::minion::Session) -> anyhow::Result<Self> {
        Ok(Self {
            http: crate::client_transport::scoped()?,
            base: tools_url()?,
            organization: scope.organization_id.to_string(),
            conversation: scope.conversation_id.to_string(),
            actor: scope.actor_id.to_string(),
            session: scope.session_id.clone(),
            turn: Some(scope.session_id.clone()),
            lineage: SessionLineage::derive(&scope.session_id, None)?,
            external_grant: Some(scope.external_grant_id.to_string()),
            allowed: Some(RUNTIME_CAPABILITIES),
        })
    }

    /// The built-in coding session's client (`native_coding`): the [`Self::broker_scope`] of
    /// the turn that started or steered it, limited to [`CODING_CAPABILITIES`]. The scope
    /// names no secret; the signing key stays in the session's environment.
    pub(crate) fn for_coding_session(scope: &Value) -> anyhow::Result<Self> {
        let field = |name: &str| {
            scope[name]
                .as_str()
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| anyhow::anyhow!("The coding session's scope has no {name}"))
        };
        let organization = field("organizationId")?;
        let conversation = field("conversationId")?;
        let actor = field("actorId")?;
        for value in [&organization, &conversation, &actor] {
            uuid::Uuid::parse_str(value)?;
        }
        let session = field("sessionId")?;
        let external_grant = match scope.get("externalGrantId") {
            None | Some(Value::Null) => None,
            Some(value) => {
                let value = value
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("Invalid external grant identity"))?;
                uuid::Uuid::parse_str(value)?;
                Some(value.to_owned())
            }
        };
        Ok(Self {
            http: crate::client_transport::scoped()?,
            base: tools_url()?,
            organization,
            conversation,
            actor,
            lineage: SessionLineage::derive(&session, None)?,
            session,
            turn: None,
            external_grant,
            allowed: Some(CODING_CAPABILITIES),
        })
    }

    /// Bind this client to a turn ID, normalizing empty strings to `None`.
    pub fn with_turn(mut self, turn: Option<String>) -> Self {
        self.turn = turn.filter(|id| !id.is_empty());
        self
    }

    /// Key for turn-scoped memoization. Returns `None` when the client is restricted
    /// (`allowed.is_some()`) or not bound to a non-empty turn ID.
    pub(crate) fn turn_context_key(&self) -> Option<TurnContextKey> {
        if self.allowed.is_some() {
            return None;
        }
        let turn = self.turn.as_deref().filter(|id| !id.is_empty())?;
        Some(TurnContextKey {
            base: self.base.to_string(),
            organization: self.organization.clone(),
            conversation: self.conversation.clone(),
            actor: self.actor.clone(),
            session: self.session.clone(),
            turn: turn.to_owned(),
            external_grant: self.external_grant.clone(),
        })
    }

    /// This client limited to [`RUNTIME_CAPABILITIES`], for calls outside a model turn.
    pub fn runtime_only(self) -> Self {
        Self {
            allowed: Some(RUNTIME_CAPABILITIES),
            ..self
        }
    }

    /// A client for tests that never reach Studio.
    #[cfg(test)]
    pub(crate) fn for_tests() -> Self {
        Self {
            http: crate::client_transport::scoped().unwrap(),
            base: "http://localhost/".parse().unwrap(),
            organization: "org".into(),
            conversation: "conversation".into(),
            actor: "actor".into(),
            session: "session".into(),
            turn: None,
            lineage: SessionLineage::derive("session", None).unwrap(),
            external_grant: None,
            allowed: None,
        }
    }

    /// A test client that calls the Studio at `base` over the conversation operations route.
    #[cfg(test)]
    pub(crate) fn for_tests_at(base: &str) -> Self {
        Self {
            base: base.parse().unwrap(),
            ..Self::for_tests()
        }
    }

    #[cfg(test)]
    pub(crate) fn with_test_scope(
        mut self,
        conversation: &str,
        actor: &str,
        external_grant: Option<&str>,
    ) -> Self {
        self.conversation = conversation.into();
        self.actor = actor.into();
        self.external_grant = external_grant.map(str::to_owned);
        self
    }

    /// Fetch a fresh `ExecutionContext` from Studio (never cached).
    pub async fn context(&self) -> anyhow::Result<ExecutionContext> {
        let mut reply = self.execute("context", json!({"projectFiles":1})).await?;
        let marker = reply.as_object_mut().and_then(|o| o.remove("projectFiles"));
        let mut context: ExecutionContext = serde_json::from_value(reply)?;
        if marker == Some(json!(1)) {
            context.capabilities.push("project.files.v1".into());
        }
        Ok(context)
    }

    /// Opt-in turn-scoped memoization of `ExecutionContext` for turn-bootstrap and
    /// tool-dispatch callers. Concurrent callers for the same turn coalesce via `OnceCell`;
    /// errors are never cached.
    pub async fn context_for_turn(&self) -> anyhow::Result<ExecutionContext> {
        self.context_for_turn_with_ttl(TURN_CONTEXT_CACHE_TTL).await
    }

    /// The turn's context for a caller that met newer access rules than `policy`, which the
    /// turn read. Drops what the turn keeps from then, so every later call of the turn sees
    /// the new one too; one that another call already read again is used as it is.
    pub(crate) async fn context_after(&self, policy: i64) -> anyhow::Result<ExecutionContext> {
        if let Some(key) = self.turn_context_key()
            && let Ok(mut cache) = turn_context_cache().lock()
            && cache.get(&key).is_some_and(|entry| {
                let kept = entry.cell.get();
                kept.is_some_and(|context| context.policy_revision <= policy)
            })
        {
            cache.remove(&key);
        }
        self.context_for_turn().await
    }

    async fn context_for_turn_with_ttl(
        &self,
        ttl: std::time::Duration,
    ) -> anyhow::Result<ExecutionContext> {
        let Some(key) = self.turn_context_key() else {
            return self.context().await;
        };
        let cell = {
            let Ok(mut cache) = turn_context_cache().lock() else {
                return self.context().await;
            };
            cache.retain(|_, entry| entry.created.elapsed() < ttl);
            if let Some(entry) = cache.get(&key) {
                entry.cell.clone()
            } else {
                if cache.len() >= TURN_CONTEXT_CACHE_MAX_ENTRIES
                    && let Some(oldest) = cache
                        .iter()
                        .min_by_key(|(_, entry)| entry.created)
                        .map(|(k, _)| k.clone())
                {
                    cache.remove(&oldest);
                }
                let cell = std::sync::Arc::new(tokio::sync::OnceCell::new());
                cache.insert(
                    key.clone(),
                    CachedTurnContext {
                        cell: cell.clone(),
                        created: std::time::Instant::now(),
                    },
                );
                cell
            }
        };
        let context = cell
            .get_or_try_init(|| async {
                match self.context().await {
                    Ok(context) => Ok(context),
                    Err(error) => {
                        if error.chain().any(|cause| {
                            cause.downcast_ref::<CapabilityError>().is_some_and(|cap| {
                                matches!(
                                    cap.status,
                                    reqwest::StatusCode::UNAUTHORIZED
                                        | reqwest::StatusCode::FORBIDDEN
                                )
                            })
                        }) {
                            evict_turn_context(&key.session, &key.turn);
                        }
                        Err(error)
                    }
                }
            })
            .await?;
        Ok(context.clone())
    }

    pub async fn execute(&self, capability: &str, arguments: Value) -> anyhow::Result<Value> {
        anyhow::ensure!(
            !capability.is_empty() && capability.len() <= 100,
            "Invalid capability"
        );
        anyhow::ensure!(
            self.allowed
                .is_none_or(|allowed| allowed.contains(&capability)),
            "{capability} is not available to the runtime outside a model turn"
        );
        let started = std::time::Instant::now();
        let call_id = uuid::Uuid::new_v4();
        let result = if waits_for_studio(capability) {
            wait::ride_through(Wait::CALLER, call_of(capability), || async {
                self.execute_inner(capability, arguments.clone(), call_id, started)
                    .await
                    .map_err(|error| waiting(capability, error))
            })
            .await
        } else {
            self.execute_inner(capability, arguments, call_id, started)
                .await
        };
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
            turn_id: self.turn.as_deref(),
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
        tracing::info!(target: "system_timing", phase="studio_headers", %call_id,
            session_id=%self.session, turn_id=self.turn.as_deref().unwrap_or(""),
            conversation_id=%self.conversation, capability,
            elapsed_ms=started.elapsed().as_secs_f64()*1000.0, status=response.status().as_u16());
        capability_response(capability, response).await
    }
}

/// Whether this client waits for a Studio that a call did not reach. It does for every
/// capability but a model call's reservation: the model call owns that wait
/// (`model_broker::wait_out_unavailability`), and two waits on one path would add up.
/// Capabilities that only read, so a send of unknown outcome may be repeated. Model
/// selection runs at every step; one transient Studio error must not end the session.
fn reads_only(capability: &str) -> bool {
    capability == "model.selection"
}

fn call_of(capability: &str) -> Call {
    if reads_only(capability) {
        Call::Identified
    } else {
        Call::Plain
    }
}

/// Knowledge and telemetry calls fail at once instead: a delivery keeps working with what
/// it has, a use the log did not receive is sent again on the next tick (decision 23d01bb1),
/// and best-effort telemetry must never stall behind Studio availability waits.
fn waits_for_studio(capability: &str) -> bool {
    !matches!(
        capability,
        "budget.reserve"
            | "web.search.report"
            | "team.knowledge.used"
            | "team.knowledge.read"
            | "team.knowledge.search"
            | "telemetry.agent"
            | "telemetry.inference"
    )
}

/// How far a failed call to Studio got. Studio never received a call that found no
/// connection, or that the sandbox relay or the lifecycle owner did not hand on
/// (`system_relay::unreached_reply`); such a call is sent again. Any other transport
/// failure, the relay's unmarked 503 and its 504 included, may have reached Studio and
/// is final here, because a capability call carries no operation ID of its own.
fn waiting(capability: &str, error: anyhow::Error) -> Failed<anyhow::Error> {
    let reach = match error.downcast_ref::<CapabilityError>() {
        Some(refused) if refused.unreached() => Reach::Unreached,
        // A read has no effect to repeat, so a proxy's 502-504 or an unmarked 503 is an
        // outage to wait out, not an answer.
        Some(refused) if reads_only(capability) && matches!(refused.status.as_u16(), 502..=504) => {
            Reach::Unknown
        }
        Some(_) => Reach::Answered,
        None => error
            .chain()
            .find_map(|cause| cause.downcast_ref::<reqwest::Error>())
            .map_or(Reach::Answered, wait::reach_of),
    };
    if reach == Reach::Unreached {
        tracing::warn!(capability, error = %format!("{error:#}"), "Studio call not received; waiting for Studio");
    }
    Failed { reach, error }
}

/// Studio's answer to a capability call, read within the context limit, by either transport.
async fn capability_response(
    capability: &str,
    response: reqwest::Response,
) -> anyhow::Result<Value> {
    let status = response.status();
    let bytes = response.bytes().await?;
    anyhow::ensure!(
        bytes.len() <= 2 * 1024 * 1024,
        "Capability response exceeded context limit"
    );
    capability_result(capability, status, &bytes)
}

/// A refusal keeps its status even without a JSON body: the sandbox relay answers a
/// callback it could not deliver in time with an empty 504.
pub(crate) fn capability_result(
    capability: &str,
    status: reqwest::StatusCode,
    bytes: &[u8],
) -> anyhow::Result<Value> {
    if status.is_success() {
        return Ok(serde_json::from_slice(bytes)?);
    }
    let body = serde_json::from_slice::<Value>(bytes).ok();
    Err(capability_error(capability, status, body.as_ref()).into())
}

fn capability_error(
    capability: &str,
    status: reqwest::StatusCode,
    body: Option<&Value>,
) -> CapabilityError {
    let message = body
        .and_then(|body| body.get("error").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| NO_WORDS.to_owned());
    // Studio's `recovery` is the person's next step, often with a link to the page that fixes
    // it. Without it the model invents a reason and drops the link.
    let message = match body
        .and_then(|body| body.get("recovery")?.as_str())
        .filter(|recovery| !recovery.trim().is_empty())
    {
        Some(recovery) => format!("{message}{NEXT_STEP}{recovery}"),
        None => message,
    };
    let admission = matches!(capability, "budget.policy" | "budget.reserve");
    let code = if wait::unreached_reply(status.as_u16(), body) {
        Some(wait::UNREACHED_CODE.to_owned())
    } else {
        body.and_then(|body| body.get("code")?.as_str())
            .filter(|code| {
                admission
                    || TOOL_REASONS.contains(code)
                    || (capability == "model.selection" && *code == THREAD_HAS_NO_MODEL)
            })
            .map(str::to_owned)
    };
    let retryable = admission
        .then(|| body?.get("retryable")?.as_bool())
        .flatten();
    CapabilityError {
        capability: capability.to_owned(),
        status,
        message,
        code,
        retryable,
    }
}

#[cfg(test)]
mod capability_result_tests {
    use super::{CapabilityError, capability_result};
    use reqwest::StatusCode;

    #[test]
    fn an_empty_relay_timeout_reports_its_status_not_a_parse_error() {
        let error = capability_result("team.progress", StatusCode::GATEWAY_TIMEOUT, b"")
            .unwrap_err()
            .downcast::<CapabilityError>()
            .unwrap();
        assert_eq!(error.status, StatusCode::GATEWAY_TIMEOUT);
        assert!(
            error
                .to_string()
                .contains("team.progress 504 Gateway Timeout")
        );
    }

    /// Only a call Studio cannot have received is sent again: the relay's marked 503, or
    /// no connection. The relay's unmarked 503 and its 504 may have reached Studio.
    #[test]
    fn only_a_call_studio_did_not_receive_is_sent_again() {
        use super::{Call, Reach, waiting};
        let reach = |status, body: &[u8]| {
            let error = capability_result("team.progress", status, body).unwrap_err();
            waiting("team.progress", error).reach
        };
        let unreached = crate::system_relay::unreached_reply();
        assert_eq!(unreached.status, 503);
        assert_eq!(
            reach(StatusCode::SERVICE_UNAVAILABLE, unreached.body.as_bytes()),
            Reach::Unreached
        );
        // Studio's own answer when its identity service gave it no answer about the
        // caller: no handler ran, so the call is sent again. The 401 Studio gave before
        // was final, and so is an unmarked 503.
        assert_eq!(
            reach(
                StatusCode::SERVICE_UNAVAILABLE,
                br#"{"error":"The identity service did not answer. Try again.","code":"callee_unreached"}"#,
            ),
            Reach::Unreached
        );
        for (status, body) in [
            (
                StatusCode::UNAUTHORIZED,
                &br#"{"error":"Sign in to continue."}"#[..],
            ),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                br#"{"error":"The identity service did not answer. Try again."}"#,
            ),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                br#"{"error":"System authorization unavailable"}"#,
            ),
            (StatusCode::GATEWAY_TIMEOUT, b""),
            (StatusCode::FORBIDDEN, br#"{"error":"denied"}"#),
        ] {
            let reach = reach(status, body);
            assert!(!Call::Plain.resends(reach), "{status} was sent again");
        }
        let local = waiting("team.progress", anyhow::anyhow!("Invalid capability"));
        assert_eq!(local.reach, Reach::Answered);
    }

    /// Model selection only reads, so a 502-504 is waited out; a refusal and every other
    /// capability's unmarked failure stay final.
    #[test]
    fn model_selection_waits_out_a_transient_studio_error() {
        use super::{Reach, call_of, waiting};
        for status in [
            StatusCode::BAD_GATEWAY,
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::GATEWAY_TIMEOUT,
        ] {
            let error = capability_result("model.selection", status, b"").unwrap_err();
            let reach = waiting("model.selection", error).reach;
            assert!(
                call_of("model.selection").resends(reach),
                "{status} ended model selection"
            );
            let error = capability_result("team.progress", status, b"").unwrap_err();
            let reach = waiting("team.progress", error).reach;
            assert_eq!(reach, Reach::Answered, "{status} on a write");
        }
        let refused = capability_result(
            "model.selection",
            StatusCode::FORBIDDEN,
            br#"{"error":"denied"}"#,
        )
        .unwrap_err();
        assert_eq!(waiting("model.selection", refused).reach, Reach::Answered);
    }

    #[test]
    fn a_refusal_keeps_its_message_and_a_success_its_body() {
        let error = capability_result("team.get", StatusCode::FORBIDDEN, br#"{"error":"no"}"#)
            .unwrap_err()
            .downcast::<CapabilityError>()
            .unwrap();
        assert_eq!(error.message, "no");
        let ok = capability_result("team.get", StatusCode::OK, br#"{"ok":true}"#).unwrap();
        assert_eq!(ok["ok"], true);
    }

    /// Studio's `recovery` (the next step, with its link) reaches the model with the refusal,
    /// so the person gets the refusal and the link, not a reason the model invents.
    #[test]
    fn a_refusal_keeps_its_recovery_and_link_for_the_model() {
        let body = br#"{"error":"Hamster cannot open this thread in knowledge: you cannot open threads in knowledge. No thread was opened.","recovery":"Ask an admin of knowledge for access on [its access page](http://studio.test/#settings/projects/p/access)."}"#;
        let error = capability_result("team.delegate", StatusCode::CONFLICT, body)
            .unwrap_err()
            .downcast::<CapabilityError>()
            .unwrap();
        let text = error.to_string();
        assert!(text.contains("No thread was opened."), "{text}");
        assert!(
            text.contains("[its access page](http://studio.test/#settings/projects/p/access)"),
            "{text}"
        );
        assert!(text.contains("unchanged"), "{text}");
    }

    #[test]
    fn budget_admission_retains_optional_code_and_false_retryability() {
        for capability in ["budget.policy", "budget.reserve"] {
            for (body, code, retryable) in [
                (
                    r#"{"error":"original","code":"hosted_model_not_enrolled","retryable":false}"#,
                    Some("hosted_model_not_enrolled"),
                    Some(false),
                ),
                (r#"{"error":"original"}"#, None, None),
                (
                    r#"{"error":"original","code":"unknown","retryable":true}"#,
                    Some("unknown"),
                    Some(true),
                ),
            ] {
                let error = capability_result(capability, StatusCode::CONFLICT, body.as_bytes())
                    .unwrap_err()
                    .downcast::<CapabilityError>()
                    .unwrap();
                assert_eq!(error.code.as_deref(), code);
                assert_eq!(error.retryable, retryable);
                assert_eq!(error.message, "original");
                assert_eq!(
                    error.to_string(),
                    format!(
                        "Studio {capability} 409 Conflict: original. Preserve the original operation ID when reconciling."
                    )
                );
            }
        }
    }

    /// The web app's refusal map, `apps/studio/web/src/model-refusals.json`.
    fn web_refusals() -> serde_json::Value {
        serde_json::from_str(
            &std::fs::read_to_string(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../studio/web/src/model-refusals.json"
            ))
            .unwrap(),
        )
        .unwrap()
    }

    /// The agent passes on exactly the codes the web app has a sentence for (Studio's admission
    /// reasons and its own rate-limit reasons), and exactly the
    /// earlier sentences it lists (`apps/studio/web/src/model-refusals.json`, which Studio's
    /// tests check against its own table).
    #[test]
    fn the_allow_list_and_the_earlier_sentences_are_the_web_maps() {
        let web = web_refusals();
        let mut codes: Vec<&str> = web["sentences"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        codes.sort_unstable();
        let mut listed = [super::ADMISSION_REASONS, super::AGENT_REASONS].concat();
        listed.sort_unstable();
        assert_eq!(codes, listed);
        assert_eq!(
            web["earlierSentences"],
            serde_json::json!(super::EARLIER_STUDIO_SENTENCES)
        );
    }

    #[test]
    fn a_refused_search_keeps_its_code_and_is_not_told_to_keep_an_operation_id() {
        let error = capability_result(
            "projects.search",
            StatusCode::BAD_REQUEST,
            br#"{"error":"Nothing was searched: this call has no `query`.","code":"search_query_missing"}"#,
        )
        .unwrap_err()
        .downcast::<CapabilityError>()
        .unwrap();
        assert_eq!(error.code.as_deref(), Some("search_query_missing"));
        assert_eq!(
            error.to_string(),
            "Studio projects.search 400 Bad Request: Nothing was searched: this call has no `query`."
        );
    }

    #[test]
    fn only_the_model_choice_says_that_a_thread_has_no_model() {
        let refused = |capability: &str, status: StatusCode| {
            capability_result(
                capability,
                status,
                br#"{"error":"This thread has no model.","code":"thread_has_no_model","retryable":false}"#,
            )
            .unwrap_err()
            .downcast::<CapabilityError>()
            .unwrap()
        };
        assert_eq!(
            refused("model.selection", StatusCode::CONFLICT).no_model_sentence(),
            Some("This thread has no model.")
        );
        for other in [
            refused("model.selection", StatusCode::FORBIDDEN),
            refused("team.get", StatusCode::CONFLICT),
            refused("budget.reserve", StatusCode::CONFLICT),
        ] {
            assert_eq!(other.no_model_sentence(), None);
            assert_eq!(other.admission_reason(), None);
        }
    }

    #[test]
    fn non_admission_capabilities_cannot_supply_admission_metadata() {
        for capability in ["budget.settle", "team.get"] {
            let error = capability_result(
                capability,
                StatusCode::CONFLICT,
                br#"{"error":"original","code":"hosted_model_not_enrolled","retryable":false}"#,
            )
            .unwrap_err()
            .downcast::<CapabilityError>()
            .unwrap();
            assert_eq!(error.code, None);
            assert_eq!(error.retryable, None);
            assert_eq!(error.admission_reason(), None);
        }
    }

    #[test]
    fn only_known_conflict_budget_admission_maps_to_typed_refusal() {
        use adam_harness::{HarnessError, model_call_error::extract_model_call_error_details};
        let web = web_refusals();
        let message = web["sentences"]["hosted_model_not_enrolled"]
            .as_str()
            .unwrap();
        for (capability, status, code, typed) in [
            (
                "budget.policy",
                StatusCode::CONFLICT,
                "hosted_model_not_enrolled",
                true,
            ),
            (
                "budget.reserve",
                StatusCode::CONFLICT,
                "hosted_model_not_enrolled",
                true,
            ),
            ("budget.reserve", StatusCode::CONFLICT, "unknown", false),
            (
                "budget.reserve",
                StatusCode::SERVICE_UNAVAILABLE,
                "hosted_model_not_enrolled",
                false,
            ),
            (
                "budget.settle",
                StatusCode::CONFLICT,
                "hosted_model_not_enrolled",
                false,
            ),
            (
                "team.get",
                StatusCode::CONFLICT,
                "hosted_model_not_enrolled",
                false,
            ),
        ] {
            let body = serde_json::to_vec(&serde_json::json!({
                "error": message, "code": code, "retryable": false,
            }))
            .unwrap();
            let error = capability_result(capability, status, &body).unwrap_err();
            let mapped = crate::budgets::admission_refusal(&error);
            assert_eq!(mapped.is_some(), typed, "{capability} {status} {code}");
            if let Some(mapped) = mapped {
                assert_eq!(mapped.to_string(), message);
                let error = HarnessError::from(mapped);
                let details = extract_model_call_error_details(&error);
                assert_eq!(details["personFacingReason"], "hosted_model_not_enrolled");
                assert_eq!(details["retryable"], false);
            }
        }
    }
}

#[cfg(test)]
mod runtime_scope_tests {
    use super::StudioClient;
    use serde_json::json;

    #[tokio::test]
    async fn a_runtime_client_refuses_every_other_capability_before_calling_studio() {
        let client = StudioClient::for_tests().runtime_only();
        for capability in ["knowledge.read", "knowledge.publish", "team.get", "context"] {
            let error = client.execute(capability, json!({})).await.unwrap_err();
            assert!(
                format!("{error:#}").contains("outside a model turn"),
                "{capability} must be refused locally, got: {error:#}"
            );
        }
    }
}

/// Studio's tool endpoint: HTTPS, or plain HTTP only to a private host.
/// Who a turn acts as: the member who sent it (`studio_speaker_id`, a participant of a shared
/// conversation), else the conversation's owner (`studio_actor_id`). Studio signs both; the
/// session stays the owner's, and every tool call of the turn carries this member, so Studio
/// checks what the turn does against the sender's own permissions.
pub(crate) fn acting_actor(auth: &SessionAuthContext) -> Option<&str> {
    let one = |key: &str| match auth.attributes.get(key) {
        Some(AuthAttributeValue::One(value)) if !value.is_empty() => Some(value.as_str()),
        _ => None,
    };
    one("studio_speaker_id").or_else(|| one("studio_actor_id"))
}

fn tools_url() -> anyhow::Result<url::Url> {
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
    Ok(base)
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
            new.require_broker_result("channel.bind", &accepted)
                .is_err()
        );
        assert!(
            retained
                .require_broker_result("channel.admit", &json!({"accepted":true}))
                .is_err()
        );
        assert!(
            retained
                .require_broker_result("channel.admit", &json!({"accepted":false}))
                .is_ok()
        );
        assert!(
            new.require_broker_result(
                "channel.admit",
                &json!({"accepted":true,"runtimeOwner":new})
            )
            .is_ok()
        );
    }

    #[test]
    fn broker_owner_claims_are_signed_and_independent_of_model_arguments() {
        let owner = listener("http://localhost:17511", "package-a");
        let key = "synthetic-signature-fixture-only-not-a-runtime-secret";
        let signer =
            system_identity::proof::SigningKey::derive_p384(key, "agent-to-system").unwrap();
        let principal =
            system_identity::Principal::new("https://identity.example", "runtime").unwrap();
        let token = signer
            .sign(
                &principal,
                "studio-broker",
                owner.broker_claims("channel.admit", 100),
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
        assert_eq!(decoded["capability"], "channel.admit");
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

#[cfg(test)]
mod turn_context_cache_tests {
    use super::{StudioClient, clear_turn_context_cache, evict_turn_context};
    use serde_json::{Value, json};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::Duration;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

    const OPS_PATH: &str = "/internal/agent/conversations/conversation/operations";

    fn context_body(actor: &str, revision: i64) -> Value {
        json!({
            "organizationId": "org",
            "actorId": actor,
            "initiatingActorId": actor,
            "conversationId": "conversation",
            "audience": [],
            "policyRevision": revision,
            "capabilities": ["memory.recall", "guidance.package"]
        })
    }

    #[tokio::test]
    async fn turn_context_memoizes_within_turn_and_isolates_turn_actor_and_grant() {
        let studio = MockServer::start().await;
        let _env =
            crate::budgets::smoke::StudioEnvironment::start(&format!("{}/", studio.uri())).await;
        clear_turn_context_cache();

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_ref = hits.clone();
        struct Counter(Arc<AtomicUsize>);
        impl Respond for Counter {
            fn respond(&self, request: &Request) -> ResponseTemplate {
                let body: Value = serde_json::from_slice(&request.body).unwrap();
                assert_eq!(body["capability"], "context");
                let n = self.0.fetch_add(1, Ordering::AcqRel) + 1;
                ResponseTemplate::new(200).set_body_json(context_body("actor", n as i64))
            }
        }
        Mock::given(method("POST"))
            .and(path(OPS_PATH))
            .respond_with(Counter(hits_ref))
            .mount(&studio)
            .await;

        let base = format!("{}/", studio.uri());
        let client_t1 = StudioClient::for_tests_at(&base).with_turn(Some("turn-1".into()));

        // 4 calls within the same turn hit Studio only once.
        for _ in 0..4 {
            let ctx = client_t1.context_for_turn().await.unwrap();
            assert_eq!(ctx.policy_revision, 1);
        }
        assert_eq!(hits.load(Ordering::Acquire), 1);

        // Fresh context() always bypasses the turn cache.
        let fresh = client_t1.context().await.unwrap();
        assert_eq!(fresh.policy_revision, 2);
        assert_eq!(hits.load(Ordering::Acquire), 2);

        // New turn_id triggers a fresh fetch.
        let client_t2 = StudioClient::for_tests_at(&base).with_turn(Some("turn-2".into()));
        let ctx_t2 = client_t2.context_for_turn().await.unwrap();
        assert_eq!(ctx_t2.policy_revision, 3);
        assert_eq!(hits.load(Ordering::Acquire), 3);

        // Different actor on the same turn_id triggers a fresh fetch.
        let mut client_other_actor = client_t1.clone();
        client_other_actor.actor = "actor-2".into();
        let ctx_other_actor = client_other_actor.context_for_turn().await.unwrap();
        assert_eq!(ctx_other_actor.policy_revision, 4);
        assert_eq!(hits.load(Ordering::Acquire), 4);

        // Different external_grant on the same turn_id triggers a fresh fetch.
        let mut client_grant = client_t1.clone();
        client_grant.external_grant = Some("grant-1".into());
        let ctx_grant = client_grant.context_for_turn().await.unwrap();
        assert_eq!(ctx_grant.policy_revision, 5);
        assert_eq!(hits.load(Ordering::Acquire), 5);

        // Different conversation on the same turn_id triggers a fresh fetch.
        Mock::given(method("POST"))
            .and(path(
                "/internal/agent/conversations/conversation-2/operations",
            ))
            .respond_with(Counter(hits.clone()))
            .mount(&studio)
            .await;
        let client_other_conv = client_t1
            .clone()
            .with_test_scope("conversation-2", "actor", None);
        let ctx_other_conv = client_other_conv.context_for_turn().await.unwrap();
        assert_eq!(ctx_other_conv.policy_revision, 6);
        assert_eq!(hits.load(Ordering::Acquire), 6);

        // Restricted runtime_only() client never gets a turn cache key.
        assert!(
            client_t1
                .clone()
                .runtime_only()
                .turn_context_key()
                .is_none()
        );
    }

    #[tokio::test]
    async fn turn_context_ttl_is_30s_and_expiry_refetches() {
        assert_eq!(super::TURN_CONTEXT_CACHE_TTL, Duration::from_secs(30));

        let studio = MockServer::start().await;
        let _env =
            crate::budgets::smoke::StudioEnvironment::start(&format!("{}/", studio.uri())).await;
        clear_turn_context_cache();

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_ref = hits.clone();
        struct Counter(Arc<AtomicUsize>);
        impl Respond for Counter {
            fn respond(&self, _request: &Request) -> ResponseTemplate {
                let n = self.0.fetch_add(1, Ordering::AcqRel) + 1;
                ResponseTemplate::new(200).set_body_json(context_body("actor", n as i64))
            }
        }
        Mock::given(method("POST"))
            .and(path(OPS_PATH))
            .respond_with(Counter(hits_ref))
            .mount(&studio)
            .await;

        let base = format!("{}/", studio.uri());
        let client = StudioClient::for_tests_at(&base).with_turn(Some("turn-ttl".into()));

        let first = client
            .context_for_turn_with_ttl(Duration::from_millis(25))
            .await
            .unwrap();
        assert_eq!(first.policy_revision, 1);
        assert_eq!(hits.load(Ordering::Acquire), 1);

        tokio::time::sleep(Duration::from_millis(40)).await;

        let refreshed = client
            .context_for_turn_with_ttl(Duration::from_millis(25))
            .await
            .unwrap();
        assert_eq!(refreshed.policy_revision, 2);
        assert_eq!(hits.load(Ordering::Acquire), 2);
    }

    #[tokio::test]
    async fn turn_none_or_empty_bypasses_turn_context_cache() {
        let studio = MockServer::start().await;
        let _env =
            crate::budgets::smoke::StudioEnvironment::start(&format!("{}/", studio.uri())).await;
        clear_turn_context_cache();

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_ref = hits.clone();
        struct Counter(Arc<AtomicUsize>);
        impl Respond for Counter {
            fn respond(&self, _request: &Request) -> ResponseTemplate {
                let n = self.0.fetch_add(1, Ordering::AcqRel) + 1;
                ResponseTemplate::new(200).set_body_json(context_body("actor", n as i64))
            }
        }
        Mock::given(method("POST"))
            .and(path(OPS_PATH))
            .respond_with(Counter(hits_ref))
            .mount(&studio)
            .await;

        let base = format!("{}/", studio.uri());
        let client_none = StudioClient::for_tests_at(&base).with_turn(None);
        let client_empty = StudioClient::for_tests_at(&base).with_turn(Some(String::new()));
        assert!(client_none.turn_context_key().is_none());
        assert!(client_empty.turn_context_key().is_none());

        client_none.context_for_turn().await.unwrap();
        client_none.context_for_turn().await.unwrap();
        client_empty.context_for_turn().await.unwrap();
        client_empty.context_for_turn().await.unwrap();
        assert_eq!(hits.load(Ordering::Acquire), 4);
    }

    #[tokio::test]
    async fn turn_context_error_is_not_cached_and_recovers_on_retry() {
        let studio = MockServer::start().await;
        let _env =
            crate::budgets::smoke::StudioEnvironment::start(&format!("{}/", studio.uri())).await;
        clear_turn_context_cache();

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_ref = hits.clone();
        struct FailOnce(Arc<AtomicUsize>);
        impl Respond for FailOnce {
            fn respond(&self, _request: &Request) -> ResponseTemplate {
                let n = self.0.fetch_add(1, Ordering::AcqRel);
                if n == 0 {
                    ResponseTemplate::new(403).set_body_json(json!({"error": "denied"}))
                } else {
                    ResponseTemplate::new(200).set_body_json(context_body("actor", 7))
                }
            }
        }
        Mock::given(method("POST"))
            .and(path(OPS_PATH))
            .respond_with(FailOnce(hits_ref))
            .mount(&studio)
            .await;

        let client = StudioClient::for_tests_at(&format!("{}/", studio.uri()))
            .with_turn(Some("turn-err".into()));
        assert!(client.context_for_turn().await.is_err());
        assert_eq!(hits.load(Ordering::Acquire), 1);

        let ctx = client.context_for_turn().await.unwrap();
        assert_eq!(ctx.policy_revision, 7);
        assert_eq!(hits.load(Ordering::Acquire), 2);

        // Subsequent call reuses the successful cached value.
        let ctx2 = client.context_for_turn().await.unwrap();
        assert_eq!(ctx2.policy_revision, 7);
        assert_eq!(hits.load(Ordering::Acquire), 2);
    }

    #[tokio::test]
    async fn turn_context_coalesces_concurrent_callers_and_is_cancellation_safe() {
        let studio = MockServer::start().await;
        let _env =
            crate::budgets::smoke::StudioEnvironment::start(&format!("{}/", studio.uri())).await;
        clear_turn_context_cache();

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_ref = hits.clone();
        struct Delayed(Arc<AtomicUsize>);
        impl Respond for Delayed {
            fn respond(&self, _request: &Request) -> ResponseTemplate {
                let n = self.0.fetch_add(1, Ordering::AcqRel) + 1;
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(60))
                    .set_body_json(context_body("actor", n as i64))
            }
        }
        Mock::given(method("POST"))
            .and(path(OPS_PATH))
            .respond_with(Delayed(hits_ref))
            .mount(&studio)
            .await;

        let base = format!("{}/", studio.uri());

        // Singleflight coalescing: 4 concurrent callers -> 1 HTTP request.
        let client_c = StudioClient::for_tests_at(&base).with_turn(Some("turn-coalesce".into()));
        let (r1, r2, r3, r4) = tokio::join!(
            client_c.context_for_turn(),
            client_c.context_for_turn(),
            client_c.context_for_turn(),
            client_c.context_for_turn(),
        );
        assert_eq!(r1.unwrap().policy_revision, 1);
        assert_eq!(r2.unwrap().policy_revision, 1);
        assert_eq!(r3.unwrap().policy_revision, 1);
        assert_eq!(r4.unwrap().policy_revision, 1);
        assert_eq!(hits.load(Ordering::Acquire), 1);

        // Cancellation safety: cancelling the first caller while in-flight lets the next caller complete.
        let client_cancel = StudioClient::for_tests_at(&base).with_turn(Some("turn-cancel".into()));
        let cancelled =
            tokio::time::timeout(Duration::from_millis(15), client_cancel.context_for_turn()).await;
        assert!(cancelled.is_err(), "first caller should time out and drop");

        let recovered = client_cancel.context_for_turn().await.unwrap();
        assert!(recovered.policy_revision >= 2);
    }

    #[tokio::test]
    async fn evict_turn_context_drops_only_matching_session_and_turn() {
        let studio = MockServer::start().await;
        let _env =
            crate::budgets::smoke::StudioEnvironment::start(&format!("{}/", studio.uri())).await;
        clear_turn_context_cache();

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_ref = hits.clone();
        struct Counter(Arc<AtomicUsize>);
        impl Respond for Counter {
            fn respond(&self, _request: &Request) -> ResponseTemplate {
                let n = self.0.fetch_add(1, Ordering::AcqRel) + 1;
                ResponseTemplate::new(200).set_body_json(context_body("actor", n as i64))
            }
        }
        Mock::given(method("POST"))
            .and(path(OPS_PATH))
            .respond_with(Counter(hits_ref))
            .mount(&studio)
            .await;

        let base = format!("{}/", studio.uri());
        let client_t1 = StudioClient::for_tests_at(&base).with_turn(Some("turn-1".into()));
        let client_t2 = StudioClient::for_tests_at(&base).with_turn(Some("turn-2".into()));

        client_t1.context_for_turn().await.unwrap();
        client_t2.context_for_turn().await.unwrap();
        assert_eq!(hits.load(Ordering::Acquire), 2);

        evict_turn_context("session", "turn-1");

        // turn-2 stays cached.
        client_t2.context_for_turn().await.unwrap();
        assert_eq!(hits.load(Ordering::Acquire), 2);

        // turn-1 was evicted and hits Studio again.
        let refreshed = client_t1.context_for_turn().await.unwrap();
        assert_eq!(refreshed.policy_revision, 3);
        assert_eq!(hits.load(Ordering::Acquire), 3);
    }
}
