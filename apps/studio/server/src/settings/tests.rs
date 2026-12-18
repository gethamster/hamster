use super::{self as settings, *};
use crate::system_mcp::events::tests::state_for;
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use studio_identity::settings::{InputValue, ValueKind};
use tower::ServiceExt;
use uuid::Uuid;

fn hash(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

/// Settings defined only in tests: an organization entry that reveals the organization it
/// resolved, readable by that organization's managers, to prove how the scope binds.
pub(crate) const DEFINITIONS: &[Definition] = &[Definition {
    key: "probe/organization",
    scope: studio_identity::settings::Scope::Organization,
    page: "probe",
    label: "Organization probe",
    search_words: &["organization probe"],
    entries: Entries::One {
        kind: ValueKind::Text { max_chars: None },
        visibility: studio_identity::settings::Visibility::Hidden,
        resolve: |state, caller| Box::pin(organization_probe(state, caller)),
        change: None,
    },
}];

async fn organization_probe(state: &AppState, caller: Caller<'_>) -> AppResult<Resolution> {
    let Target::Organization(org) = caller.target else {
        return Ok(Resolution::Refused);
    };
    if let Authority::Agent(grant) = caller.authority
        && grant.org_id != org
    {
        return Ok(Resolution::Refused);
    }
    match state
        .authz
        .check(caller.actor(), org, org, "manage_org")
        .await
    {
        Ok(()) => Ok(Resolution::Readable {
            value: SafeValue::Text(org.to_string()),
        }),
        Err(AppError::Forbidden | AppError::NotFound) => Ok(Resolution::Refused),
        Err(error) => Err(error),
    }
}

struct SettingFixture {
    key: &'static str,
    expected: Option<&'static str>,
    replacement: Option<&'static str>,
}

const FIXTURES: &[SettingFixture] = &[
    SettingFixture {
        key: "profile/display-name",
        expected: Some("Profile Fixture"),
        replacement: Some("Updated Fixture"),
    },
    SettingFixture {
        key: "profile/email",
        expected: Some("fixture@example.test"),
        replacement: None,
    },
];

#[tokio::test]
async fn setting_secrets_only_project_presence() -> anyhow::Result<()> {
    use studio_identity::settings::{Resolution, SafeValue, Scope, Visibility};

    let state = state_for(
        sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://localhost/unused")?,
    )
    .await?;
    let caller = Caller {
        authority: Authority::Browser(CurrentUser {
            user_id: Uuid::nil(),
            session_id: Uuid::nil(),
        }),
        target: Target::Personal,
    };
    let mut definition = Definition {
        key: "fixture",
        scope: Scope::Personal,
        page: "fixture",
        label: "Credential",
        search_words: &[],
        entries: Entries::One {
            kind: ValueKind::Secret,
            visibility: Visibility::Hidden,
            resolve: |_, _| {
                Box::pin(async {
                    Ok(Resolution::Readable {
                        value: SafeValue::SecretPresence { present: true },
                    })
                })
            },
            change: None,
        },
    };
    let entry = definition.entry(&state, caller).await?.unwrap();
    assert_eq!(
        serde_json::to_value(entry)?["value"],
        json!({"present": true})
    );
    assert!(matches!(
        definition.entry_for(Resolution::Readable {
            value: SafeValue::Text("never-returned".into())
        }),
        Err(AppError::Internal(_))
    ));
    assert!(definition.entry_for(Resolution::Refused)?.is_none());
    if let Entries::One { visibility, .. } = &mut definition.entries {
        *visibility = Visibility::NameAndReason("Sign in to read this setting.");
    }
    let unavailable = serde_json::to_value(definition.entry_for(Resolution::Refused)?)?;
    assert_eq!(unavailable["state"], "name_only");
    assert!(unavailable.get("value").is_none());
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_settings_registry_matches_studio_and_rejects_stale_values() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("settings_registry", exercise_registry).await
}

async fn exercise_registry(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let mut state = state_for(pool.clone()).await?;
    Arc::make_mut(&mut state.config).smoke_token = Some("settings-fixture".into());
    let app = crate::auth::router()
        .merge(router())
        .with_state(state.clone());
    let actor = Uuid::new_v4();
    let session = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO users(id,name,email) VALUES($1,'Profile Fixture','fixture@example.test')",
    )
    .bind(actor)
    .execute(&pool)
    .await?;
    let raw = "s".repeat(43);
    sqlx::query(
        "INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) \
        VALUES($1,$2,$3,'fixture','smoke',now()+interval '1 hour')",
    )
    .bind(session)
    .bind(actor)
    .bind(hash(&raw))
    .execute(&pool)
    .await?;
    let caller = Caller {
        authority: Authority::Browser(CurrentUser {
            user_id: actor,
            session_id: session,
        }),
        target: Target::Personal,
    };
    let cookie_prefix = if state.config.public_origin.starts_with("https://") {
        "__Host-"
    } else {
        ""
    };
    let cookie = format!(
        "{cookie_prefix}studio-session-{}={raw}",
        &hash(&state.config.public_origin)[..12]
    );
    let fixtures: std::collections::BTreeMap<_, _> = FIXTURES
        .iter()
        .map(|fixture| (fixture.key, fixture))
        .collect();
    assert_eq!(
        fixtures.len(),
        settings::definitions()
            .filter(|definition| definition.scope == caller.target.scope())
            .count(),
        "every definition needs a parity fixture"
    );
    for definition in
        settings::definitions().filter(|definition| definition.scope == caller.target.scope())
    {
        let fixture = fixtures[definition.key];
        let path = format!("/api/v1/settings/personal/me/{}", definition.page);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(&path)
                    .header("cookie", &cookie)
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        let page: Value = serde_json::from_slice(&to_bytes(response.into_body(), 1 << 20).await?)?;
        let resolved = definition.entry(&state, caller).await?;
        let Some(expected) = fixture.expected else {
            assert!(resolved.is_none());
            assert_eq!(page["entries"], json!([]));
            let response = app
                .clone()
                .oneshot(Request::builder().uri(&path).body(Body::empty())?)
                .await?;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            continue;
        };
        let before = serde_json::to_value(resolved.unwrap())?;
        assert_eq!(before["value"], expected);
        assert!(page["entries"].as_array().unwrap().contains(&before));
        if let Some(replacement) = fixture.replacement {
            let Entries::One {
                change: Some(change),
                ..
            } = definition.entries
            else {
                panic!("writable fixture has an owner operation");
            };
            change(
                &state,
                caller,
                InputValue::Text(replacement.into()),
                InputValue::Text(expected.into()),
            )
            .await?;
            let updated = definition.entry(&state, caller).await?.unwrap();
            assert_eq!(serde_json::to_value(updated)?["value"], replacement);
            let stored = stored_profile(&pool, actor).await?;
            let stale = change(
                &state,
                caller,
                InputValue::Text(expected.into()),
                InputValue::Text(expected.into()),
            )
            .await;
            assert!(matches!(stale, Err(AppError::Conflict(_))));
            assert_eq!(stored_profile(&pool, actor).await?, stored);
        } else {
            assert_eq!(before["state"], "readable");
            assert!(
                matches!(definition.entries, Entries::One { change: None, .. }),
                "read-only fixture must not expose a write"
            );
        }
        let response = app
            .clone()
            .oneshot(Request::builder().uri(&path).body(Body::empty())?)
            .await?;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    for case in ["expired", "deactivated", "signed_out"] {
        sqlx::query(
            "UPDATE browser_sessions SET expires_at = now() + $2 * interval '1 hour' WHERE id=$1",
        )
        .bind(session)
        .bind(if case == "expired" { -1_i32 } else { 1 })
        .execute(&pool)
        .await?;
        sqlx::query("UPDATE users SET active=$2 WHERE id=$1")
            .bind(actor)
            .bind(case != "deactivated")
            .execute(&pool)
            .await?;
        let before = stored_profile(&pool, actor).await?;
        // Web search's own proof is beside its browser owner, not here:
        // `postgres_web_search_owner_serves_the_shared_registry_decision`.
        for definition in settings::definitions() {
            let mut request =
                Request::builder().uri(format!("/api/v1/settings/personal/me/{}", definition.page));
            if case != "signed_out" {
                request = request.header("cookie", &cookie);
            }
            let response = app.clone().oneshot(request.body(Body::empty())?).await?;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{case}");
        }
        assert_eq!(stored_profile(&pool, actor).await?, before);
    }
    Ok(())
}

async fn stored_profile(
    pool: &sqlx::PgPool,
    actor: Uuid,
) -> anyhow::Result<(String, Option<String>)> {
    Ok(sqlx::query_as("SELECT name,email FROM users WHERE id=$1")
        .bind(actor)
        .fetch_one(pool)
        .await?)
}

/// A person signed in to Studio, with the browser session a Web search read or save arrives on.
struct SignedIn {
    org: Uuid,
    cookie: String,
    csrf: String,
}

/// One signed-in person: a member of `org`, or of a new organization of their own when it is
/// `None`, with the identity sign-in and browser session Studio's own checks read.
async fn signed_in(
    pool: &sqlx::PgPool,
    state: &crate::AppState,
    org: Option<Uuid>,
    name: &str,
    administrator: bool,
) -> anyhow::Result<SignedIn> {
    let user = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name,email) VALUES($1,$2,$3)")
        .bind(user)
        .bind(name)
        .bind(format!(
            "{}@example.test",
            name.to_lowercase().replace(' ', "-")
        ))
        .execute(&mut *tx)
        .await?;
    let org = match org {
        Some(org) => {
            sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
                .bind(org)
                .bind(user)
                .execute(&mut *tx)
                .await?;
            org
        }
        None => state.authz.personal_org_in_tx(&mut tx, user).await?,
    };
    let issuer = crate::auth::identity::IdentityConfig::from_env()?
        .ok_or_else(|| anyhow::anyhow!("the fixture child needs the identity issuer"))?
        .issuer;
    let identity = Uuid::new_v4();
    sqlx::query("INSERT INTO external_identities(id,user_id,issuer,subject) VALUES($1,$2,$3,$4)")
        .bind(identity)
        .bind(user)
        .bind(issuer)
        .bind(format!("fixture-{user}"))
        .execute(&mut *tx)
        .await?;
    if administrator {
        sqlx::query("INSERT INTO identity_administrators(identity_id) VALUES($1)")
            .bind(identity)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    let (cookie, csrf) = web_search_browser_session(pool, state, user, identity).await?;
    Ok(SignedIn { org, cookie, csrf })
}

pub(crate) async fn smoke_browser_session(
    state: &crate::AppState,
    actor: Uuid,
) -> anyhow::Result<String> {
    let token = format!("{:x<43}", Uuid::new_v4().simple().to_string());
    sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'fixture','smoke',now()+interval '1 hour')")
        .bind(Uuid::new_v4()).bind(actor).bind(hash(&token)).execute(&state.pool).await?;
    let origin = state.config.origin();
    let prefix = if origin.starts_with("https://") {
        "__Host-"
    } else {
        ""
    };
    Ok(format!(
        "{prefix}studio-session-{}={token}",
        &hash(origin)[..12]
    ))
}

