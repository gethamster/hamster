//! Only Studio's signed organization/conversation principal can enter this Eve
//! host. A configured execution namespace is independent of repository access.
use adam::channel::http::ChannelRequest;
use adam::channels::auth::{AuthError, AuthErrorOptions};
use adam_protocol::{AuthAttributeValue, SessionAuthContext};
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Deserialize)]
struct Claims {
    organization_id: String,
    conversation_id: String,
    actor_id: String,
    tenant_id: String,
    project_id: String,
    application_id: String,
    application_revision: String,
    #[serde(default)]
    external_grant_id: Option<String>,
    #[serde(default)]
    native_external_session: Option<String>,
    /// The background run this isolated conversation exists for.
    #[serde(default)]
    dream_run: Option<String>,
    /// The member who sent this turn, when it is not the conversation's owner (a participant
    /// of a shared conversation). The session stays the owner's (`actor_id`); the turn's tool
    /// calls act as the speaker (`client::acting_actor`).
    #[serde(default)]
    speaker_id: Option<String>,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OrganizationGrant {
    tenant_id: String,
    project_id: String,
    application_id: String,
    revision: String,
}
fn unauthenticated() -> AuthError {
    AuthError::unauthenticated(AuthErrorOptions::default())
}
fn denied() -> AuthError {
    AuthError::forbidden(AuthErrorOptions::default())
}

fn verify_key(
    token: &str,
    public_key: &str,
    principal: &system_identity::Principal,
    audience: &str,
    grants: &str,
    now: u64,
) -> Result<SessionAuthContext, AuthError> {
    let claims: Claims =
        system_identity::proof::verify(token, public_key, principal, audience, now)
            .map_err(|_| unauthenticated())?;
    if [
        &claims.organization_id,
        &claims.conversation_id,
        &claims.actor_id,
    ]
    .iter()
    .any(|v| uuid::Uuid::parse_str(v).is_err())
        || claims
            .external_grant_id
            .as_ref()
            .is_some_and(|v| uuid::Uuid::parse_str(v).is_err())
    {
        return Err(denied());
    }
    let configured: BTreeMap<String, OrganizationGrant> =
        serde_json::from_str(grants).map_err(|_| denied())?;
    let grant = configured.get(&claims.organization_id).ok_or_else(denied)?;
    if grant.application_id != "system-agent"
        || claims.application_id != grant.application_id
        || claims.application_revision != grant.revision
        || claims.tenant_id != grant.tenant_id
        || claims.project_id != grant.project_id
    {
        return Err(denied());
    }
    if let Some(root) = claims.native_external_session.as_ref()
        && (claims.external_grant_id.is_none()
            || root.is_empty()
            || root.len() > 256
            || root.chars().any(char::is_control))
    {
        return Err(denied());
    }
    if claims
        .dream_run
        .as_deref()
        .is_some_and(|run| !matches!(run, "memory" | "vocabulary" | "knowledge" | "signals"))
    {
        return Err(denied());
    }
    let mut attributes = BTreeMap::new();
    if let Some(run) = claims.dream_run {
        attributes.insert("studio_dream_run".into(), AuthAttributeValue::One(run));
    }
    if let Some(root) = claims.native_external_session {
        attributes.insert(
            "studio_native_external_session".into(),
            AuthAttributeValue::One(root),
        );
    }
    for (key, value) in [
        ("studio_actor_id", claims.actor_id),
        ("studio_organization_id", claims.organization_id),
        ("studio_conversation_id", claims.conversation_id),
        ("studio_application_id", claims.application_id),
        ("studio_application_revision", claims.application_revision),
        ("browser_tenant_id", claims.tenant_id),
        ("browser_project_id", claims.project_id),
    ] {
        attributes.insert(key.into(), AuthAttributeValue::One(value));
    }
    if let Some(grant) = claims.external_grant_id {
        attributes.insert(
            "studio_external_grant_id".into(),
            AuthAttributeValue::One(grant),
        );
    }
    if let Some(speaker) = claims.speaker_id {
        uuid::Uuid::parse_str(&speaker).map_err(|_| denied())?;
        attributes.insert("studio_speaker_id".into(), AuthAttributeValue::One(speaker));
    }
    Ok(SessionAuthContext {
        attributes,
        authenticator: "studio-service".into(),
        issuer: Some(principal.issuer().into()),
        principal_id: principal.gateway_subject(),
        principal_type: "service".into(),
        subject: Some(principal.subject().into()),
    })
}

/// Static callers may authenticate ordinary Studio sessions only.
fn authenticate_signed(request: &ChannelRequest) -> Result<SessionAuthContext, AuthError> {
    if request.header("cookie").is_some()
        || request.header("authorization").is_some()
        || !(request.path() == "/eve/v1/session"
            || request.path().starts_with("/eve/v1/session/")
            || request.path() == "/eve/v1/info")
    {
        return Err(denied());
    }
    let token = request
        .header("x-studio-assertion")
        .ok_or_else(unauthenticated)?;
    let (public_key, principal) = crate::session_proof::receiver().map_err(|_| denied())?;
    let audience = crate::integration_config::var("ADAM_STUDIO_SERVICE_AUDIENCE")
        .unwrap_or_else(|_| "adam-studio".into());
    let grants = crate::integration_config::var("ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON")
        .map_err(|_| denied())?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| denied())?
        .as_secs();
    let auth = verify_key(token, &public_key, &principal, &audience, &grants, now)?;
    for (header, attribute) in [
        ("x-adam-tenant", "browser_tenant_id"),
        ("x-adam-project", "browser_project_id"),
    ] {
        let Some(AuthAttributeValue::One(scope)) = auth.attributes.get(attribute) else {
            return Err(denied());
        };
        if request.header(header) != Some(scope.as_str()) {
            return Err(denied());
        }
    }
    Ok(auth)
}

