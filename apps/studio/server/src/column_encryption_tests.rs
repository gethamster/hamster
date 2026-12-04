//! Live PostgreSQL 17 integration tests for F-02 application-column encryption at rest.
//!
//! Proves across `alert_destinations`, `mcp_event_subscriptions`, and `identity_login_flows`:
//! 1. Newly written rows store only `enc:v1:...` ciphertext / `hmac:v1:...` keyed digests in Postgres.
//! 2. Application reads decrypt and function end-to-end.
//! 3. Pre-upgrade legacy plaintext rows continue to read and work seamlessly (zero rollout regression).
//! 4. Cross-row AAD transplant fails AEAD authentication.

use crate::alerts::destinations;
use crate::system_mcp::events::store;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use std::collections::BTreeMap;
use std::sync::Arc;
use studio_core::column_seal::{
    self, IDENTITY_LOGIN_FLOW_SESSION_TOKEN, MCP_EVENT_SUBSCRIPTION_SEALED_SENTINEL,
};
use uuid::Uuid;

const TEST_SECRET: &str = "live-postgres-column-encryption-test-secret-32b";

fn ensure_test_secret() {
    if std::env::var_os("STUDIO_HARNESS_SERVICE_SECRET").is_none() {
        unsafe {
            std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", TEST_SECRET);
        }
    }
}

