//! Only Studio's signed organization/conversation principal can enter this Eve
//! host. A configured execution namespace is independent of repository access.
use adam::channel::http::ChannelRequest;
use adam::channels::auth::{AuthError, AuthErrorOptions};
use adam_protocol::{AuthAttributeValue, SessionAuthContext};
use serde::Deserialize;
use std::collections::BTreeMap;

/// Read persisted integration contexts using Studio names without changing their scope.
/// Wire assertions are verified separately and accept only canonical Studio identities.
pub(crate) fn canonical_studio_auth(
    auth: &SessionAuthContext,
) -> anyhow::Result<SessionAuthContext> {
    let mut canonical = auth.clone();
    if auth.authenticator == "foundry-service" {
        anyhow::ensure!(
            auth.principal_type == "service"
                && auth
                    .issuer
                    .as_deref()
                    .is_none_or(|issuer| issuer == "foundry")
                && auth.principal_id.starts_with("foundry:")
                && auth
                    .subject
                    .as_ref()
                    .is_none_or(|subject| subject == &auth.principal_id),
            "Inconsistent legacy Studio identity"
        );
        canonical.authenticator = "studio-service".into();
        canonical.issuer = auth.issuer.as_ref().map(|_| "studio".into());
        canonical.principal_id = auth.principal_id.replacen("foundry:", "studio:", 1);
        canonical.subject = auth
            .subject
            .as_ref()
            .map(|_| canonical.principal_id.clone());
    }
    if canonical.authenticator == "studio-service" {
        anyhow::ensure!(
            canonical
                .issuer
                .as_deref()
                .is_none_or(|issuer| issuer == "studio")
                && !canonical.principal_id.starts_with("foundry:"),
            "Inconsistent Studio identity"
        );
        for suffix in [
            "actor_id",
            "organization_id",
            "conversation_id",
            "application_id",
            "application_revision",
            "external_grant_id",
            "native_external_session",
            "automation_grant_id",
            "invocation_id",
            "initiating_actor_id",
        ] {
            let legacy = format!("foundry_{suffix}");
            let current = format!("studio_{suffix}");
            if let Some(value) = canonical.attributes.remove(&legacy) {
                anyhow::ensure!(
                    canonical
                        .attributes
                        .get(&current)
                        .is_none_or(|existing| existing == &value),
                    "Conflicting Studio identity attribute: {current}"
                );
                canonical.attributes.insert(current, value);
            }
        }
    }
    Ok(canonical)
}