pub fn authenticate(request: &ChannelRequest) -> Result<SessionAuthContext, AuthError> {
    let auth = authenticate_signed(request)?;
    if auth
        .attributes
        .contains_key("studio_native_external_session")
    {
        return Err(denied());
    }
    Ok(auth)
}
fn scope(auth: &SessionAuthContext, key: &str) -> Result<String, AuthError> {
    match auth.attributes.get(key) {
        Some(AuthAttributeValue::One(value)) => Ok(value.clone()),
        _ => Err(denied()),
    }
}
#[derive(Deserialize)]
struct NativeOwner {
    grant: NativeGrant,
    #[serde(rename = "applicationRevision")]
    application_revision: Option<String>,
    #[serde(rename = "rootSessionId")]
    root_session_id: String,
    #[serde(rename = "conversationId")]
    conversation_id: String,
}
#[derive(Deserialize)]
struct NativeGrant {
    id: String,
    actor_id: String,
    org_id: String,
    project_id: String,
    client_id: String,
}
/// Resolve the original owner only after signed scope and current grant checks.
/// Eve still applies its unchanged session-owner guard to this exact identity.
pub async fn authenticate_live(request: &ChannelRequest) -> Result<SessionAuthContext, AuthError> {
    let auth = authenticate_signed(request)?;
    let Some(AuthAttributeValue::One(root)) = auth.attributes.get("studio_native_external_session")
    else {
        return Ok(auth);
    };
    let expected = format!("/eve/v1/session/{root}");
    if request.path() != expected && !request.path().starts_with(&format!("{expected}/")) {
        return Err(denied());
    }
    let grant = scope(&auth, "studio_external_grant_id")?;
    let conversation = scope(&auth, "studio_conversation_id")?;
    let (status, value) = crate::agent_access::StudioAccess::configured()
        .map_err(|_| denied())?
        .private_operation(
            "internal/agent/external-native/owner",
            serde_json::json!({"conversationId":conversation,"rootSessionId":root,"grantId":grant}),
        )
        .await
        .map_err(|_| denied())?;
    if status != 200 {
        return Err(denied());
    }
    let owner: NativeOwner = serde_json::from_value(value).map_err(|_| denied())?;
    if owner.grant.id != grant
        || owner.grant.actor_id != scope(&auth, "studio_actor_id")?
        || owner.grant.org_id != scope(&auth, "studio_organization_id")?
        || owner.conversation_id != conversation
        || owner.root_session_id != *root
        || owner.application_revision.as_deref()
            != Some(scope(&auth, "studio_application_revision")?.as_str())
        || uuid::Uuid::parse_str(&owner.grant.project_id).is_err()
        || owner.grant.client_id.trim().is_empty()
    {
        return Err(denied());
    }
    Ok(SessionAuthContext {
        authenticator: "external-agent".into(),
        principal_type: "user".into(),
        principal_id: owner.grant.actor_id.clone(),
        subject: Some(owner.grant.actor_id),
        issuer: None,
        attributes: [
            ("browser_tenant_id", owner.grant.org_id),
            ("browser_project_id", owner.grant.project_id),
            ("agent_connection_id", owner.grant.id),
            ("agent_client_id", owner.grant.client_id),
        ]
        .into_iter()
        .map(|(key, value)| (key.into(), AuthAttributeValue::One(value)))
        .collect(),
    })
}