pub(crate) async fn web_search_browser_session(
    pool: &sqlx::PgPool,
    state: &crate::AppState,
    user: Uuid,
    identity: Uuid,
) -> anyhow::Result<(String, String)> {
    let csrf = Uuid::new_v4().to_string();
    let token = format!("{:x<43}", Uuid::new_v4().simple().to_string());
    assert_eq!(token.len(), 43);
    sqlx::query(
        "INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at,identity_id,provider_session_id,provider_verified_at) \
         VALUES($1,$2,$3,$4,'oidc',now()+interval '1 hour',$5,'fixture-session',now())",
    )
    .bind(Uuid::new_v4()).bind(user).bind(hash(&token)).bind(&csrf).bind(identity).execute(pool).await?;
    let prefix = if state.config.public_origin.starts_with("https://") {
        "__Host-"
    } else {
        ""
    };
    let cookie = format!(
        "{prefix}studio-session-{}={token}",
        &hash(&state.config.public_origin)[..12]
    );
    Ok((cookie, csrf))
}

/// A settings response's entries by key, so what one surface decides can be compared with
/// what another one decides.
pub(crate) async fn browser_get(
    app: &axum::Router,
    path: &str,
    cookie: &str,
) -> anyhow::Result<(StatusCode, Value)> {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(path)
                .header("cookie", cookie)
                .body(Body::empty())?,
        )
        .await?;
    let status = response.status();
    let body = to_bytes(response.into_body(), 1 << 20).await?;
    Ok((status, serde_json::from_slice(&body).unwrap_or(Value::Null)))
}