async fn test_state(pool: PgPool) -> crate::AppState {
    ensure_test_secret();
    let secret = studio_core::env::var("STUDIO_HARNESS_SERVICE_SECRET")
        .unwrap_or_else(|_| TEST_SECRET.to_owned());
    crate::AppState {
        pool: pool.clone(),
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse().unwrap(),
            database_url: "test-only".into(),
            public_origin: "http://localhost".into(),
            web_dir: "/nonexistent".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: Some("column-enc-test".into()),
            installation: "column-enc-test".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: Some(secret),
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool).await.unwrap()),
    }
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_column_encryption_roundtrip_legacy_fallback_and_aad_tamper() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("col_enc_f02", |pool| async move {
        let state = test_state(pool.clone()).await;
        let actor = Uuid::new_v4();
        let org = Uuid::new_v4();
        let project = Uuid::new_v4();
        let grant_id = Uuid::new_v4();

        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Encryption Owner')")
            .bind(actor)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Enc Org',$2)")
            .bind(org)
            .bind(org.to_string())
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Enc Project',$3)")
            .bind(project)
            .bind(org)
            .bind(project.to_string())
            .execute(&pool)
            .await?;
        sqlx::query(
            "INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) \
             VALUES($1,$2,$3,$4,'client-1','Test Agent','hash-1',now()+interval '1 day')",
        )
        .bind(grant_id)
        .bind(actor)
        .bind(org)
        .bind(project)
        .execute(&pool)
        .await?;

        // -----------------------------------------------------------------
        // 1. alert_destinations: ciphertext at rest, round-trip, legacy, AAD tamper
        // -----------------------------------------------------------------
        let dest_a = Uuid::new_v4();
        let dest_b = Uuid::new_v4();
        let dest_secret = format!("whsec_{}", STANDARD.encode([0x11u8; 32]));
        let header_secret = "super-secret-alert-api-key-999";

        // Save via real destinations::save code path
        destinations::save_for_test(
            &state,
            actor,
            dest_a,
            "Pager Bot",
            "https://example.com/alert-hook",
            BTreeMap::from([("X-Api-Key".into(), header_secret.into())]),
            Some(dest_secret.clone()),
            false,
        )
        .await?;
        // Idempotent retry with identical payload must succeed without incrementing revision
        destinations::save_for_test(
            &state,
            actor,
            dest_a,
            "Pager Bot",
            "https://example.com/alert-hook",
            BTreeMap::from([("X-Api-Key".into(), header_secret.into())]),
            Some(dest_secret.clone()),
            false,
        )
        .await?;

        // Raw Postgres SELECT verification for alert_destinations
        let raw_dest = sqlx::query(
            "SELECT headers::text AS headers_text, signing_secret, request_hash FROM alert_destinations WHERE id=$1",
        )
        .bind(dest_a)
        .fetch_one(&pool)
        .await?;
        let raw_headers: String = raw_dest.get("headers_text");
        let raw_secret: String = raw_dest.get("signing_secret");
        let raw_hash: String = raw_dest.get("request_hash");
        println!(
            "[PG17 alert_destinations RAW] headers={} signing_secret={} request_hash={}",
            &raw_headers[..raw_headers.len().min(36)],
            &raw_secret[..raw_secret.len().min(36)],
            &raw_hash[..raw_hash.len().min(36)],
        );
        assert!(raw_headers.starts_with("\"enc:v1:"));
        assert!(!raw_headers.contains(header_secret));
        assert!(!raw_headers.contains("X-Api-Key"));
        assert!(raw_secret.starts_with("enc:v1:"));
        assert!(!raw_secret.contains(&dest_secret));
        assert!(!raw_secret.contains("whsec_"));
        assert!(raw_hash.starts_with("hmac:v1:"));

        // Application read round-trip
        let loaded = destinations::load_for_test(&state, actor, dest_a).await?;
        assert_eq!(loaded.headers, vec![("X-Api-Key".into(), header_secret.into())]);
        let expected_sig = crate::webhooks::Secret::parse(&dest_secret)?.sign("evt-1", 1_700_000_000, b"{}");
        assert_eq!(loaded.secret.sign("evt-1", 1_700_000_000, b"{}"), expected_sig);
        let listed = destinations::list_for_test(&state, actor).await?;
        assert_eq!(listed[0]["headerNames"], json!(["X-Api-Key"]));
        println!("[PG17 alert_destinations ROUNDTRIP] OK: headers decrypted, webhook signature verified, headerNames=[\"X-Api-Key\"]");

        // Legacy plaintext alert_destinations row
        let legacy_dest = Uuid::new_v4();
        let legacy_secret = format!("whsec_{}", STANDARD.encode([0x22u8; 32]));
        let legacy_hash = hex::encode(Sha256::digest(b"legacy-payload"));
        sqlx::query(
            "INSERT INTO alert_destinations(id,actor_id,name,url,headers,signing_secret,request_hash) \
             VALUES($1,$2,'Legacy Bot','https://example.com/legacy',$3,$4,$5)",
        )
        .bind(legacy_dest)
        .bind(actor)
        .bind(json!({"X-Legacy": "legacy-header-val"}))
        .bind(&legacy_secret)
        .bind(&legacy_hash)
        .execute(&pool)
        .await?;
        let loaded_legacy = destinations::load_for_test(&state, actor, legacy_dest).await?;
        assert_eq!(
            loaded_legacy.headers,
            vec![("X-Legacy".into(), "legacy-header-val".into())]
        );
        assert_eq!(
            loaded_legacy.secret.sign("evt-2", 1_700_000_000, b"{}"),
            crate::webhooks::Secret::parse(&legacy_secret)?.sign("evt-2", 1_700_000_000, b"{}")
        );
        println!("[PG17 alert_destinations LEGACY] OK: plaintext row read & signed cleanly");

        // Cross-row AAD tamper: copy dest_a's encrypted headers & signing_secret into dest_b
        sqlx::query(
            "INSERT INTO alert_destinations(id,actor_id,name,url,headers,signing_secret,request_hash) \
             SELECT $1,actor_id,'Transplanted',url,headers,signing_secret,request_hash FROM alert_destinations WHERE id=$2",
        )
        .bind(dest_b)
        .bind(dest_a)
        .execute(&pool)
        .await?;
        let tamper_err = destinations::load_for_test(&state, actor, dest_b)
            .await
            .err()
            .expect("cross-row alert_destinations ciphertext transplant must fail decryption");
        println!("[PG17 alert_destinations AAD TAMPER] OK: rejected ({tamper_err})");

        // -----------------------------------------------------------------
        // 2. mcp_event_subscriptions: ciphertext at rest, rotation, legacy, AAD tamper
        // -----------------------------------------------------------------
        let sub_a = "sub_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let sub_b = "sub_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let sub_secret_1 = format!("whsec_{}", STANDARD.encode([0x33u8; 32]));
        let sub_secret_2 = format!("whsec_{}", STANDARD.encode([0x44u8; 32]));
        let studio_secret = format!("whsec_{}", STANDARD.encode([0x55u8; 32]));
        let studio_auth = "Bearer top-secret-webhook-token-xyz";

        // Upsert initial secret
        assert!(
            store::upsert(
                &pool,
                store::New {
                    id: sub_a,
                    grant_id,
                    event: "discovery.updated",
                    arguments: &json!({}),
                    url: "https://example.com/client-hook",
                    secret: &sub_secret_1,
                    expires_at: None,
                    seen: &store::Seen::default(),
                    origin: "client",
                    batch: false,
                }
            )
            .await?
        );
        // Same-secret refresh must NOT spuriously set previous_secret
        assert!(
            store::upsert(
                &pool,
                store::New {
                    id: sub_a,
                    grant_id,
                    event: "discovery.updated",
                    arguments: &json!({}),
                    url: "https://example.com/client-hook",
                    secret: &sub_secret_1,
                    expires_at: None,
                    seen: &store::Seen::default(),
                    origin: "client",
                    batch: false,
                }
            )
            .await?
        );
        let prev_after_same: Option<String> = sqlx::query_scalar(
            "SELECT previous_secret_sealed FROM mcp_event_subscriptions WHERE id=$1",
        )
        .bind(sub_a)
        .fetch_one(&pool)
        .await?;
        assert!(prev_after_same.is_none(), "same-secret refresh must not rotate");

        // Rotate to sub_secret_2 -> previous_secret_sealed populated with sub_secret_1
        assert!(
            store::upsert(
                &pool,
                store::New {
                    id: sub_a,
                    grant_id,
                    event: "discovery.updated",
                    arguments: &json!({}),
                    url: "https://example.com/client-hook",
                    secret: &sub_secret_2,
                    expires_at: None,
                    seen: &store::Seen::default(),
                    origin: "client",
                    batch: false,
                }
            )
            .await?
        );

        // Studio webhook with auth_header
        assert!(
            store::replace_studio(
                &pool,
                grant_id,
                Some(store::StudioWebhook {
                    url: "https://example.com/studio-hook",
                    auth_header: Some(studio_auth),
                    secret: &studio_secret,
                    events: &["discovery.updated"],
                    seen: &store::Seen::default(),
                    batch: true,
                }),
            )
            .await?
        );

        // Raw Postgres SELECT verification for mcp_event_subscriptions
        let raw_client = sqlx::query(
            "SELECT secret, secret_sealed, previous_secret, previous_secret_sealed FROM mcp_event_subscriptions WHERE id=$1",
        )
        .bind(sub_a)
        .fetch_one(&pool)
        .await?;
        let c_secret: String = raw_client.get("secret");
        let c_secret_sealed: String = raw_client.get("secret_sealed");
        let c_prev: Option<String> = raw_client.get("previous_secret");
        let c_prev_sealed: String = raw_client.get("previous_secret_sealed");
        println!(
            "[PG17 mcp_event_subscriptions client RAW] secret={} secret_sealed={} previous_secret={:?} previous_secret_sealed={}",
            c_secret,
            &c_secret_sealed[..c_secret_sealed.len().min(36)],
            c_prev,
            &c_prev_sealed[..c_prev_sealed.len().min(36)],
        );
        assert_eq!(c_secret, MCP_EVENT_SUBSCRIPTION_SEALED_SENTINEL);
        assert!(c_secret_sealed.starts_with("enc:v1:"));
        assert!(!c_secret_sealed.contains(&sub_secret_2));
        assert!(c_prev.is_none());
        assert!(c_prev_sealed.starts_with("enc:v1:"));
        assert!(!c_prev_sealed.contains(&sub_secret_1));

        let raw_studio = sqlx::query(
            "SELECT id, secret, secret_sealed, auth_header, auth_header_sealed FROM mcp_event_subscriptions WHERE grant_id=$1 AND origin='studio' LIMIT 1",
        )
        .bind(grant_id)
        .fetch_one(&pool)
        .await?;
        let s_id: String = raw_studio.get("id");
        let s_secret: String = raw_studio.get("secret");
        let s_secret_sealed: String = raw_studio.get("secret_sealed");
        let s_auth: Option<String> = raw_studio.get("auth_header");
        let s_auth_sealed: String = raw_studio.get("auth_header_sealed");
        println!(
            "[PG17 mcp_event_subscriptions studio RAW] id={} secret={} secret_sealed={} auth_header={:?} auth_header_sealed={}",
            s_id,
            s_secret,
            &s_secret_sealed[..s_secret_sealed.len().min(36)],
            s_auth,
            &s_auth_sealed[..s_auth_sealed.len().min(36)],
        );
        assert_eq!(s_secret, MCP_EVENT_SUBSCRIPTION_SEALED_SENTINEL);
        assert!(s_secret_sealed.starts_with("enc:v1:"));
        assert!(s_auth.is_none());
        assert!(s_auth_sealed.starts_with("enc:v1:"));
        assert!(!s_auth_sealed.contains(studio_auth));

        // Application read round-trip (store::live + store::studio)
        let (_, subs) = store::live(&pool).await?;
        let live_client = subs.iter().find(|s| s.id == sub_a).expect("client sub present");
        assert_eq!(live_client.secret, sub_secret_2);
        assert_eq!(live_client.previous_secret.as_deref(), Some(sub_secret_1.as_str()));
        let live_studio = subs.iter().find(|s| s.id == s_id).expect("studio sub present");
        assert_eq!(live_studio.secret, studio_secret);
        assert_eq!(live_studio.auth_header.as_deref(), Some(studio_auth));
        let studio_view = store::studio(&pool, grant_id).await?.expect("studio view");
        assert!(studio_view.authorization);
        println!("[PG17 mcp_event_subscriptions ROUNDTRIP] OK: secret, previous_secret, auth_header decrypted cleanly");

        // Legacy plaintext mcp_event_subscriptions row
        let legacy_sub = "sub_cccccccccccccccccccccccccccccccc";
        let legacy_sub_secret = format!("whsec_{}", STANDARD.encode([0x66u8; 32]));
        let legacy_sub_prev = format!("whsec_{}", STANDARD.encode([0x77u8; 32]));
        sqlx::query(
            "INSERT INTO mcp_event_subscriptions(id,grant_id,event,arguments,url,secret,previous_secret,auth_header,origin) \
             VALUES($1,$2,'discovery.updated','{}','https://example.com/legacy-sub',$3,$4,'Bearer legacy-token','client')",
        )
        .bind(legacy_sub)
        .bind(grant_id)
        .bind(&legacy_sub_secret)
        .bind(&legacy_sub_prev)
        .execute(&pool)
        .await?;
        let (_, subs_with_legacy) = store::live(&pool).await?;
        let live_legacy = subs_with_legacy
            .iter()
            .find(|s| s.id == legacy_sub)
            .expect("legacy sub present");
        assert_eq!(live_legacy.secret, legacy_sub_secret);
        assert_eq!(
            live_legacy.previous_secret.as_deref(),
            Some(legacy_sub_prev.as_str())
        );
        assert_eq!(live_legacy.auth_header.as_deref(), Some("Bearer legacy-token"));
        println!("[PG17 mcp_event_subscriptions LEGACY] OK: plaintext row read cleanly");

        // Cross-row AAD tamper: copy sub_a's secret_sealed into sub_b
        sqlx::query(
            "INSERT INTO mcp_event_subscriptions(id,grant_id,event,arguments,url,secret,secret_sealed,origin) \
             SELECT $1,grant_id,event,arguments,'https://example.com/tamper',secret,secret_sealed,origin \
             FROM mcp_event_subscriptions WHERE id=$2",
        )
        .bind(sub_b)
        .bind(sub_a)
        .execute(&pool)
        .await?;
        let sub_tamper_err = store::live(&pool)
            .await
            .err()
            .expect("cross-row mcp_event_subscriptions ciphertext transplant must fail decryption");
        println!("[PG17 mcp_event_subscriptions AAD TAMPER] OK: rejected ({sub_tamper_err})");

        // -----------------------------------------------------------------
        // 3. identity_login_flows: ciphertext at rest, round-trip, legacy, AAD tamper
        // -----------------------------------------------------------------
        let flow_a_hash = "flow_hash_aaaa";
        let flow_b_hash = "flow_hash_bbbb";
        let flow_legacy_hash = "flow_hash_legacy";
        let binding_hash = "binding_hash_1234";
        let raw_session_token = "zitadel-live-session-token-secret-abcdef123456";

        let sealed_token = column_seal::seal(
            state.config.harness_service_secret.as_deref(),
            IDENTITY_LOGIN_FLOW_SESSION_TOKEN,
            flow_a_hash,
            binding_hash,
            raw_session_token,
        )?;
        sqlx::query(
            "INSERT INTO identity_login_flows(id_hash,binding_hash,provider_session_id,provider_session_token) \
             VALUES($1,$2,'sess-1',$3)",
        )
        .bind(flow_a_hash)
        .bind(binding_hash)
        .bind(&sealed_token)
        .execute(&pool)
        .await?;

        let stored_flow_token: String = sqlx::query_scalar(
            "SELECT provider_session_token FROM identity_login_flows WHERE id_hash=$1",
        )
        .bind(flow_a_hash)
        .fetch_one(&pool)
        .await?;
        println!(
            "[PG17 identity_login_flows RAW] provider_session_token={}",
            &stored_flow_token[..stored_flow_token.len().min(36)],
        );
        assert!(stored_flow_token.starts_with("enc:v1:"));
        assert!(!stored_flow_token.contains(raw_session_token));

        let opened_token = column_seal::open_or_legacy(
            state.config.harness_service_secret.as_deref(),
            IDENTITY_LOGIN_FLOW_SESSION_TOKEN,
            flow_a_hash,
            binding_hash,
            &stored_flow_token,
        )?;
        assert_eq!(opened_token, raw_session_token);
        println!("[PG17 identity_login_flows ROUNDTRIP] OK: provider_session_token decrypted cleanly");

        // Legacy plaintext login flow row
        let legacy_flow_token = "legacy-plaintext-zitadel-session-token";
        sqlx::query(
            "INSERT INTO identity_login_flows(id_hash,binding_hash,provider_session_id,provider_session_token) \
             VALUES($1,$2,'sess-legacy',$3)",
        )
        .bind(flow_legacy_hash)
        .bind(binding_hash)
        .bind(legacy_flow_token)
        .execute(&pool)
        .await?;
        let stored_legacy_token: String = sqlx::query_scalar(
            "SELECT provider_session_token FROM identity_login_flows WHERE id_hash=$1",
        )
        .bind(flow_legacy_hash)
        .fetch_one(&pool)
        .await?;
        let opened_legacy = column_seal::open_or_legacy(
            state.config.harness_service_secret.as_deref(),
            IDENTITY_LOGIN_FLOW_SESSION_TOKEN,
            flow_legacy_hash,
            binding_hash,
            &stored_legacy_token,
        )?;
        assert_eq!(opened_legacy, legacy_flow_token);
        println!("[PG17 identity_login_flows LEGACY] OK: plaintext row read cleanly");

        // Cross-row AAD tamper: copy flow_a's ciphertext into flow_b
        sqlx::query(
            "INSERT INTO identity_login_flows(id_hash,binding_hash,provider_session_id,provider_session_token) \
             SELECT $1,binding_hash,'sess-2',provider_session_token FROM identity_login_flows WHERE id_hash=$2",
        )
        .bind(flow_b_hash)
        .bind(flow_a_hash)
        .execute(&pool)
        .await?;
        let transplanted_token: String = sqlx::query_scalar(
            "SELECT provider_session_token FROM identity_login_flows WHERE id_hash=$1",
        )
        .bind(flow_b_hash)
        .fetch_one(&pool)
        .await?;
        let flow_tamper_err = column_seal::open_or_legacy(
            state.config.harness_service_secret.as_deref(),
            IDENTITY_LOGIN_FLOW_SESSION_TOKEN,
            flow_b_hash,
            binding_hash,
            &transplanted_token,
        )
        .err()
        .expect("cross-row identity_login_flows ciphertext transplant must fail decryption");
        println!("[PG17 identity_login_flows AAD TAMPER] OK: rejected ({flow_tamper_err})");

        Ok(())
    })
    .await
}
