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
/// Hamster's auth/consent tokens from the web app, kept self-contained with zero external fetches.
const STYLE: &str = concat!(
    ":root{color-scheme:light dark;--bg:oklch(0.985 0.001 106.423);--fg:oklch(0.147 0.004 49.25);--muted:oklch(0.374 0.01 67.558);--card:oklch(1 0 0);--line:oklch(0.923 0.003 48.717);--line-hover:oklch(0.89 0.003 48.717);--primary:oklch(0.268 0.007 34.298);--primary-hover:oklch(0.216 0.006 56.043);--on-primary:oklch(0.985 0.001 106.423);--control:oklch(1 0 0);--control-hover:oklch(0.9583 0.0013 77.57);--ring:oklch(0.374 0.01 67.558);--danger:oklch(0.577 0.245 27.325)}",
    "@media(prefers-color-scheme:dark){:root{--bg:oklch(0.191 0 0);--fg:oklch(0.985 0 0);--muted:oklch(0.705 0 0);--card:oklch(0.205 0 0);--line:oklch(0.248 0 0);--line-hover:oklch(0.29 0 0);--primary:oklch(0.9 0 0);--primary-hover:oklch(0.985 0 0);--on-primary:oklch(0.2 0 0);--control:oklch(0.205 0 0);--control-hover:oklch(0.27 0 0);--ring:oklch(0.705 0 0);--danger:oklch(0.704 0.191 22.216)}}",
    "body{margin:0;min-height:100dvh;display:flex;flex-direction:column;align-items:center;justify-content:center;padding:2.5rem 1.25rem;box-sizing:border-box;font:400 .875rem/1.5 ui-sans-serif,-apple-system,BlinkMacSystemFont,\"Segoe UI\",Roboto,sans-serif;-webkit-font-smoothing:antialiased;background:var(--bg);color:var(--fg)}",
    "main{width:100%;max-width:25rem;padding:1.75rem;background:var(--card);border:1px solid var(--line);border-radius:1.25rem;box-sizing:border-box}",
    "@media(min-width:600px){main{padding:2rem}}",
    ".brand{display:inline-flex;align-items:center;gap:.45rem;margin:0 0 1.25rem;font-size:.8125rem;font-weight:500;line-height:1;color:var(--muted)}",
    ".brand svg{color:var(--fg);flex-shrink:0}",
    "h1{margin:0 0 .5rem;font-size:1.375rem;font-weight:600;line-height:1.3;letter-spacing:-.02em;text-wrap:balance}",
    "p{margin:0;color:var(--muted);text-wrap:pretty}",
    ".actions{display:flex;flex-wrap:wrap;align-items:center;gap:.625rem;margin-top:1.5rem}",
    ".button{display:inline-flex;align-items:center;justify-content:center;box-sizing:border-box;height:2.25rem;padding:0 1.125rem;border:1px solid transparent;border-radius:9999px;font:500 .875rem/1 inherit;text-decoration:none;white-space:nowrap;cursor:pointer;transition:background-color 150ms cubic-bezier(.4,0,.2,1),border-color 150ms cubic-bezier(.4,0,.2,1),color 150ms cubic-bezier(.4,0,.2,1)}",
    ".button.primary{background:var(--primary);color:var(--on-primary)}",
    ".button.primary:hover{background:var(--primary-hover)}",
    ".button.secondary{background:var(--control);color:var(--fg);border-color:var(--line)}",
    ".button.secondary:hover{background:var(--control-hover);border-color:var(--line-hover)}",
    ".back-link{display:inline-flex;align-items:center;margin-top:1.25rem;font-size:.875rem;font-weight:500;color:var(--muted);text-decoration:underline;text-underline-offset:4px;text-decoration-color:var(--line-hover);transition:color 150ms cubic-bezier(.4,0,.2,1),text-decoration-color 150ms cubic-bezier(.4,0,.2,1)}",
    ".back-link:hover{color:var(--fg);text-decoration-color:currentColor}",
    ".button:focus-visible,a:focus-visible{outline:2px solid var(--ring);outline-offset:2px}",
    "#error{color:var(--danger)}"
);