/// A browser change through a smoke session, as the page's own button sends it.
pub(crate) async fn browser_send(
    app: &axum::Router,
    state: &crate::AppState,
    method: &str,
    path: &str,
    cookie: &str,
    body: Value,
) -> anyhow::Result<(StatusCode, Value)> {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("origin", state.config.public_origin.as_str())
                .header("content-type", "application/json")
                .header("cookie", cookie)
                .header("x-studio-csrf", "fixture")
                .body(Body::from(serde_json::to_vec(&body)?))?,
        )
        .await?;
    let status = response.status();
    let body = to_bytes(response.into_body(), 1 << 20).await?;
    Ok((status, serde_json::from_slice(&body).unwrap_or(Value::Null)))
}

async fn browser_save(
    app: &axum::Router,
    state: &crate::AppState,
    person: &SignedIn,
    body: Value,
) -> anyhow::Result<(StatusCode, Value)> {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/v1/web-search")
                .header("origin", state.config.public_origin.as_str())
                .header("content-type", "application/json")
                .header("cookie", &person.cookie)
                .header("x-studio-csrf", &person.csrf)
                .body(Body::from(serde_json::to_vec(&body)?))?,
        )
        .await?;
    let status = response.status();
    let body = to_bytes(response.into_body(), 1 << 20).await?;
    Ok((status, serde_json::from_slice(&body).unwrap_or(Value::Null)))
}

