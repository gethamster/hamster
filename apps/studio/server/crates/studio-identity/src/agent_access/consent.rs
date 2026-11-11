use super::*;
use crate::auth::CurrentUser;
use axum::{
    extract::Query,
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse, Redirect, Response},
};
use serde_json::json;

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
fn html(status: StatusCode, body: String, nonce: &str) -> AppResult<Response> {
    let mut result=(status,Html(format!(r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Connect your agent · Studio</title><style>body{{font:1rem/1.6 system-ui;margin:3rem auto;padding:0 1.25rem;max-width:38rem;color:#222}}button{{font:inherit;padding:.6rem;margin:.5rem 0}}button{{cursor:pointer}}a{{color:inherit}}#error{{color:#a00}}</style></head><body><main>{body}</main></body></html>"#))).into_response();
    result.headers_mut().insert(header::CONTENT_SECURITY_POLICY,format!("default-src 'none'; script-src 'nonce-{nonce}'; style-src 'unsafe-inline'; connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'").parse().map_err(|_|AppError::Internal(anyhow::anyhow!("invalid consent policy")))?);
    Ok(result)
}
pub(super) async fn page(
    State(state): State<AppState>,
    user: Result<CurrentUser, AppError>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    Query(request): Query<oauth::AuthorizationRequest>,
) -> AppResult<Response> {
    let client = request.validate(&state).await?;
    let metadata = headers
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value.split(',').any(|item| {
                item.split(';')
                    .next()
                    .is_some_and(|media| media.trim() == "application/json")
            })
        });
    let nonce = random()?;
    let user = match user {
        Ok(user) => user,
        Err(AppError::Unauthorized) if metadata => return Err(AppError::Unauthorized),
        Err(AppError::Unauthorized) => {
            let here = uri.path_and_query().map(|p| p.as_str()).unwrap_or_default();
            // The dedicated identity service returns here after sign-in. Other sign-in modes
            // land on Studio's home page, so they sign in beside this page instead.
            let body = match crate::auth::consent_return(here) {
                Some(path) if crate::auth::identity::IdentityConfig::from_env()?.is_some() => {
                    let next: String =
                        url::form_urlencoded::byte_serialize(path.as_bytes()).collect();
                    format!(
                        r#"<h1>Connect {}</h1><p>Sign in to this Studio instance to continue.</p><p><a href="/auth/login?next={}">Sign in</a></p>"#,
                        escape(&client.name),
                        escape(&next)
                    )
                }
                _ => format!(
                    r#"<h1>Connect {}</h1><p>Sign in to this Studio instance, then continue here.</p><p><a href="/auth/login" target="_blank" rel="noopener noreferrer">Sign in</a></p><button id="continue">Continue</button><script nonce="{nonce}">document.getElementById('continue').onclick=()=>location.reload();</script>"#,
                    escape(&client.name)
                ),
            };
            return html(StatusCode::UNAUTHORIZED, body, &nonce);
        }
        Err(error) => return Err(error),
    };
    let projects: Vec<_> = state
        .authz
        .accessible_projects(user.user_id)
        .await?
        .into_iter()
        .filter(|project| project["archived"] != true)
        .collect();
    // An organization admin with no active project can create one here.
    let creatable = if projects.is_empty() {
        admin_organizations(&state, user.user_id).await?
    } else {
        Vec::new()
    };
    if projects.is_empty() && creatable.is_empty() {
        const NO_PROJECT: &str = "You aren't in a project yet. An organization admin has to add you to one before you can connect an agent.";
        if metadata {
            return Ok((StatusCode::FORBIDDEN, Json(json!({"error":NO_PROJECT}))).into_response());
        }
        return html(
            StatusCode::FORBIDDEN,
            format!("<h1>No project yet</h1><p>{NO_PROJECT}</p>"),
            &nonce,
        );
    }
    if !metadata {
        // The fragment carries the original public OAuth parameters without
        // exposing them in asset requests or referrers. No grant is made here.
        let fragment = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("request", uri.query().unwrap_or_default())
            .finish();
        return Ok(Redirect::to(&format!("/agent-consent#{fragment}")).into_response());
    }
    let identity=sqlx::query("SELECT s.csrf_token,u.name FROM browser_sessions s JOIN users u ON u.id=s.user_id WHERE s.id=$1 AND s.user_id=$2 AND s.expires_at>now()")
        .bind(user.session_id).bind(user.user_id).fetch_optional(&state.pool).await?.ok_or(AppError::Unauthorized)?;
    let mut response = Json(json!({
        "client": {"name":client.name,"verified":client.verified,"publisher":client.publisher,
            "redirectHost":registration::redirect_host(&request.redirect_uri)},
        "userName":identity.get::<String,_>("name"),
        "projects":projects.iter().map(|project| json!({"id":project["id"],"name":project["name"],"orgId":project["orgId"]})).collect::<Vec<_>>(),
        "createProjectIn":creatable,
        "request":request,"csrfToken":identity.get::<String,_>("csrf_token")
    })).into_response();
    response
        .headers_mut()
        .insert(header::VARY, "Accept".parse().expect("static header"));
    Ok(response)
}

/// Organizations where the member may create a project (`manage_org`), by name.
async fn admin_organizations(state: &AppState, user: Uuid) -> AppResult<Vec<serde_json::Value>> {
    let orgs: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT o.id,o.name FROM organizations o JOIN memberships m ON m.org_id=o.id WHERE m.user_id=$1 AND m.active ORDER BY o.name",
    )
    .bind(user)
    .fetch_all(&state.pool)
    .await?;
    let mut admin = Vec::new();
    for (id, name) in orgs {
        match state.authz.check(user, id, id, "manage_org").await {
            Ok(_) => admin.push(json!({"id": id, "name": name})),
            Err(AppError::Forbidden | AppError::NotFound) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(admin)
}