#[derive(Debug, Clone, Deserialize)]
struct Claims {
    iss: String,
    sub: String,
    exp: u64,
    iat: u64,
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
    #[serde(default)]
    automation_grant_id: Option<String>,
    #[serde(default)]
    invocation_id: Option<String>,
    #[serde(default)]
    initiating_actor_id: Option<String>,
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

fn verify(
    token: &str,
    secret: &str,
    audience: &str,
    grants: &str,
    now: u64,
) -> Result<SessionAuthContext, AuthError> {
    if secret.len() < 32 || token.len() > 4096 || audience.is_empty() {
        return Err(unauthenticated());
    }
    let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::HS256);
    validation.set_issuer(&["studio"]);
    validation.set_audience(&[audience]);
    validation.leeway = 0;
    let claims = jsonwebtoken::decode::<Claims>(
        token,
        &jsonwebtoken::DecodingKey::from_secret(secret.as_bytes()),
        &validation,
    )
    .map_err(|_| unauthenticated())?
    .claims;
    if claims.iat > now
        || claims.exp <= claims.iat
        || claims.exp - claims.iat > 90
        || claims.exp <= now
        || [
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
        || claims.sub
            != format!(
                "studio:{}:{}",
                claims.organization_id, claims.conversation_id
            )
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
    let continuation = [
        claims.automation_grant_id.as_ref(),
        claims.invocation_id.as_ref(),
        claims.initiating_actor_id.as_ref(),
    ];
    if continuation.iter().any(|id| id.is_some())
        && (claims.external_grant_id.is_some()
            || claims.native_external_session.is_some()
            || continuation.iter().any(|id| {
                id.is_none_or(|value| {
                    uuid::Uuid::parse_str(value).is_err()
                        || uuid::Uuid::parse_str(value).is_ok_and(|id| id.to_string() != *value)
                })
            }))
    {
        return Err(denied());
    }
    let mut attributes = BTreeMap::new();
    for (key, value) in [
        ("studio_automation_grant_id", claims.automation_grant_id),
        ("studio_invocation_id", claims.invocation_id),
        ("studio_initiating_actor_id", claims.initiating_actor_id),
    ] {
        if let Some(value) = value {
            attributes.insert(key.into(), AuthAttributeValue::One(value));
        }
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
    Ok(SessionAuthContext {
        attributes,
        authenticator: "studio-service".into(),
        issuer: Some(claims.iss),
        principal_id: claims.sub.clone(),
        principal_type: "service".into(),
        subject: Some(claims.sub),
    })
}

fn authenticate_signed_for(
    request: &ChannelRequest,
    work: bool,
) -> Result<SessionAuthContext, AuthError> {
    if request.header("cookie").is_some()
        || request.header("authorization").is_some()
        || !(work
            && request
                .path()
                .starts_with("/internal/channels/work/session/")
            || !work
                && (request.path() == "/eve/v1/session"
                    || request.path().starts_with("/eve/v1/session/")
                    || request.path() == "/eve/v1/info"))
    {
        return Err(denied());
    }
    let token = request
        .header("x-studio-assertion")
        .ok_or_else(unauthenticated)?;
    let secret =
        crate::integration_config::var("ADAM_STUDIO_SERVICE_SECRET").map_err(|_| denied())?;
    let audience = crate::integration_config::var("ADAM_STUDIO_SERVICE_AUDIENCE")
        .unwrap_or_else(|_| "adam-studio".into());
    let grants = crate::integration_config::var("ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON")
        .map_err(|_| denied())?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| denied())?
        .as_secs();
    let auth = verify(token, &secret, &audience, &grants, now)?;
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

/// Static callers may authenticate ordinary Studio sessions only.
fn authenticate_signed(request: &ChannelRequest) -> Result<SessionAuthContext, AuthError> {
    authenticate_signed_for(request, false)
}

/// Work continuation requires every server-issued automation identity component.
pub fn authenticate_work(request: &ChannelRequest) -> Result<SessionAuthContext, AuthError> {
    let auth = authenticate_signed_for(request, true)?;
    for key in [
        "studio_automation_grant_id",
        "studio_invocation_id",
        "studio_initiating_actor_id",
    ] {
        scope(&auth, key)?;
    }
    if auth.attributes.contains_key("studio_external_grant_id") {
        return Err(denied());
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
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
    fn token(claims: &serde_json::Value, secret: &str) -> String {
        jsonwebtoken::encode(
            &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256),
            claims,
            &jsonwebtoken::EncodingKey::from_secret(secret.as_bytes()),
        )
        .unwrap()
    }
    #[test]
    fn persisted_legacy_identity_preserves_every_authority_attribute() {
        let (claims, grants, secret, now) = fixture();
        let expected = verify(
            &token(&claims, &secret),
            &secret,
            "adam-studio",
            &grants,
            now,
        )
        .unwrap();
        let serialized = serde_json::to_value(&expected)
            .unwrap()
            .to_string()
            .replace("studio", "foundry");
        let legacy: SessionAuthContext = serde_json::from_str(&serialized).unwrap();
        let canonical = canonical_studio_auth(&legacy).unwrap();
        assert_eq!(canonical, expected);
        assert_eq!(
            scope(&canonical, "studio_external_grant_id").unwrap(),
            claims["external_grant_id"]
        );
        assert_eq!(legacy.authenticator, "foundry-service");
        // Normalization never mutates the stored active turn's original grant.
        assert!(legacy.attributes.contains_key("foundry_external_grant_id"));
    }

    #[test]
    fn persisted_legacy_automation_keeps_executor_grant_and_invocation() {
        let (mut claims, grants, secret, now) = fixture();
        claims.as_object_mut().unwrap().remove("external_grant_id");
        for key in [
            "automation_grant_id",
            "invocation_id",
            "initiating_actor_id",
        ] {
            claims[key] = json!(uuid::Uuid::new_v4().to_string());
        }
        let expected = verify(
            &token(&claims, &secret),
            &secret,
            "adam-studio",
            &grants,
            now,
        )
        .unwrap();
        let serialized = serde_json::to_string(&expected)
            .unwrap()
            .replace("studio", "foundry");
        let legacy: SessionAuthContext = serde_json::from_str(&serialized).unwrap();
        let canonical = canonical_studio_auth(&legacy).unwrap();
        assert_eq!(canonical, expected);
        for key in [
            "automation_grant_id",
            "invocation_id",
            "initiating_actor_id",
            "actor_id",
        ] {
            assert_eq!(
                scope(&canonical, &format!("studio_{key}")).unwrap(),
                claims[key]
            );
        }
    }

    #[test]
    fn conflicting_aliases_and_mixed_principals_fail_closed() {
        let (claims, grants, secret, now) = fixture();
        let expected = verify(
            &token(&claims, &secret),
            &secret,
            "adam-studio",
            &grants,
            now,
        )
        .unwrap();
        for suffix in [
            "actor_id",
            "organization_id",
            "conversation_id",
            "external_grant_id",
            "automation_grant_id",
        ] {
            let mut mixed = expected.clone();
            mixed.attributes.insert(
                format!("foundry_{suffix}"),
                AuthAttributeValue::One("different".into()),
            );
            // A missing canonical grant must retain the legacy narrowing attribute.
            if expected
                .attributes
                .contains_key(&format!("studio_{suffix}"))
            {
                assert!(canonical_studio_auth(&mixed).is_err());
            } else {
                assert_eq!(
                    scope(
                        &canonical_studio_auth(&mixed).unwrap(),
                        &format!("studio_{suffix}")
                    )
                    .unwrap(),
                    "different"
                );
            }
        }
        let mut mixed = expected;
        mixed.authenticator = "foundry-service".into();
        assert!(canonical_studio_auth(&mixed).is_err());
    }

    #[test]
    fn legacy_wire_assertions_are_rejected() {
        let (mut claims, grants, secret, now) = fixture();
        claims["iss"] = json!("foundry");
        claims["sub"] = json!(
            claims["sub"]
                .as_str()
                .unwrap()
                .replace("studio:", "foundry:")
        );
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
    fn signed_automation_continuation_preserves_executor_and_rejects_partial_authority() {
        let (mut claims, grants, secret, now) = fixture();
        claims.as_object_mut().unwrap().remove("external_grant_id");
        let grant = uuid::Uuid::new_v4().to_string();
        let invocation = uuid::Uuid::new_v4().to_string();
        let initiating_actor = uuid::Uuid::new_v4().to_string();
        claims["automation_grant_id"] = json!(grant);
        claims["invocation_id"] = json!(invocation);
        claims["initiating_actor_id"] = json!(initiating_actor);
        let auth = verify(
            &token(&claims, &secret),
            &secret,
            "adam-studio",
            &grants,
            now,
        )
        .unwrap();
        assert_eq!(scope(&auth, "studio_actor_id").unwrap(), claims["actor_id"]);
        assert_eq!(scope(&auth, "studio_automation_grant_id").unwrap(), grant);
        assert_eq!(scope(&auth, "studio_invocation_id").unwrap(), invocation);
        assert_eq!(
            scope(&auth, "studio_initiating_actor_id").unwrap(),
            initiating_actor
        );
        for invalid in ["partial", "invalid", "noncanonical", "external"] {
            let mut bad = claims.clone();
            match invalid {
                "partial" => {
                    bad.as_object_mut().unwrap().remove("invocation_id");
                }
                "invalid" => bad["automation_grant_id"] = json!("model-selected-authority"),
                "noncanonical" => bad["invocation_id"] = json!(invocation.to_uppercase()),
                _ => bad["external_grant_id"] = json!(uuid::Uuid::new_v4().to_string()),
            }
            assert!(
                verify(&token(&bad, &secret), &secret, "adam-studio", &grants, now).is_err(),
                "{invalid}"
            );
        }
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
        assert_eq!(auth.principal_id, claims["sub"].as_str().unwrap());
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