pub(crate) async fn stored_search(
    pool: &sqlx::PgPool,
) -> anyhow::Result<(String, Option<String>, Option<String>)> {
    Ok(sqlx::query_as(
        "SELECT provider,server_url,secret_ref FROM web_search_settings WHERE singleton",
    )
    .fetch_one(pool)
    .await?)
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_web_search_owner_serves_the_shared_registry_decision() -> anyhow::Result<()> {
    const CHILD: &str = "STUDIO_WEB_SEARCH_OWNER_SETTINGS_TEST_CHILD";
    const TEST: &str =
        "settings::tests::postgres_web_search_owner_serves_the_shared_registry_decision";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", TEST, "--ignored", "--nocapture"])
            .env(CHILD, "1")
            .env("RUST_MIN_STACK", "16777216")
            .env("STUDIO_OIDC_ISSUER", "https://identity.example.test")
            .env("STUDIO_ZITADEL_API_URL", "https://identity.example.test")
            .env("STUDIO_OIDC_CLIENT_ID", "studio")
            .env("STUDIO_ZITADEL_ORG_ID", "installation")
            .env("STUDIO_IDENTITY_ROLE_SYNC", "false")
            .status()?;
        anyhow::ensure!(
            status.success(),
            "Web search browser fixture failed: {status}"
        );
        return Ok(());
    }
    studio_db::test_util::isolated("web_search_owner", web_search_owner).await
}

async fn web_search_owner(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let state = state_for(pool.clone()).await?;
    let app = crate::router(state.clone());
    let administrator = signed_in(&pool, &state, None, "Administrator", true).await?;
    let member = signed_in(&pool, &state, Some(administrator.org), "Member", false).await?;
    let teammate = signed_in(&pool, &state, Some(administrator.org), "Other Team", false).await?;
    let outsider = signed_in(&pool, &state, None, "Outsider", false).await?;

    let (status, owner) = browser_get(&app, "/api/v1/web-search", &administrator.cookie).await?;
    assert_eq!(status, StatusCode::OK, "{owner}");
    assert_eq!(
        owner,
        json!({"provider":"auto", "serverUrl":null, "hasApiKey":false})
    );
    let (status, saved) =
        browser_save(&app, &state, &administrator, json!({"provider":"off"})).await?;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(
        saved,
        json!({"provider":"off", "serverUrl":null, "hasApiKey":false})
    );
    // Everyone else is refused by the owner, and the shared page discloses nothing to them.
    for person in [&member, &teammate, &outsider] {
        let (status, refused) = browser_get(&app, "/api/v1/web-search", &person.cookie).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
        assert!(
            refused.get("entries").is_none() && refused.get("provider").is_none(),
            "{refused}"
        );
        let (status, page) = browser_get(
            &app,
            "/api/v1/settings/instance/current/web-search",
            &person.cookie,
        )
        .await?;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert_eq!(page["entries"], json!([]), "{page}");
        let change = json!({"provider": "brave"});
        let (status, refused) = browser_save(&app, &state, person, change).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
        assert_eq!(
            stored_search(&pool).await?,
            ("off".to_owned(), None, None),
            "a refused save changed what is stored"
        );
    }

    // A browser that is not signed in gets no settings at all.
    let (status, _) = browser_get(&app, "/api/v1/web-search", "studio-session-stale=none").await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    Ok(())
}

#[test]
fn row_forms_require_the_whole_typed_form_and_never_accept_secret_input() {
    use studio_identity::settings::Field;
    const FIELDS: &[Field] = &[
        Field {
            name: "value",
            kind: ValueKind::Text { max_chars: Some(3) },
        },
        Field {
            name: "consumers",
            kind: ValueKind::Choices {
                options: &["delivery", "build"],
                min: 1,
                max: 2,
            },
        },
    ];
    let check = |value: Value| {
        form(
            ValueKind::Fields { fields: FIELDS },
            Some(serde_json::from_value(value).unwrap()),
        )
    };
    assert!(check(json!({"value":"abc","consumers":["build"]})).is_ok());
    assert!(check(json!({"value":"abc"})).is_err());
    assert!(check(json!({"value":"abcd","consumers":["build"]})).is_err());
    assert!(check(json!({"value":"abc","consumers":["build","build"]})).is_err());
    assert!(check(json!({"value":"abc","consumers":["build"],"secret":"hidden"})).is_err());
    const SECRET: &[Field] = &[Field {
        name: "secret",
        kind: ValueKind::Secret,
    }];
    assert!(
        form(
            ValueKind::Fields { fields: SECRET },
            Some(serde_json::from_value(json!({"secret":"hidden"})).unwrap())
        )
        .is_err()
    );
}
