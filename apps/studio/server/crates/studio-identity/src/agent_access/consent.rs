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
/// Studio's stone palette from the web app, kept to what a sign-in page needs.
const STYLE: &str = ":root{color-scheme:light dark;--bg:#fafaf9;--fg:#0c0a09;--muted:#44403c;--card:#fff;--line:#e7e5e4;--primary:#292524;--on-primary:#fafaf9;--ring:#78716c;--danger:#b91c1c}@media(prefers-color-scheme:dark){:root{--bg:#0c0a09;--fg:#fafaf9;--muted:#d6d3d1;--card:#1c1917;--line:#292524;--primary:#fafaf9;--on-primary:#1c1917;--ring:#a8a29e;--danger:#f87171}}body{margin:0;min-height:100vh;display:grid;place-items:center;padding:1.25rem;box-sizing:border-box;font:1rem/1.6 system-ui,sans-serif;background:var(--bg);color:var(--fg)}main{width:100%;max-width:26rem;padding:1.75rem;background:var(--card);border:1px solid var(--line);border-radius:.85rem;box-sizing:border-box}h1{margin:0 0 .5rem;font-size:1.25rem;line-height:1.3}p{margin:.5rem 0;color:var(--muted)}.button,button{display:inline-block;box-sizing:border-box;font:inherit;font-weight:500;padding:.55rem 1rem;margin:.5rem 0;border:1px solid var(--primary);border-radius:.55rem;background:var(--primary);color:var(--on-primary);text-decoration:none;cursor:pointer}.button:hover,button:hover{opacity:.9}.button:focus-visible,button:focus-visible,a:focus-visible{outline:2px solid var(--ring);outline-offset:2px}a{color:inherit}#error{color:var(--danger)}";
fn html(status: StatusCode, body: String, nonce: &str) -> AppResult<Response> {
    let mut result=(status,Html(format!(r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Connect your agent · Studio</title><style>{STYLE}</style></head><body><main>{body}</main></body></html>"#))).into_response();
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
            let identity = crate::auth::identity::IdentityConfig::from_env()?.is_some();
            let hamster = crate::auth::hamster_provider().is_some();
            let body = match signed_out(here, identity, hamster) {
                SignedOut::OpenHamster(location) => {
                    return Ok(Redirect::to(&location).into_response());
                }
                SignedOut::SignInHere(location) => format!(
                    r#"<h1>Connect {}</h1><p>Sign in to continue.</p><p><a class="button" href="{}">Sign in</a></p>"#,
                    escape(&client.name),
                    escape(&location)
                ),
                SignedOut::SignInBeside => format!(
                    r#"<h1>Connect {}</h1><p>Sign in, then continue here.</p><p><a class="button" href="/auth/login" target="_blank" rel="noopener noreferrer">Sign in</a></p><button id="continue">Continue</button><script nonce="{nonce}">document.getElementById('continue').onclick=()=>location.reload();</script>"#,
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

/// Where a signed-out browser goes from an agent's consent page.
#[derive(Debug, PartialEq, Eq)]
enum SignedOut {
    /// Open the instance's Hamster sign-in at once. The Hamster account site decides whether
    /// its signed-in account may continue; Studio still shows who signed in before Connect.
    OpenHamster(String),
    /// Sign in through the dedicated identity service, which returns to this consent.
    SignInHere(String),
    /// Other sign-in modes land on Studio's home page, so the person signs in beside this page.
    SignInBeside,
}

/// Choose how a signed-out browser signs in for the consent at `here`. Only a path that
/// [`crate::auth::consent_return`] accepts is sent on as `next`; `/auth/login` checks it again.
fn signed_out(here: &str, identity: bool, hamster: bool) -> SignedOut {
    let Some(path) = crate::auth::consent_return(here).filter(|_| identity) else {
        return SignedOut::SignInBeside;
    };
    let next: String = url::form_urlencoded::byte_serialize(path.as_bytes()).collect();
    if hamster {
        SignedOut::OpenHamster(format!(
            "/auth/login?provider={}&next={next}",
            crate::auth::HAMSTER_PROVIDER
        ))
    } else {
        SignedOut::SignInHere(format!("/auth/login?next={next}"))
    }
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

#[cfg(test)]
mod tests {
    use super::{SignedOut, signed_out};

    const CONSENT: &str = "/oauth/authorize?client_id=dcr_x&state=a%20b";
    const NEXT: &str = "%2Foauth%2Fauthorize%3Fclient_id%3Ddcr_x%26state%3Da%2520b";

    #[test]
    fn a_hamster_instance_opens_hamster_sign_in_for_this_consent() {
        assert_eq!(
            signed_out(CONSENT, true, true),
            SignedOut::OpenHamster(format!("/auth/login?provider=hamster&next={NEXT}"))
        );
    }

    #[test]
    fn other_identity_instances_keep_the_sign_in_page() {
        assert_eq!(
            signed_out(CONSENT, true, false),
            SignedOut::SignInHere(format!("/auth/login?next={NEXT}"))
        );
        assert_eq!(signed_out(CONSENT, false, true), SignedOut::SignInBeside);
        assert_eq!(signed_out(CONSENT, false, false), SignedOut::SignInBeside);
    }

    #[test]
    fn a_return_path_that_is_not_this_consent_is_never_sent_on() {
        for here in [
            "/",
            "/oauth/authorize",
            "//evil.example/oauth/authorize?x",
            "/oauth/authorize?x\\evil",
            "/oauth/authorize?a b",
            &format!("/oauth/authorize?{}", "a".repeat(5000)),
        ] {
            assert_eq!(
                signed_out(here, true, true),
                SignedOut::SignInBeside,
                "{here}"
            );
        }
    }
}
