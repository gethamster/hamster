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

fn hash(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

struct SettingFixture {
    key: &'static str,
    expected: &'static str,
    replacement: Option<&'static str>,
}

const FIXTURES: &[SettingFixture] = &[
    SettingFixture {
        key: "profile/display-name",
        expected: "Profile Fixture",
        replacement: Some("Updated Fixture"),
    },
    SettingFixture {
        key: "profile/email",
        expected: "fixture@example.test",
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
    };
    let entry = definition.entry(&state, caller).await?.unwrap();
    assert_eq!(
        serde_json::to_value(entry)?["value"],
        json!({"present": true})
    );
    definition.resolve = |_, _| {
        Box::pin(async {
            Ok(Resolution::Readable {
                value: SafeValue::Text("never-returned".into()),
            })
        })
    };
    assert!(matches!(
        definition.entry(&state, caller).await,
        Err(AppError::Internal(_))
    ));
    definition.resolve = |_, _| Box::pin(async { Ok(Resolution::Refused) });
    assert!(definition.entry(&state, caller).await?.is_none());
    definition.visibility = Visibility::NameAndReason("Sign in to read this setting.");
    let unavailable = serde_json::to_value(definition.entry(&state, caller).await?)?;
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
        settings::definitions().count(),
        "every definition needs a parity fixture"
    );
    for definition in settings::definitions() {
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
        let before = serde_json::to_value(definition.entry(&state, caller).await?.unwrap())?;
        assert_eq!(before["value"], fixture.expected);
        assert!(page["entries"].as_array().unwrap().contains(&before));
        if let Some(replacement) = fixture.replacement {
            let change = definition
                .change
                .expect("writable fixture has an owner operation");
            change(
                &state,
                caller,
                InputValue::Text(replacement.into()),
                InputValue::Text(fixture.expected.into()),
            )
            .await?;
            let updated = definition.entry(&state, caller).await?.unwrap();
            assert_eq!(serde_json::to_value(updated)?["value"], replacement);
            let stored = stored_profile(&pool, actor).await?;
            let stale = change(
                &state,
                caller,
                InputValue::Text(fixture.expected.into()),
                InputValue::Text(fixture.expected.into()),
            )
            .await;
            assert!(matches!(stale, Err(AppError::Conflict(_))));
            assert_eq!(stored_profile(&pool, actor).await?, stored);
        } else {
            assert_eq!(before["state"], "readable");
            assert!(
                definition.change.is_none(),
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