const HAMSTER_MARK: &str = r#"<svg viewBox="0 0 21 20" width="16" height="15" preserveAspectRatio="xMidYMid meet" fill="currentColor" aria-hidden="true" focusable="false"><path d="M11.7188 6.11767C11.7673 3.66431 13.1895 0.212155 16.0025 0.00988082C19.1553 -0.215768 21.2095 3.33258 19.5068 5.98642C18.57 7.44549 16.7846 8.2429 15.0738 7.82037C13.8539 7.51831 12.8722 6.57976 11.7196 6.11857L11.7188 6.11767Z"/><path d="M3.29705 0.0251842C6.22778 -0.274182 7.89363 2.48484 8.28829 5.0317C8.31795 5.22409 8.44291 5.98913 8.34133 6.10331C8.29278 6.15815 7.59965 6.48448 7.45671 6.56719C5.69558 7.58755 4.36146 8.58364 2.24253 7.48147C-1.21861 5.68078 -0.384344 0.400965 3.29705 0.0251842Z"/><path d="M15.8821 12.0718L16.0457 12.0574C20.0526 12.1787 21.7966 17.6473 17.9759 19.5604C14.3772 21.362 11.8987 17.2473 11.7117 14.1484C11.7063 14.0576 11.6838 13.8931 11.7557 13.8338C13.1375 13.227 14.2855 12.0996 15.883 12.0718H15.8821Z"/><path d="M8.3779 13.8635C8.27541 15.7514 7.63443 17.8092 6.16187 19.0714C4.36927 20.6077 1.72532 20.0656 0.545832 18.078C-1.24048 15.0681 1.66059 11.4443 4.9716 12.1688C6.16457 12.4296 7.22898 13.4526 8.3779 13.8635Z"/><path d="M11.5506 11.6276C9.40742 13.7978 6.376 10.2666 8.69991 8.39485C10.7919 6.70923 13.4385 9.71638 11.5506 11.6276Z"/></svg>"#;

fn html(status: StatusCode, body: String, nonce: &str) -> AppResult<Response> {
    let product = studio_core::PRODUCT_NAME;
    let mut result = (
        status,
        Html(format!(
            r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Connect your agent · {product}</title><style>{STYLE}</style></head><body><main><div class="brand">{HAMSTER_MARK}<span>{product}</span></div>{body}</main></body></html>"#
        )),
    )
        .into_response();
    result.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        format!(
            "default-src 'none'; script-src 'nonce-{nonce}'; style-src 'unsafe-inline'; connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'"
        )
        .parse()
        .map_err(|_| AppError::Internal(anyhow::anyhow!("invalid consent policy")))?,
    );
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
        return no_project_response(NO_PROJECT, &nonce);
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
    let product = studio_core::PRODUCT_NAME;
    let body = format!(
        r#"<h1>Connect {}</h1><p>Sign in to {product} in a new tab, then come back here and continue.</p><div class="actions"><a class="button primary" href="/auth/login" target="_blank" rel="noopener noreferrer">Sign in</a><button id="continue" type="button" class="button secondary">Continue</button></div><script nonce="{nonce}">document.getElementById('continue').onclick=()=>location.reload();</script>"#,
        escape(client_name)
    );
    html(StatusCode::UNAUTHORIZED, body, nonce)
}

fn no_project_response(message: &str, nonce: &str) -> AppResult<Response> {
    let product = studio_core::PRODUCT_NAME;
    html(
        StatusCode::FORBIDDEN,
        format!(
            r#"<h1>No project yet</h1><p>{}</p><a class="back-link" href="/">Back to {product}</a>"#,
            escape(message)
        ),
        nonce,
    )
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

    #[tokio::test]
    async fn fallback_screens_render_hamster_card_and_hierarchy() {
        use axum::body::to_bytes;

        let signed_out = signed_out_response(CONSENT, false, "Claude <Code>", "nonce-123").unwrap();
        assert_eq!(signed_out.status(), axum::http::StatusCode::UNAUTHORIZED);
        let csp = signed_out.headers()["content-security-policy"]
            .to_str()
            .unwrap();
        assert!(csp.contains("script-src 'nonce-nonce-123'"));
        assert!(csp.contains("style-src 'unsafe-inline'"));
        let html = String::from_utf8(
            to_bytes(signed_out.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(html.contains(r#"<div class="brand">"#));
        assert!(html.contains(studio_core::PRODUCT_NAME));
        assert!(html.contains("<h1>Connect Claude &lt;Code&gt;</h1>"));
        assert!(html.contains(r#"<div class="actions"><a class="button primary" href="/auth/login" target="_blank" rel="noopener noreferrer">Sign in</a><button id="continue" type="button" class="button secondary">Continue</button></div>"#));
        assert!(html.contains(r#"<script nonce="nonce-123">"#));

        let no_project = super::no_project_response("No projects assigned.", "nonce-456").unwrap();
        assert_eq!(no_project.status(), axum::http::StatusCode::FORBIDDEN);
        let html = String::from_utf8(
            to_bytes(no_project.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(html.contains(r#"<div class="brand">"#));
        assert!(html.contains("<h1>No project yet</h1>"));
        assert!(html.contains(r#"<a class="back-link" href="/">Back to Hamster</a>"#));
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
