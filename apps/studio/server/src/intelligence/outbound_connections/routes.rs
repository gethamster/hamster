use super::*;
use crate::auth::CurrentUser;
use axum::http::header;
use axum::{
    Json, Router,
    extract::{Path, State},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/conversations/{id}/outbound-connections",
            get(pending),
        )
        .route("/api/v1/outbound-connections/{id}", get(inspect))
        .route(
            "/api/v1/outbound-connections/{id}/challenge",
            get(challenge).post(respond),
        )
}
async fn pending(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(conversation): Path<Uuid>,
) -> AppResult<Json<Value>> {
    let org: Uuid = sqlx::query_scalar("SELECT org_id FROM agent_conversations WHERE id=$1")
        .bind(conversation)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::NotFound)?;
    match crate::integrations::conversations::load(&state, user.user_id, conversation, "read").await
    {
        Ok(_) => {}
        Err(AppError::Forbidden | AppError::NotFound) => {
            state
                .authz
                .check(user.user_id, org, org, "manage_org")
                .await?;
        }
        Err(error) => return Err(error),
    }
    let rows=sqlx::query("SELECT * FROM intelligence_outbound_connections WHERE conversation_id=$1 AND (owner_id=$2 OR ownership='organization' AND authz_permission_valid(org_id,$2,org_id,'manage_org',false,ARRAY[]::uuid[])) AND state IN('pending','approved') ORDER BY created_at DESC LIMIT 20").bind(conversation).bind(user.user_id).fetch_all(&state.pool).await?;
    let state = state.sharing_revision();
    let mut tx = state.pool.begin().await?;
    let mut requests = vec![];
    for row in rows {
        if row.get::<Option<String>, _>("attempt_id").is_none() {
            continue;
        }
        if organization::is_organization(&row) {
            organization::admin(&state, &mut tx, user.user_id, &row).await?;
        }
        match guard::valid(&state, &mut tx, &row, false).await {
            Ok(_) => {}
            Err(AppError::Forbidden | AppError::NotFound | AppError::Conflict(_)) => continue,
            Err(error) => return Err(error),
        }
        let mut value = projection(&row);
        let id: Uuid = row.get("id");
        value["challengeUrl"] = json!(format!(
            "{}/api/v1/outbound-connections/{id}/challenge",
            state.config.public_origin
        ));
        value["label"] = row.get::<Value, _>("provider")["label"].clone();
        requests.push(value);
    }
    tx.commit().await?;
    Ok(Json(json!({"requests":requests})))
}
async fn owned(state: &AppState, actor: Uuid, id: Uuid) -> AppResult<PgRow> {
    let row = sqlx::query("SELECT * FROM intelligence_outbound_connections WHERE id=$1")
        .bind(id)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::NotFound)?;
    if organization::is_organization(&row) {
        let state = &state.sharing_revision();
        let mut tx = state.pool.begin().await?;
        organization::admin(state, &mut tx, actor, &row).await?;
        tx.commit().await?;
    } else if row.get::<Option<Uuid>, _>("owner_id") != Some(actor) {
        return Err(AppError::NotFound);
    }
    Ok(row)
}
async fn inspect(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Value>> {
    let row = owned(&state, user.user_id, id).await?;
    let state = state.sharing_revision();
    let mut tx = state.pool.begin().await?;
    if organization::is_organization(&row) {
        organization::admin(&state, &mut tx, user.user_id, &row).await?;
    }
    guard::valid(&state, &mut tx, &row, false).await?;
    let mut result = projection(&row);
    if organization::is_organization(&row) {
        result["organizationScope"] = organization::review(&mut tx, &row).await?;
    }
    tx.commit().await?;
    Ok(Json(result))
}
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
async fn challenge(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<Response> {
    let row = owned(&state, user.user_id, id).await?;
    let state = state.sharing_revision();
    let mut tx = state.pool.begin().await?;
    if organization::is_organization(&row) {
        organization::admin(&state, &mut tx, user.user_id, &row).await?;
    }
    let provider = if row.get::<String, _>("state") == "denied" {
        guard::response_replay(&state, &mut tx, &row).await?
    } else {
        guard::valid(&state, &mut tx, &row, false).await?
    };
    let label = escape(&provider.label);
    let purpose = if organization::is_organization(&row) {
        let scope = organization::review(&mut tx, &row).await?;
        let names = scope["audience"]
            .as_array()
            .ok_or(AppError::Forbidden)?
            .iter()
            .map(|person| escape(person["name"].as_str().unwrap_or("Organization member")))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "Organization-owned read access for {names}. Expires {}.",
            escape(scope["expiresAt"].as_str().ok_or(AppError::Forbidden)?)
        )
    } else {
        "Allow System to read this source in your private conversation.".into()
    };
    tx.commit().await?;
    let previous = row
        .get::<Option<String>, _>("response_operation_id")
        .unwrap_or_default();
    let previous_decision = if row.get::<String, _>("state") == "denied" {
        "deny"
    } else {
        "authorize"
    };
    Ok(challenge_response(
        &label,
        &purpose,
        id,
        &previous,
        previous_decision,
    ))
}

/// Renders the outbound-connection challenge page with clickjacking protection and a strict
/// SHA-256 script-hash CSP so only this page's inline handler can execute.
fn challenge_response(
    label: &str,
    purpose: &str,
    id: Uuid,
    previous: &str,
    previous_decision: &str,
) -> Response {
    // This page carries no OAuth state, token, or framework hook. The POST is the only
    // authenticated action that can reveal the exact provider URL to its credential owner.
    let script = format!(
        "const requestId='{id}', previous='{previous}', previousDecision='{previous_decision}'; let pending=false;function operation(decision){{if(previous && decision===previousDecision)return previous;const key='outbound:'+requestId+':'+decision;let id=sessionStorage.getItem(key);if(!id){{id=crypto.randomUUID();sessionStorage.setItem(key,id);}}return id;}}async function respond(decision){{if(pending)return;pending=true;try{{const session=await fetch('/auth/session').then(r=>r.json());const response=await fetch('/api/v1/outbound-connections/'+requestId+'/challenge',{{method:'POST',headers:{{'Content-Type':'application/json','X-Studio-CSRF':session.csrfToken}},body:JSON.stringify({{decision,operationId:operation(decision)}})}});const value=await response.json();if(!response.ok)throw Error(value.error||'This connection is unavailable.');if(value.authorizationUrl)window.location.assign(value.authorizationUrl);else document.getElementById('status').textContent='Connection '+value.state+'.';}}catch(error){{document.getElementById('status').textContent=error.message;}}finally{{pending=false;}}}}document.getElementById('connect').onclick=()=>respond('authorize');document.getElementById('deny').onclick=()=>respond('deny');document.getElementById('revoke').onclick=()=>respond('revoke');"
    );
    let script_hash = STANDARD.encode(Sha256::digest(script.as_bytes()));
    let html = format!(
        r#"<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width"><title>Connect {label}</title><main><h1>Connect {label}</h1><p>{purpose}</p><button id="connect">Authorize connection</button><button id="deny">Decline</button><button id="revoke">Revoke</button><p id="status" role="status"></p></main><script>{script}</script></html>"#
    );
    let mut response = Html(html).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
        .headers_mut()
        .insert(header::REFERRER_POLICY, "no-referrer".parse().unwrap());
    response
        .headers_mut()
        .insert(header::X_FRAME_OPTIONS, "DENY".parse().unwrap());
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        format!(
            "default-src 'none'; script-src 'sha256-{script_hash}'; connect-src 'self'; frame-ancestors 'none'; form-action 'none'; base-uri 'none'; object-src 'none'"
        )
        .parse()
        .expect("challenge CSP header"),
    );
    response
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ResponseInput {
    operation_id: String,
    decision: String,
}
async fn respond(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(input): Json<ResponseInput>,
) -> AppResult<Response> {
    crate::integrations::operations::validate_operation(&input.operation_id)?;
    if !["authorize", "deny", "revoke"].contains(&input.decision.as_str()) {
        return Err(AppError::Invalid("Choose a connection response.".into()));
    }
    let current = owned(&state, user.user_id, id).await?;
    // Revocation is still available to the credential owner after work/source access is lost.
    if input.decision == "revoke" {
        let mut tx = state.pool.begin().await?;
        if organization::is_organization(&current) {
            organization::admin(&state, &mut tx, user.user_id, &current).await?;
        }
        let current = load(&mut tx, id).await?;
        if organization::is_organization(&current) {
            organization::respond(&mut tx, &current, user.user_id, "revoke").await?;
        }
        sqlx::query("UPDATE intelligence_outbound_connections SET state='revoked',revoked_at=coalesce(revoked_at,now()) WHERE id=$1").bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        if current.get::<Option<String>, _>("attempt_id").is_some()
            && current
                .get::<Option<DateTime<Utc>>, _>("verified_at")
                .is_none()
        {
            deliver_decline(&state, context(&current)?.actor_id, &current).await?;
        }
        return Ok(private_json(json!({"id":id,"state":"revoked"})));
    }
    let ctx = context(&current)?;
    let conversation = ctx.conversation_id.ok_or(AppError::Forbidden)?;
    let history = crate::integrations::conversations::history_as(
        &state,
        if organization::is_organization(&current) {
            ctx.actor_id
        } else {
            user.user_id
        },
        conversation,
    )
    .await?;
    let scope = format!("outbound-{id}");
    let attempt = current
        .get::<Option<String>, _>("attempt_id")
        .ok_or(AppError::Conflict(
            "The native sign-in challenge is not committed yet.".into(),
        ))?;
    let matches: Vec<_> = history["events"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| {
            e["type"] == "authorization.required"
                && e["data"]["name"] == scope
                && e["data"]["attemptId"] == attempt
        })
        .collect();
    if matches.len() != 1 {
        return Err(AppError::Conflict(
            "The exact native sign-in challenge is unavailable.".into(),
        ));
    }
    let event_id = matches[0]["meta"]["id"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or(AppError::Forbidden)?;
    let mut tx = state.pool.begin().await?;
    c::authorize(&state, &mut tx, &ctx, current.get("target_id"), "read").await?;
    if organization::is_organization(&current) {
        organization::admin(&state, &mut tx, user.user_id, &current).await?;
    }
    let row = load(&mut tx, id).await?;
    if input.decision == "deny" && row.get::<String, _>("state") == "denied" {
        guard::response_replay(&state, &mut tx, &row).await?;
    } else {
        guard::valid(&state, &mut tx, &row, false).await?;
    }
    if row.get::<Option<String>, _>("attempt_id").as_deref() != Some(attempt.as_str()) {
        return Err(AppError::Forbidden);
    }
    let desired = if input.decision == "authorize" {
        "approved"
    } else {
        "denied"
    };
    if let Some(operation) = row.get::<Option<String>, _>("response_operation_id") {
        if operation != input.operation_id || row.get::<String, _>("state") != desired {
            return Err(AppError::Conflict(
                "This connection already has a human response.".into(),
            ));
        }
    } else {
        if organization::is_organization(&row) {
            organization::respond(&mut tx, &row, user.user_id, &input.decision).await?;
        }
        sqlx::query("UPDATE intelligence_outbound_connections SET state=$2,response_operation_id=$3,responded_at=now(),native_event_id=$4 WHERE id=$1 AND state='pending'").bind(id).bind(desired).bind(&input.operation_id).bind(event_id).execute(&mut *tx).await?;
    }
    let url = row
        .get::<Option<String>, _>("authorization_url")
        .ok_or(AppError::Forbidden)?;
    tx.commit().await?;
    if desired == "denied" {
        deliver_decline(
            &state,
            if organization::is_organization(&row) {
                ctx.actor_id
            } else {
                user.user_id
            },
            &row,
        )
        .await?;
    }
    let mut result = json!({"id":id,"state":desired});
    if desired == "approved" {
        result["authorizationUrl"] = json!(url);
    }
    Ok(private_json(result))
}

fn private_json(value: Value) -> Response {
    let mut response = Json(value).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
        .headers_mut()
        .insert(header::REFERRER_POLICY, "no-referrer".parse().unwrap());
    response
}

async fn deliver_decline(state: &AppState, actor: Uuid, row: &PgRow) -> AppResult<()> {
    if row
        .get::<Option<DateTime<Utc>>, _>("decline_delivered_at")
        .is_some()
    {
        return Ok(());
    }
    let id: Uuid = row.get("id");
    let mut callback = url::Url::parse(
        &row.get::<Option<String>, _>("callback_url")
            .ok_or(AppError::Forbidden)?,
    )
    .map_err(|_| AppError::Forbidden)?;
    let authorization = url::Url::parse(
        &row.get::<Option<String>, _>("authorization_url")
            .ok_or(AppError::Forbidden)?,
    )
    .map_err(|_| AppError::Forbidden)?;
    let oauth_state = authorization
        .query_pairs()
        .find(|(key, _)| key == "state")
        .map(|(_, value)| value.into_owned())
        .ok_or(AppError::Forbidden)?;
    callback
        .query_pairs_mut()
        .append_pair("error", "access_denied")
        .append_pair("state", &oauth_state);
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|_| {
            AppError::Unavailable(
                "The original work could not receive the decline. Retry this response.".into(),
            )
        })?;
    let delivered = client
        .get(callback)
        .send()
        .await
        .is_ok_and(|response| response.status().is_success());
    if !delivered {
        // A lost HTTP response never creates a new attempt. Reconcile against the exact
        // committed native callback event; completion here means callback consumption only.
        let ctx = context(row)?;
        let history = crate::integrations::conversations::history_as(
            state,
            actor,
            ctx.conversation_id.ok_or(AppError::Forbidden)?,
        )
        .await?;
        let scope = format!("outbound-{id}");
        let attempt = row
            .get::<Option<String>, _>("attempt_id")
            .ok_or(AppError::Forbidden)?;
        if !history["events"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|event| {
                event["type"] == "authorization.completed"
                    && event["data"]["name"] == scope
                    && event["data"]["attemptId"] == attempt
            })
        {
            return Err(AppError::Unavailable(
                "The original work has not acknowledged the decline. Retry this response.".into(),
            ));
        }
    }
    sqlx::query("UPDATE intelligence_outbound_connections SET decline_delivered_at=coalesce(decline_delivered_at,now()) WHERE id=$1 AND state IN('denied','revoked')").bind(id).execute(&state.pool).await?;
    Ok(())
}

#[cfg(test)]
mod challenge_header_tests {
    use super::*;
    use axum::body::to_bytes;

    #[tokio::test]
    async fn challenge_response_sets_clickjacking_and_matching_script_hash_csp() {
        let id = Uuid::new_v4();
        let response = challenge_response(
            "Linear",
            "Allow System to read this source in your private conversation.",
            id,
            "op-123",
            "authorize",
        );
        assert_eq!(response.headers()[header::X_FRAME_OPTIONS], "DENY");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(response.headers()[header::REFERRER_POLICY], "no-referrer");

        let csp = response.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .expect("utf-8 CSP")
            .to_owned();
        assert!(csp.contains("default-src 'none'"), "{csp}");
        assert!(csp.contains("frame-ancestors 'none'"), "{csp}");
        assert!(csp.contains("connect-src 'self'"), "{csp}");
        assert!(csp.contains("base-uri 'none'"), "{csp}");
        assert!(csp.contains("object-src 'none'"), "{csp}");

        let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        let html = String::from_utf8(body.to_vec()).unwrap();
        let script = html
            .split("<script>")
            .nth(1)
            .and_then(|rest| rest.split("</script>").next())
            .expect("inline script");
        let expected_hash = STANDARD.encode(Sha256::digest(script.as_bytes()));
        assert!(
            csp.contains(&format!("script-src 'sha256-{expected_hash}'")),
            "CSP script hash must match inline script: {csp}"
        );
    }
}
