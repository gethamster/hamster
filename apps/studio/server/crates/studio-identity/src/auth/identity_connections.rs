//! Explicit provider connections prove both the current account and the external identity.
use super::{identity::segment, identity_admin, *};
use axum::extract::Path;
use reqwest::Method;

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/identity/me/providers", get(list))
        .route("/api/v1/identity/me/providers/{id}", post(begin))
        .route("/api/v1/identity/me/providers/{id}/callback", get(callback))
}
async fn choices(s: &AppState) -> AppResult<Vec<Value>> {
    let rows = sqlx::query("SELECT id,name FROM identity_providers ORDER BY name")
        .fetch_all(&s.pool)
        .await?;
    let mut values = rows
        .iter()
        .map(|r| json!({"id":r.get::<String,_>("id"),"name":r.get::<String,_>("name")}))
        .collect::<Vec<_>>();
    if let Ok(id) = std::env::var("STUDIO_ZITADEL_UPSTREAM_IDP_ID")
        && !values.iter().any(|p| p["id"] == id)
    {
        values.push(json!({"id":id,"name":"Hamster"}));
    }
    Ok(values)
}
async fn list(State(s): State<AppState>, u: CurrentUser) -> AppResult<Json<Value>> {
    let (z, subject) = identity_admin::own_subject_read(&s, &u).await?;
    let links = z
        .request(
            Method::POST,
            &format!("/v2/users/{}/links/_search", segment(&subject)?),
            Some(json!({})),
        )
        .await?;
    let values = choices(&s)
        .await?
        .into_iter()
        .map(|mut p| {
            p["connected"] = json!(
                links["result"]
                    .as_array()
                    .is_some_and(|links| links.iter().any(|link| link["idpId"] == p["id"]))
            );
            p
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({"providers":values})))
}
async fn begin(
    State(s): State<AppState>,
    u: CurrentUser,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    let (z, subject) = identity_admin::own_subject(&s, &u).await?;
    segment(&id)?;
    if !choices(&s).await?.iter().any(|p| p["id"] == id) {
        return Err(AppError::Forbidden);
    }
    let flow = identity_admin::enroll_flow(&s, &u, &subject, "provider", Some(&id)).await?;
    let callback = format!(
        "{}/api/v1/identity/me/providers/{id}/callback?flow={flow}",
        s.config.public_origin
    );
    let value = z
        .request(
            Method::POST,
            "/v2/idp_intents",
            Some(json!({"idpId":id,"urls":{"successUrl":callback,"failureUrl":callback}})),
        )
        .await?;
    Ok(Json(json!({"redirectUrl":value["authUrl"]})))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Callback {
    flow: String,
    id: Option<String>,
    token: Option<String>,
    idp_intent_id: Option<String>,
    idp_intent_token: Option<String>,
    error: Option<String>,
}
fn verified_link(intent: &Value, provider: &str, subject: &str) -> AppResult<Option<Value>> {
    if intent["idpInformation"]["idpId"] != provider {
        return Err(AppError::Unauthorized);
    }
    if let Some(existing) = intent["userId"].as_str().filter(|v| !v.is_empty()) {
        return if existing == subject {
            Ok(None)
        } else {
            Err(AppError::Conflict(
                "This provider is connected to another account.".into(),
            ))
        };
    }
    let links = intent
        .pointer("/createUser/human/idpLinks")
        .or_else(|| intent.pointer("/addHumanUser/idpLinks"))
        .and_then(Value::as_array)
        .ok_or(AppError::Unauthorized)?;
    let link = links
        .iter()
        .find(|link| link["idpId"] == provider)
        .ok_or(AppError::Unauthorized)?;
    let external = link["userId"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 200)
        .ok_or(AppError::Unauthorized)?;
    let name = link["userName"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(external);
    Ok(Some(
        json!({"idpId":provider,"userId":external,"userName":name}),
    ))
}
async fn connect(s: &AppState, u: CurrentUser, provider: &str, i: Callback) -> AppResult<()> {
    if i.error.is_some() {
        return Err(AppError::Unauthorized);
    }
    let (z, subject) = identity_admin::own_subject(s, &u).await?;
    identity_admin::consume_enrollment(s, &u, &subject, "provider", &i.flow, Some(provider))
        .await?;
    let id =
        i.id.as_deref()
            .or(i.idp_intent_id.as_deref())
            .ok_or(AppError::Unauthorized)?;
    let token = i
        .token
        .as_deref()
        .or(i.idp_intent_token.as_deref())
        .ok_or(AppError::Unauthorized)?;
    let intent = z
        .request(
            Method::POST,
            &format!("/v2/idp_intents/{}", segment(id)?),
            Some(json!({"idpIntentToken":token})),
        )
        .await?;
    if let Some(link) = verified_link(&intent, provider, &subject)? {
        z.request(
            Method::POST,
            &format!("/v2/users/{}/links", segment(&subject)?),
            Some(json!({"idpLink":link})),
        )
        .await?;
    }
    super::identity::audit_identity(
        s,
        u.user_id,
        "identity.provider.connect",
        json!({"provider":provider}),
    )
    .await?;
    Ok(())
}
async fn callback(
    State(s): State<AppState>,
    u: CurrentUser,
    Path(id): Path<String>,
    Query(i): Query<Callback>,
) -> Response {
    let location = match connect(&s, u, &id, i).await {
        Ok(()) => "/?identityConnected=1",
        Err(AppError::ReauthenticationRequired) => "/?identityConnectionError=reauthenticate",
        Err(AppError::Conflict(_)) => "/?identityConnectionError=conflict",
        Err(_) => "/?identityConnectionError=failed",
    };
    axum::response::Redirect::to(location).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn connections_use_provider_proof_not_matching_email() {
        let intent = json!({"idpInformation":{"idpId":"hamster"},"addHumanUser":{"email":{"email":"same@example.test"},"idpLinks":[{"idpId":"hamster","userId":"external-user","userName":"Owner"}]}});
        assert_eq!(
            verified_link(&intent, "hamster", "local-user")
                .unwrap()
                .unwrap()["userId"],
            "external-user"
        );
        assert!(verified_link(&intent, "different-provider", "local-user").is_err());
        let linked = json!({"idpInformation":{"idpId":"hamster"},"userId":"another-user"});
        assert!(matches!(
            verified_link(&linked, "hamster", "local-user"),
            Err(AppError::Conflict(_))
        ));
    }
}
