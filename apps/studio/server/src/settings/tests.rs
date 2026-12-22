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
    use studio_identity::settings::{Resolution, SafeValue, Scope};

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
    let definition = Definition {
        key: "fixture",
        scope: Scope::Personal,
        page: "fixture",
        label: "Credential",
        search_words: &[],
        entries: Entries::One {
            kind: ValueKind::Secret,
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

/// Connect a repository and each export's own controls act on the item the agent names, and
/// Activity names the setting an agent changed.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_an_agent_connects_a_project_and_changes_one_export() -> anyhow::Result<()> {
    studio_db::test_util::isolated("settings_connect_export", |pool| async move {
        use crate::system_mcp::events::tests::member;
        let state = state_for(pool.clone()).await?;
        let grant = member(&state, "Settings owner").await?;
        let (org, home) = (grant.org_id, grant.project_id);
        let (plain, archived) = (Uuid::new_v4(), Uuid::new_v4());
        for (id, name) in [(plain, "Plain"), (archived, "Archived")] {
            sqlx::query("INSERT INTO projects(id,org_id,name,slug,archived_at) VALUES($1,$2,$3,$3,CASE WHEN $3='Archived' THEN now() END)")
                .bind(id).bind(org).bind(name).execute(&pool).await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
                .bind(id).bind(org).bind(grant.actor_id).execute(&pool).await?;
        }
        sqlx::query("INSERT INTO agent_connection_projects(connection_id,org_id,project_id) VALUES($1,$2,$3)")
            .bind(grant.id).bind(org).bind(plain).execute(&pool).await?;
        // SAFETY: database tests run one per process (scripts/database_tests.py).
        unsafe {
            std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", json!({
                "shop": {"organizationId": org, "tenantId": "tenant", "repo": "/repositories/shop.git", "signalsToken": "fixture"},
            }).to_string());
            std::env::set_var("STUDIO_OUR_GIT_URL", "http://127.0.0.1:1/git/");
            std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "settings-fixture");
            std::env::set_var("STUDIO_PROJECT_SECRETS_GCLOUD", "/usr/bin/true");
            std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", "local-fixture");
        }
        let organization = Caller { authority: Authority::Agent(&grant), target: Target::Organization(org) };
        let project = Caller { authority: Authority::Agent(&grant), target: Target::Project(home) };

        let entry = settings::read(&state, organization, "projects").await?;
        assert_eq!(entry["changes"], json!(["projects/rename", "projects/connect"]), "{entry}");
        let shown = entry["value"]["projects"].as_array().unwrap();
        let marked: Vec<_> = shown.iter().filter(|project| project["archived"] == true).map(|project| &project["id"]).collect();
        assert_eq!(marked, [&json!(archived)], "{entry}");
        let connect = |resource: Uuid, repository: &'static str| {
            let state = &state;
            async move {
                let form = json!({"resource": resource, "repositoryId": repository}).to_string();
                settings::update(state, organization, "projects/connect", Some(&form), None).await
            }
        };
        for (resource, repository) in [(archived, "shop"), (home, "shop"), (plain, "elsewhere")] {
            assert!(connect(resource, repository).await.is_err(), "{resource} {repository}");
        }
        assert_eq!(connect(plain, "shop").await?["changed"], true);
        let connected: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM projects WHERE backend_project_id='shop'").fetch_all(&pool).await?;
        assert_eq!(connected, [plain]);
        let entry = settings::read(&state, organization, "projects").await?;
        assert_eq!(entry["changes"], json!(["projects/rename"]), "every live project is connected: {entry}");
        let activity = settings::read(&state, organization, "activity").await?;
        let row = activity["value"]["audit"].as_array().unwrap().iter().find(|row| row["action"] == "agent.operation").expect("the agent's change");
        assert_eq!((&row["operation"], &row["setting"], &row["succeeded"]), (&json!("settings.update"), &json!("Projects"), &json!(true)), "{row}");
        assert_eq!(row["targetName"], Value::Null, "an organization setting isn't the home project's: {row}");
        // Activity shows a page's own label, never the path an agent sent.
        for path in ["source/pasted-credential", "pasted-credential"] {
            studio_identity::agent_access::audit_operation_on(&state, &grant, settings::UPDATE, &Value::Null, settings::audit_subject("project", path), false).await?;
        }
        sqlx::query("INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) SELECT org_id,actor_id,gen_random_uuid(),action,data FROM audit_events WHERE data->>'setting'='source/pasted-credential'").execute(&pool).await?;
        let activity = settings::read(&state, organization, "activity").await?;
        let named: Vec<_> = activity["value"]["audit"].as_array().unwrap().iter().take(3).map(|row| (&row["setting"], &row["targetName"])).collect();
        assert_eq!(named[0], (&Value::Null, &json!("Removed resource")), "a resource the reader can't open keeps its setting out");
        assert_eq!((named[1].0, named[2].0), (&Value::Null, &json!("Project source")));
        assert!(!activity.to_string().contains("pasted-credential"), "{activity}");

        let mut repositories = Vec::new();
        for name in ["fixture/alpha", "fixture/beta"] {
            let id = Uuid::new_v4();
            let key = id.simple().to_string();
            sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'settings-fixture','our-git','token',$2,'organization',$3,$4,'Our Git',$5,$6,'{}','active')")
                .bind(id).bind(format!("source-{id}")).bind(org).bind(grant.actor_id)
                .bind(system_provider_library::connection_name(&key)).bind(system_provider_library::profile_name(&key)).execute(&pool).await?;
            sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,$3,'main',true)")
                .bind(id).bind(home).bind(name).execute(&pool).await?;
            sqlx::query("INSERT INTO source_export_targets(repository_id,project_id,kind,remote,secret_reference,state,created_by) VALUES($1,$2,'github',$3,'fixture','current',$4)")
                .bind(id).bind(home).bind(format!("https://git.example/{name}.git")).bind(grant.actor_id).execute(&pool).await?;
            repositories.push(id);
        }
        let (alpha, beta) = (repositories[0], repositories[1]);
        let entry = settings::read(&state, project, "source").await?;
        assert_eq!(entry["changes"], json!(["source/our-git", "source/export-remove"]), "no two-way export and nothing to import yet: {entry}");
        let change = |key: &'static str, form: Value| {
            let state = &state;
            async move { settings::update(state, project, key, Some(&form.to_string()), None).await }
        };
        let stored = || async {
            anyhow::Ok(sqlx::query_as::<_, (Uuid, String)>("SELECT t.repository_id,t.sync_mode FROM source_export_targets t JOIN our_git_repositories r ON r.id=t.repository_id ORDER BY r.full_name")
                .fetch_all(&pool).await?)
        };
        // A same-mode save would set a diverged two-way export going again.
        sqlx::query("UPDATE source_export_targets SET state='diverged',reason='remote_ahead',sync_mode=CASE WHEN repository_id=$1 THEN 'mirror_only' ELSE 'two_way' END").bind(alpha).execute(&pool).await?;
        let rows = || async {
            anyhow::Ok(sqlx::query_scalar::<_, Value>("SELECT jsonb_agg(to_jsonb(t) ORDER BY t.repository_id) FROM source_export_targets t").fetch_one(&pool).await?)
        };
        let before = rows().await?;
        for form in [
            json!({"repository": beta, "syncMode": "two_way"}),
            json!({"repository": alpha, "syncMode": "two_way"}),
            json!({"repository": alpha}),
            json!({"repository": Uuid::new_v4()}),
        ] {
            assert!(change("source/export-mode", form.clone()).await.is_err(), "{form}");
        }
        assert_eq!(rows().await?, before, "a refused mode writes nothing");
        assert_eq!(change("source/export-mode", json!({"repository": beta})).await?["changed"], true);
        assert_eq!(stored().await?, [(alpha, "mirror_only".to_owned()), (beta, "mirror_only".to_owned())]);

        let entry = settings::read(&state, project, "source").await?;
        assert!(entry["changes"].to_string().contains("source/export-import"), "{entry}");
        sqlx::query("UPDATE source_export_targets SET state='diverged',reason=CASE WHEN repository_id=$1 THEN 'unrelated' ELSE 'remote_rewritten' END").bind(alpha).execute(&pool).await?;
        let entry = settings::read(&state, project, "source").await?;
        assert!(!entry["changes"].to_string().contains("source/export-import"), "{entry}");
        for repository in [alpha, beta] {
            assert!(change("source/export-import", json!({"repository": repository})).await.is_err(), "{repository}");
        }

        assert_eq!(change("source/export-remove", json!({"repository": beta})).await?["changed"], true);
        assert_eq!(stored().await?, [(alpha, "mirror_only".to_owned())], "the first repository's export stays");
        Ok(())
    })
    .await
}

