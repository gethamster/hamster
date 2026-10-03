use super::*;
use crate::auth::CurrentUser;
use axum::{
    extract::Query,
    http::StatusCode,
    response::{Html, IntoResponse, Response},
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
    let mut result=(status,Html(format!(r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Connect your agent · Studio</title><style>body{{font:1rem/1.6 system-ui;margin:3rem auto;padding:0 1.25rem;max-width:38rem;color:#222}}label,select{{display:block}}select,button{{font:inherit;padding:.6rem;margin:.5rem 0}}button{{cursor:pointer}}a{{color:inherit}}#error{{color:#a00}}</style></head><body><main>{body}</main></body></html>"#))).into_response();
    result.headers_mut().insert(header::CONTENT_SECURITY_POLICY,format!("default-src 'none'; script-src 'nonce-{nonce}'; style-src 'unsafe-inline'; connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'").parse().map_err(|_|AppError::Internal(anyhow::anyhow!("invalid consent policy")))?);
    Ok(result)
}
pub(super) async fn page(
    State(state): State<AppState>,
    user: Result<CurrentUser, AppError>,
    Query(request): Query<oauth::AuthorizationRequest>,
) -> AppResult<Response> {
    let client = request.validate(&state)?;
    let nonce = random()?;
    let user = match user {
        Ok(user) => user,
        Err(AppError::Unauthorized) => {
            return html(
                StatusCode::UNAUTHORIZED,
                format!(
                    r#"<h1>Connect {}</h1><p>Sign in to this Studio instance, then continue here.</p><p><a href="/auth/login" target="_blank" rel="noopener noreferrer">Sign in with Google</a></p><button id="continue">Continue</button><script nonce="{nonce}">document.getElementById('continue').onclick=()=>location.reload();</script>"#,
                    escape(&client.name)
                ),
                &nonce,
            );
        }
        Err(error) => return Err(error),
    };
    let projects = state.authz.accessible_projects(user.user_id).await?;
    if projects.is_empty() {
        return html(StatusCode::FORBIDDEN,"<h1>No project access</h1><p>Ask your administrator for project access before connecting an agent.</p>".into(),&nonce);
    }
    let choices = projects
        .iter()
        .map(|p| {
            format!(
                "<option value=\"{}\">{}</option>",
                escape(p["id"].as_str().unwrap_or_default()),
                escape(p["name"].as_str().unwrap_or_default())
            )
        })
        .collect::<String>();
    let identity=sqlx::query("SELECT s.csrf_token,u.name FROM browser_sessions s JOIN users u ON u.id=s.user_id WHERE s.id=$1 AND s.user_id=$2 AND s.expires_at>now()")
        .bind(user.session_id).bind(user.user_id).fetch_optional(&state.pool).await?.ok_or(AppError::Unauthorized)?;
    let bootstrap = json!({"request":request,"csrf":identity.get::<String,_>("csrf_token")})
        .to_string()
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026");
    html(
        StatusCode::OK,
        format!(
            r#"<h1>Connect {}</h1><p>Signed in as {}.</p><p>This agent will act with your current permissions in the selected project. It can read and update shared work, submit builds, and make decisions you are authorized to make. Selected project content will be sent to the agent's provider.</p><p>The connection expires in 30 days. You can revoke it at any time in Studio settings.</p><form id="consent"><label for="project">Project</label><select id="project" required><option value="" disabled selected>Select a project</option>{choices}</select><button type="submit">Connect agent</button> <button type="button" id="deny">Cancel</button></form><p id="error" role="alert"></p><script nonce="{nonce}">const input={bootstrap};async function decide(approve){{document.querySelectorAll('button').forEach(b=>b.disabled=true);try{{const response=await fetch('/oauth/authorize',{{method:'POST',headers:{{'Content-Type':'application/json','X-Foundry-CSRF':input.csrf}},body:JSON.stringify({{request:input.request,projectId:document.getElementById('project').value||null,approve}})}});const result=await response.json();if(!response.ok)throw new Error(result.error||'Unable to connect.');location.assign(result.redirectUrl);}}catch(error){{document.getElementById('error').textContent=error.message;document.querySelectorAll('button').forEach(b=>b.disabled=false);}}}}document.getElementById('consent').onsubmit=event=>{{event.preventDefault();decide(true);}};document.getElementById('deny').onclick=()=>decide(false);</script>"#,
            escape(&client.name),
            escape(&identity.get::<String, _>("name"))
        ),
        &nonce,
    )
}
