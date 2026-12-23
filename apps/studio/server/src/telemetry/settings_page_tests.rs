//! What Settings → Telemetry reads, over PostgreSQL and the HTTP router, with Signals served by
//! a local fixture.
use super::instance_scope_tests::{Browser, WORKSPACE, configure, state};
use crate::variables::sealed;
use axum::{Json, Router, http::StatusCode};
use base64::Engine as _;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// A signed-in project admin and what Signals lists as the project's credentials.
struct Page {
    pool: sqlx::PgPool,
    browser: Browser,
    org: Uuid,
    project: Uuid,
    admin: Uuid,
    credentials: Arc<Mutex<Vec<Value>>>,
}

impl Page {
    async fn open(pool: sqlx::PgPool) -> anyhow::Result<Self> {
        let credentials = Arc::new(Mutex::new(Vec::<Value>::new()));
        let listed = credentials.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let routes = Router::new().fallback(move || {
            let items = listed.lock().unwrap().clone();
            async move { Json(json!({"items": items})) }
        });
        tokio::spawn(axum::serve(listener, routes).into_future());
        // SAFETY: database tests run one per process (scripts/database_tests.py).
        unsafe {
            std::env::set_var("STUDIO_SIGNALS_URL", &origin);
            std::env::set_var("STUDIO_HARNESS_URL", &origin);
            std::env::set_var(
                "STUDIO_HARNESS_SERVICE_SECRET",
                "instance-telemetry-secret-of-32-bytes",
            );
            std::env::set_var("STUDIO_SECRETS_KEYS", secrets_key("now", 1));
        }
        sealed::register(&pool);
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let url = std::env::var("TEST_DATABASE_URL")?;
        let browser = Browser::sign_in(crate::router(state(pool.clone(), url, authz))).await?;
        let (_, session) = browser.get("/auth/session").await?;
        let id = |value: &Value| -> anyhow::Result<Uuid> {
            Ok(value["id"].as_str().expect("an ID").parse()?)
        };
        let org = id(&session["organizations"][0])?;
        configure(Some(org), org);
        let (_, project) = browser
            .send(
                "POST",
                &format!("/api/v1/admin/organizations/{org}/projects"),
                Some(json!({"name":"First"})),
            )
            .await?;
        Ok(Self {
            org,
            project: id(&project)?,
            admin: id(&session["user"])?,
            pool,
            browser,
            credentials,
        })
    }

    async fn read(&self, path: &str) -> anyhow::Result<Value> {
        let (org, project) = (self.org, self.project);
        let (status, body) = self
            .browser
            .get(&format!(
                "/api/v1/organizations/{org}/projects/{project}/telemetry{path}"
            ))
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        Ok(body)
    }

    /// An application added from Slack whose token waits for this admin. Its credential ID.
    async fn waiting(&self, name: &str, key_ref: &str) -> anyhow::Result<Uuid> {
        let credential = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO telemetry_applications(credential_id,project_id,environment,created_by) VALUES($1,$2,'production',$3)",
        )
        .bind(credential)
        .bind(self.project)
        .bind(self.admin)
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "INSERT INTO telemetry_setups(id,operation,org_id,project_id,created_by,credential_id,name,key_ref,key_expires_at,channel,thread_ts) \
             VALUES($1,$2,$3,$4,$5,$6,$2,$7,now()+interval '1 day','C1','1.1')",
        )
        .bind(Uuid::new_v4())
        .bind(name)
        .bind(self.org)
        .bind(self.project)
        .bind(self.admin)
        .bind(credential)
        .bind(key_ref)
        .execute(&self.pool)
        .await?;
        Ok(credential)
    }
}

fn secrets_key(id: &str, byte: u8) -> String {
    let key = base64::engine::general_purpose::STANDARD.encode([byte; 32]);
    format!("{id}:{key}")
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_token_that_does_not_open_is_named_and_does_not_hide_the_others()
-> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    studio_db::test_util::isolated("telemetry_unreadable_token", |pool| async move {
        let page = Page::open(pool.clone()).await?;
        // The install no longer has the key that sealed the first token.
        let gone = sealed::Keys::parse(&secrets_key("gone", 2)).expect("a key");
        let lost = sealed::store_with(&pool, &gone, page.admin, Uuid::new_v4(), "lost-token", None)
            .await?;
        let lost = page.waiting("lost", &lost).await?;
        let kept = sealed::store(page.admin, Uuid::new_v4(), "kept-token").await?;
        page.waiting("kept", &kept).await?;

        let body = page.read("/keys").await?;
        let items = body["items"].as_array().expect("items");
        assert_eq!(items.len(), 2, "{body}");
        assert_eq!(items[0]["name"], "lost");
        assert_eq!(items[0]["environment"], "production");
        assert_eq!(items[0]["credentialId"], json!(lost));
        assert_eq!(items[0]["unreadable"], true);
        for field in ["key", "headerLine"] {
            assert!(items[0].get(field).is_none(), "{body}");
        }
        assert_eq!(items[1]["key"], "kept-token");
        assert_eq!(items[1]["unreadable"], false);
        let text = body.to_string();
        assert!(
            !text.contains("lost-token") && !text.contains("gone"),
            "{text}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_the_credentials_list_says_an_application_with_a_replaced_token_stopped()
-> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    studio_db::test_util::isolated("telemetry_replaced_token", |pool| async move {
        let page = Page::open(pool).await?;
        let project = page.project;
        let credential = |id: &str, revoked: &str, received: &str| {
            json!({"id":id,"tenant_id":WORKSPACE,"project_id":project,"scope":"product","name":"shop",
                "environment":"production","revoked_at":revoked,"last_received_at":received})
        };
        *page.credentials.lock().unwrap() = vec![
            credential("new", "", ""),
            credential("old", "2026-12-23T14:30:00Z", "2026-12-23T14:00:00Z"),
        ];
        let body = page.read("?view=credentials").await?;
        assert_eq!(body["items"].as_array().map(Vec::len), Some(2), "{body}");
        assert_eq!(
            body["applications"],
            json!([{"name":"shop","environment":"production","state":"stopped",
                "lastReceivedAt":"2026-12-23T14:00:00Z"}])
        );
        // Only the credentials list has applications.
        assert!(page.read("?view=issues").await?.get("applications").is_none());
        Ok(())
    })
    .await
}