/// Exercise the packaged receiver with a fresh Studio-style proof. No service
/// credentials or running sandbox are needed, and no proof leaves this process.
pub fn check_p384_session() -> anyhow::Result<()> {
    use serde_json::json;
    use system_identity::{Principal, proof::SigningKey};
    use uuid::Uuid;

    let org = Uuid::new_v4().to_string();
    let claims = json!({
        "organization_id": org, "conversation_id": Uuid::new_v4().to_string(),
        "actor_id": Uuid::new_v4().to_string(), "tenant_id": "test", "project_id": "chief",
        "application_id": "system-agent", "application_revision": "test"
    });
    let grants = json!({org: {
        "tenantId": "test", "projectId": "chief", "applicationId": "system-agent", "revision": "test"
    }}).to_string();
    let principal = Principal::new("https://identity.example", "studio")?;
    let root = format!("{}{}", Uuid::new_v4(), Uuid::new_v4());
    let signer = SigningKey::derive_p384(&root, "system-to-agent")?;
    let key = signer.public_key();
    anyhow::ensure!(key.starts_with("p384:"), "Expected a P-384 session key");
    let now = std::time::UNIX_EPOCH.elapsed()?.as_secs();
    let token = signer.sign(&principal, "adam-studio", claims, now)?;
    let accepts = |key| verify_key(&token, key, &principal, "adam-studio", &grants, now).is_ok();
    anyhow::ensure!(accepts(&key), "The agent refused a valid Studio session");
    let other = SigningKey::derive_p384(&root, "agent-to-system")?;
    anyhow::ensure!(
        !accepts(&other.public_key()),
        "The agent trusted the wrong session key"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn packaged_session_check_accepts_only_the_studio_key() {
        check_p384_session().unwrap();
    }

    fn fixture() -> (serde_json::Value, String, String, u64) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let org = uuid::Uuid::new_v4().to_string();
        let conversation = uuid::Uuid::new_v4().to_string();
        let actor = uuid::Uuid::new_v4().to_string();
        let external = uuid::Uuid::new_v4().to_string();
        let claims = json!({"iss":"studio","aud":"adam-studio","sub":format!("studio:{org}:{conversation}"),"iat":now,"exp":now+60,"organization_id":org,"conversation_id":conversation,"actor_id":actor,"tenant_id":"organization-execution","project_id":"chief","application_id":"system-agent","application_revision":"qualified-revision","external_grant_id":external});
        let grants=json!({org:{"tenantId":"organization-execution","projectId":"chief","applicationId":"system-agent","revision":"qualified-revision"}}).to_string();
        (
            claims,
            grants,
            uuid::Uuid::new_v4().to_string().repeat(2),
            now,
        )
    }
    fn principal() -> system_identity::Principal {
        system_identity::Principal::new("https://identity.example", "studio").unwrap()
    }
    fn verify(
        token: &str,
        secret: &str,
        audience: &str,
        grants: &str,
        now: u64,
    ) -> Result<SessionAuthContext, AuthError> {
        let key =
            system_identity::proof::SigningKey::derive_p384(secret, "system-to-agent").unwrap();
        verify_key(
            token,
            &key.public_key(),
            &principal(),
            audience,
            grants,
            now,
        )
    }
    fn token(claims: &serde_json::Value, secret: &str) -> String {
        system_identity::proof::SigningKey::derive_p384(secret, "system-to-agent")
            .unwrap()
            .sign(
                &principal(),
                "adam-studio",
                claims,
                claims["iat"].as_u64().unwrap(),
            )
            .unwrap()
    }
    #[test]
    fn legacy_wire_assertions_are_rejected() {
        let (claims, grants, secret, now) = fixture();
        let legacy = jsonwebtoken::encode(
            &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256),
            &claims,
            &jsonwebtoken::EncodingKey::from_secret(secret.as_bytes()),
        )
        .unwrap();
        assert!(verify(&legacy, &secret, "adam-studio", &grants, now).is_err());
    }

    #[test]
    fn a_signed_dream_run_names_its_kind_and_nothing_else() {
        let (mut claims, grants, secret, now) = fixture();
        claims.as_object_mut().unwrap().remove("external_grant_id");
        let plain = verify(
            &token(&claims, &secret),
            &secret,
            "adam-studio",
            &grants,
            now,
        )
        .unwrap();
        assert!(!plain.attributes.contains_key("studio_dream_run"));
        for run in ["memory", "vocabulary", "knowledge", "signals"] {
            claims["dream_run"] = json!(run);
            let auth = verify(
                &token(&claims, &secret),
                &secret,
                "adam-studio",
                &grants,
                now,
            )
            .unwrap();
            assert_eq!(scope(&auth, "studio_dream_run").unwrap(), run);
        }
        claims["dream_run"] = json!("anything");
        assert!(
            verify(
                &token(&claims, &secret),
                &secret,
                "adam-studio",
                &grants,
                now
            )
            .is_err()
        );
    }

    #[test]
    fn a_signed_speaker_acts_for_the_turn_and_the_session_stays_the_owners() {
        let (mut claims, grants, secret, now) = fixture();
        let owner = claims["actor_id"].as_str().unwrap().to_owned();
        let plain = verify(
            &token(&claims, &secret),
            &secret,
            "adam-studio",
            &grants,
            now,
        )
        .unwrap();
        assert!(!plain.attributes.contains_key("studio_speaker_id"));
        assert_eq!(crate::client::acting_actor(&plain), Some(owner.as_str()));
        let speaker = uuid::Uuid::new_v4().to_string();
        claims["speaker_id"] = json!(speaker);
        let spoken = verify(
            &token(&claims, &secret),
            &secret,
            "adam-studio",
            &grants,
            now,
        )
        .unwrap();
        assert_eq!(scope(&spoken, "studio_actor_id").unwrap(), owner);
        assert_eq!(crate::client::acting_actor(&spoken), Some(speaker.as_str()));
        // The session's owner key is the owner's: the harness admits the turn to their session.
        assert_eq!(
            adam_harness::provider_safety::invocation_owner_key(Some(&plain)),
            adam_harness::provider_safety::invocation_owner_key(Some(&spoken))
        );
        claims["speaker_id"] = json!("not a member id");
        assert!(
            verify(
                &token(&claims, &secret),
                &secret,
                "adam-studio",
                &grants,
                now
            )
            .is_err()
        );
    }

    #[test]
    fn external_native_owner_requires_bound_grant_and_exact_root() {
        let (mut claims, grants, secret, now) = fixture();
        claims["native_external_session"] = json!("actual-native-root");
        let verified = verify(
            &token(&claims, &secret),
            &secret,
            "adam-studio",
            &grants,
            now,
        )
        .unwrap();
        assert_eq!(
            scope(&verified, "studio_native_external_session").unwrap(),
            "actual-native-root"
        );
        claims.as_object_mut().unwrap().remove("external_grant_id");
        assert!(
            verify(
                &token(&claims, &secret),
                &secret,
                "adam-studio",
                &grants,
                now
            )
            .is_err()
        );
    }
    #[test]
    fn organization_execution_keeps_human_and_external_authority() {
        let (claims, grants, secret, now) = fixture();
        let auth = verify(
            &token(&claims, &secret),
            &secret,
            "adam-studio",
            &grants,
            now,
        )
        .unwrap();
        assert_eq!(auth.principal_type, "service");
        assert_eq!(auth.principal_id, principal().gateway_subject());
        assert_eq!(
            auth.attributes.get("studio_actor_id"),
            Some(&AuthAttributeValue::One(
                claims["actor_id"].as_str().unwrap().into()
            ))
        );
        assert_eq!(
            auth.attributes.get("studio_external_grant_id"),
            Some(&AuthAttributeValue::One(
                claims["external_grant_id"].as_str().unwrap().into()
            ))
        );
    }
    #[test]
    fn unconfigured_organization_wrong_revision_and_future_identity_are_denied() {
        let (claims, grants, secret, now) = fixture();
        assert!(verify(&token(&claims, &secret), &secret, "adam-studio", "{}", now).is_err());
        let mut revision = claims.clone();
        revision["application_revision"] = json!("other-revision");
        assert!(
            verify(
                &token(&revision, &secret),
                &secret,
                "adam-studio",
                &grants,
                now
            )
            .is_err()
        );
        let mut future = claims;
        future["iat"] = json!(now + 60);
        future["exp"] = json!(now + 120);
        assert!(
            verify(
                &token(&future, &secret),
                &secret,
                "adam-studio",
                &grants,
                now
            )
            .is_err()
        );
    }
}