/// Who is told about an incident shows once a production application exists, and saves through
/// the page's route.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_an_agent_chooses_who_is_told_about_an_incident() -> anyhow::Result<()> {
    let environment = Arc::new(std::sync::Mutex::new("staging"));
    let shown = environment.clone();
    let service = axum::Router::new().fallback(move |uri: axum::http::Uri| {
        let environment = *shown.lock().unwrap();
        async move {
            axum::Json(match uri.path() {
                "/v1/telemetry/credentials" => json!({"items": [
                    {"id": "app", "name": "shop", "tenant_id": "tenant-events", "project_id": "project-events", "scope": "product", "environment": environment, "revoked_at": null},
                ]}),
                _ => json!({"ok": true, "channels": [{"id": "C1", "name": "ops", "is_private": true, "is_member": true}]}),
            })
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    tokio::spawn(axum::serve(listener, service).into_future());
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let temporary = tempfile::tempdir()?;
    let secrets = temporary.path().join("secret-fixture");
    std::fs::write(&secrets, "#!/bin/sh\nprintf fixture\n")?;
    std::fs::set_permissions(
        &secrets,
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )?;
    // SAFETY: database tests run one per process (scripts/database_tests.py).
    unsafe {
        for name in [
            "STUDIO_SIGNALS_URL",
            "STUDIO_HARNESS_URL",
            "STUDIO_SLACK_API_URL",
        ] {
            std::env::set_var(name, &origin);
        }
        std::env::set_var("STUDIO_PROJECT_SECRETS_GCLOUD", &secrets);
        std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", "local-fixture");
    }
    studio_db::test_util::isolated("settings_incident_destinations", move |pool| async move {
        use crate::system_mcp::events::tests::member;
        let state = state_for(pool.clone()).await?;
        let grant = member(&state, "Incident owner").await?;
        let (org, project) = (grant.org_id, grant.project_id);
        // SAFETY: as above.
        unsafe {
            std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", json!({
                "project-events": {"organizationId": org, "tenantId": "tenant-events", "signalsToken": "fixture"},
            }).to_string());
        }
        let install = Uuid::new_v4();
        sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version) VALUES($1,$2,'slack','T1','UBOT',$3,1)")
            .bind(install).bind(org).bind(format!("system-project-{install}-{}", Uuid::new_v4())).execute(&pool).await?;
        let caller = Caller { authority: Authority::Agent(&grant), target: Target::Project(project) };
        let save = |form: Value| {
            let state = &state;
            async move { settings::update(state, caller, "telemetry/incident-destinations", Some(&form.to_string()), None).await }
        };
        let quiet = json!({"notifyAdmins": false, "notifyAdders": true, "channel": null});

        let entry = settings::read(&state, caller, "telemetry").await?;
        assert_eq!(entry["value"]["credentials"]["items"][0]["environment"], "staging", "{entry}");
        assert!(entry["value"].get("incidentDestinations").is_none(), "{entry}");
        assert!(save(quiet.clone()).await.is_err(), "the page shows no such section yet");

        *environment.lock().unwrap() = "Production";
        let entry = settings::read(&state, caller, "telemetry").await?;
        assert_eq!(entry["value"]["incidentDestinations"]["notifyAdmins"], true, "{entry}");
        assert_eq!(entry["changes"], json!(["telemetry/incident-destinations"]), "{entry}");
        let listed = json!({"notifyAdmins": true, "notifyAdders": true, "channel": "C2"});
        assert!(save(listed).await.is_err(), "a channel the page doesn't list");
        assert_eq!(save(quiet).await?["changed"], true);
        let stored: (bool, bool, Uuid) = sqlx::query_as("SELECT notify_admins,notify_adders,updated_by FROM telemetry_incident_destinations WHERE project_id=$1")
            .bind(project).fetch_one(&pool).await?;
        assert_eq!(stored, (false, true, grant.actor_id));
        let nobody = save(json!({"notifyAdmins": false, "notifyAdders": false, "channel": null})).await;
        assert!(matches!(&nobody, Err(crate::error::AppError::Invalid(message)) if message.contains("nobody")), "{nobody:?}");

        // Slack's token can't be read, so the panel fails and the rest of the page stays.
        sqlx::query("UPDATE chat_installs SET token_reference='unreadable:'||token_reference").execute(&pool).await?;
        let entry = settings::read(&state, caller, "telemetry").await?;
        assert_eq!((&entry["state"], entry["value"].get("incidentDestinations")), (&json!("readable"), Some(&Value::Null)), "{entry}");
        assert_eq!(entry["value"]["credentials"]["items"][0]["id"], "app", "{entry}");
        assert!(entry["value"]["repositories"].is_array() && entry["value"]["handoff"].is_object(), "{entry}");
        *environment.lock().unwrap() = "staging";
        let entry = settings::read(&state, caller, "telemetry").await?;
        assert!(entry["value"].get("incidentDestinations").is_none(), "a staging-only project never loads it: {entry}");
        *environment.lock().unwrap() = "Production";

        sqlx::query("UPDATE chat_installs SET revoked_at=now()").execute(&pool).await?;
        let entry = settings::read(&state, caller, "telemetry").await?;
        assert!(entry.get("changes").is_none(), "Save needs Slack: {entry}");

        // A project with no repository has no telemetry yet, and the rest of the page still shows.
        sqlx::query("UPDATE projects SET backend_tenant_id=NULL,backend_project_id=NULL WHERE id=$1").bind(project).execute(&pool).await?;
        let entry = settings::read(&state, caller, "telemetry").await?;
        assert_eq!((&entry["state"], &entry["value"]["credentials"]), (&json!("readable"), &Value::Null), "{entry}");
        assert!(entry["value"]["repositories"].is_array(), "{entry}");
        Ok(())
    })
    .await
}
