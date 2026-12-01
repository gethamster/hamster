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
    let product = studio_core::PRODUCT_NAME;
    let mut result=(status,Html(format!(r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Connect your agent · {product}</title><style>{STYLE}</style></head><body><main>{body}</main></body></html>"#))).into_response();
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
            return signed_out_response(here, identity, &client.name, &nonce);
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
        const NO_PROJECT: &str = "You aren't in a project yet. An admin of this instance has to add you to one before you can connect an agent.";
        tracing::warn!(
            target: studio_core::onboarding::LOG_TARGET,
            event = "onboarding.mcp_oauth",
            stage = "consent_view",
            channel = "browser",
            user_id = %user.user_id,
            client_id = %client.client_id,
            client_name = %client.name,
            outcome = "rejected",
            error_code = "no_accessible_project",
            "MCP OAuth consent blocked: user has no accessible project"
        );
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
        "git":git_oauth::consent_view(&request,&state),
        "request":request,"csrfToken":identity.get::<String,_>("csrf_token")
    })).into_response();
    response
        .headers_mut()
        .insert(header::VARY, "Accept".parse().expect("static header"));
    Ok(response)
}

fn signed_out_response(
    here: &str,
    identity: bool,
    client_name: &str,
    nonce: &str,
) -> AppResult<Response> {
    if let Some(path) = crate::auth::consent_return(here).filter(|_| identity) {
        let (base, query) = path.split_once('?').expect("validated consent path");
        if let Some((_, reason)) =
            url::form_urlencoded::parse(query.as_bytes()).find(|(name, _)| name == "identityError")
        {
            let mut parameters = query.split('&').filter(|part| {
                !url::form_urlencoded::parse(part.as_bytes())
                    .any(|(name, _)| name == "identityError")
            });
            let mut original = String::with_capacity(path.len());
            original.push_str(base);
            original.push('?');
            if let Some(first) = parameters.next() {
                original.push_str(first);
            }
            for parameter in parameters {
                original.push('&');
                original.push_str(parameter);
            }
            let location = url::form_urlencoded::Serializer::for_suffix(String::from("/?"), 2)
                .append_pair("identityError", &reason)
                .append_pair("next", &original)
                .finish();
            return Ok(Redirect::to(&location).into_response());
        }
        let next: String = url::form_urlencoded::byte_serialize(path.as_bytes()).collect();
        return Ok(Redirect::to(&format!("/auth/login?next={next}")).into_response());
    }
    let body = format!(
        r#"<h1>Connect {}</h1><p>Sign in, then continue here.</p><p><a class="button" href="/auth/login" target="_blank" rel="noopener noreferrer">Sign in</a></p><button id="continue">Continue</button><script nonce="{nonce}">document.getElementById('continue').onclick=()=>location.reload();</script>"#,
        escape(client_name)
    );
    html(StatusCode::UNAUTHORIZED, body, nonce)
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
    use super::signed_out_response;

    const CONSENT: &str = "/oauth/authorize?client_id=dcr_x&state=a%20b";
    const NEXT: &str = "%2Foauth%2Fauthorize%3Fclient_id%3Ddcr_x%26state%3Da%2520b";

    #[test]
    fn consent_redirects_to_sign_in() {
        const CHILD: &str = "STUDIO_CONSENT_REDIRECT_TEST";
        if std::env::var_os(CHILD).is_some() {
            let config = crate::auth::identity::IdentityConfig::from_env().unwrap();
            assert!(config.is_some());
            let response =
                super::signed_out_response(CONSENT, config.is_some(), "Assistant", "nonce")
                    .unwrap();
            assert_eq!(response.status(), axum::http::StatusCode::SEE_OTHER);
            assert_eq!(
                response.headers()["location"],
                format!("/auth/login?next={NEXT}")
            );
            for reason in ["accessDenied", "cancelled"] {
                let failed = format!("{CONSENT}&identityError={reason}");
                let response = signed_out_response(&failed, true, "Assistant", "nonce").unwrap();
                assert_eq!(response.status(), axum::http::StatusCode::SEE_OTHER);
                assert_eq!(
                    response.headers()["location"],
                    format!("/?identityError={reason}&next={NEXT}")
                );
                assert!(!response.headers().contains_key("set-cookie"));
            }
            return;
        }

        let mut succeeded = true;
        for (mode, upstream) in [
            ("hosted", false),
            ("hosted", true),
            ("local", false),
            ("local", true),
        ] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args([
                    "--exact",
                    "agent_access::consent::tests::consent_redirects_to_sign_in",
                ])
                .env(CHILD, "1")
                .env("STUDIO_OIDC_ISSUER", "https://identity.example.test")
                .env("STUDIO_ZITADEL_API_URL", "http://127.0.0.1:8080")
                .env("STUDIO_OIDC_CLIENT_ID", "studio-browser")
                .env("STUDIO_ZITADEL_ORG_ID", "tenant-org")
                .env("STUDIO_ZITADEL_PROJECT_ID", "tenant-project")
                .env("STUDIO_IDENTITY_MODE", mode)
                .env("STUDIO_IDENTITY_BOOTSTRAP_SUBJECT", "owner")
                .env_remove("STUDIO_ZITADEL_UPSTREAM_IDP_ID");
            if upstream {
                child.env("STUDIO_ZITADEL_UPSTREAM_IDP_ID", "platform-hamster");
            }
            succeeded &= child.status().unwrap().success();
        }
        assert!(succeeded);
    }

    #[test]
    fn legacy_consent_keeps_sign_in_beside() {
        let response = signed_out_response(CONSENT, false, "Assistant", "nonce").unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::UNAUTHORIZED);
        assert!(!response.headers().contains_key("location"));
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
            let response = signed_out_response(here, true, "Assistant", "nonce").unwrap();
            assert_eq!(response.status(), axum::http::StatusCode::UNAUTHORIZED);
            assert!(!response.headers().contains_key("location"), "{here}");
        }
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; isolated migrated schema"]
    async fn postgres_consent_failure_return() -> anyhow::Result<()> {
        use axum::{body::Body, http::Request};
        use tower::ServiceExt;

        const CHILD: &str = "STUDIO_CONSENT_FAILURE_TEST";
        if std::env::var_os(CHILD).is_none() {
            let result = std::process::Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "agent_access::consent::tests::postgres_consent_failure_return",
                    "--ignored",
                ])
                .env(CHILD, "1")
                .env("STUDIO_OIDC_ISSUER", "http://localhost:9")
                .env("STUDIO_ZITADEL_API_URL", "http://127.0.0.1:9")
                .env("STUDIO_OIDC_CLIENT_ID", "studio-browser")
                .env("STUDIO_ZITADEL_ORG_ID", "tenant-org")
                .env("STUDIO_IDENTITY_MODE", "hosted")
                .env("STUDIO_ZITADEL_UPSTREAM_IDP_ID", "platform-hamster")
                .status()?;
            anyhow::ensure!(result.success(), "consent failure return regression failed");
            return Ok(());
        }
        assert!(
            crate::auth::identity::IdentityConfig::from_env()?.is_some_and(|config| config.hosted)
        );
        let original = format!(
            concat!(
                "/oauth/authorize?response_type=code&client_id=consent-recovery&",
                "redirect_uri=http%3A%2F%2Flocalhost%3A18411%2Fcallback&",
                "code_challenge={}&code_challenge_method=S256&state=a%20b&",
                "resource=http%3A%2F%2Flocalhost%3A18410%2Fmcp"
            ),
            "A".repeat(43)
        );
        studio_db::test_util::isolated("consent_failure", |pool| async move {
            let mut state = crate::auth::identity_tests::state(pool.clone()).await?;
            std::sync::Arc::make_mut(&mut state.config)
                .agent_oauth_clients
                .push(crate::agent_access::OAuthClient {
                    client_id: "consent-recovery".into(),
                    name: "Assistant".into(),
                    provider: "other".into(),
                    redirect_uris: vec!["http://localhost:18411/callback".into()],
                });
            let pending = "SELECT (SELECT count(*) FROM browser_logins) \
                + (SELECT count(*) FROM identity_login_flows) \
                + (SELECT count(*) FROM federation_logins)";
            let before: i64 = sqlx::query_scalar(pending).fetch_one(&pool).await?;
            assert_eq!(before, 0);

            for reason in ["accessDenied", "cancelled"] {
                let request = Request::builder()
                    .uri(format!("{original}&identityError={reason}"))
                    .body(Body::empty())?;

                let app = crate::agent_access::router().with_state(state.clone());
                let response = app.oneshot(request).await?;

                assert_eq!(response.status(), axum::http::StatusCode::SEE_OTHER);
                let location = response.headers()["location"].to_str()?;
                let destination = url::Url::parse(&format!("http://localhost:18410{location}"))?;
                assert_eq!(destination.path(), "/");

                let mut parameters = destination.query_pairs();
                let (name, value) = parameters.next().unwrap();
                assert_eq!(name, "identityError");
                assert_eq!(value, reason);

                let (name, value) = parameters.next().unwrap();
                assert_eq!(name, "next");
                assert_eq!(value, original);
                assert!(parameters.next().is_none());

                assert!(!response.headers().contains_key("set-cookie"));
                let after: i64 = sqlx::query_scalar(pending).fetch_one(&pool).await?;
                assert_eq!(
                    after, before,
                    "recovery must not create a sign-in transaction"
                );
            }
            Ok(())
        })
        .await
    }
}
