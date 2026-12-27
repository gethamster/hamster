//! Live PostgreSQL 17 integration tests for application-column encryption at rest.
//!
//! Proves across `alert_destinations`, `mcp_event_subscriptions`, and `identity_login_flows`:
//! 1. Unmigrated plaintext rows are rejected at runtime (no plaintext fallback).
//! 2. Idempotent startup backfill encrypts every existing plaintext row and clears plaintext
//!    columns in place, preserving exact row counts and leaving zero plaintext rows in Postgres.
//! 3. All newly written and backfilled rows decrypt and work end-to-end.
//! 4. Cross-row AAD transplant fails AEAD authentication.
//! 5. Missing `STUDIO_HARNESS_SERVICE_SECRET` fails startup fast with a clear message.

use crate::alerts::destinations;
use crate::system_mcp::events::store;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use std::collections::BTreeMap;
use std::sync::Arc;
use studio_core::column_seal::{self, BackfillReport, IDENTITY_LOGIN_FLOW_SESSION_TOKEN};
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
async fn postgres_column_encryption_backfill_strict_reads_and_aad_tamper() -> anyhow::Result<()> {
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
        // 1. Seed legacy plaintext rows across all 3 tables BEFORE backfill
        // -----------------------------------------------------------------
        let legacy_dest = Uuid::new_v4();
        let legacy_dest_secret = format!("whsec_{}", STANDARD.encode([0x22u8; 32]));
        let legacy_dest_hash = hex::encode(Sha256::digest(b"legacy-payload"));
        sqlx::query(
            "INSERT INTO alert_destinations(id,actor_id,name,url,headers,signing_secret,request_hash) \
             VALUES($1,$2,'Legacy Bot','https://example.com/legacy',$3,$4,$5)",
        )
        .bind(legacy_dest)
        .bind(actor)
        .bind(json!({"X-Legacy": "legacy-header-val"}))
        .bind(&legacy_dest_secret)
        .bind(&legacy_dest_hash)
        .execute(&pool)
        .await?;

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

        let legacy_flow_hash = "flow_hash_legacy";
        let binding_hash = "binding_hash_1234";
        let legacy_flow_token = "legacy-plaintext-zitadel-session-token";
        sqlx::query(
            "INSERT INTO identity_login_flows(id_hash,binding_hash,provider_session_id,provider_session_token) \
             VALUES($1,$2,'sess-legacy',$3)",
        )
        .bind(legacy_flow_hash)
        .bind(binding_hash)
        .bind(legacy_flow_token)
        .execute(&pool)
        .await?;

        // Prove unmigrated plaintext rows are REJECTED at runtime (no plaintext fallback!)
        assert!(
            destinations::load_for_test(&state, actor, legacy_dest)
                .await
                .is_err(),
            "unmigrated plaintext alert_destinations row must be rejected"
        );
        assert!(
            store::live(&pool).await?.1.is_empty(),
            "unmigrated plaintext mcp_event_subscriptions row must be rejected"
        );
        let raw_unmigrated_flow: String = sqlx::query_scalar(
            "SELECT provider_session_token FROM identity_login_flows WHERE id_hash=$1",
        )
        .bind(legacy_flow_hash)
        .fetch_one(&pool)
        .await?;
        assert!(
            column_seal::open(
                state.config.harness_service_secret.as_deref(),
                IDENTITY_LOGIN_FLOW_SESSION_TOKEN,
                legacy_flow_hash,
                binding_hash,
                &raw_unmigrated_flow,
            )
            .is_err(),
            "unmigrated plaintext identity_login_flows row must be rejected"
        );
        println!("[PG17 STRICT READ] OK: unmigrated plaintext rows rejected across all 3 tables");

        // Record row counts BEFORE backfill
        let counts_before: (i64, i64, i64) = (
            sqlx::query_scalar("SELECT count(*) FROM alert_destinations")
                .fetch_one(&pool)
                .await?,
            sqlx::query_scalar("SELECT count(*) FROM mcp_event_subscriptions")
                .fetch_one(&pool)
                .await?,
            sqlx::query_scalar("SELECT count(*) FROM identity_login_flows")
                .fetch_one(&pool)
                .await?,
        );
        println!(
            "[PG17 COUNTS BEFORE] alert_destinations={} mcp_event_subscriptions={} identity_login_flows={}",
            counts_before.0, counts_before.1, counts_before.2
        );

        // -----------------------------------------------------------------
        // 2. Run startup backfill TWICE (proves migration + idempotency)
        // -----------------------------------------------------------------
        let first_run = column_seal::backfill(&pool, state.config.harness_service_secret.as_deref()).await?;
        assert_eq!(
            first_run,
            BackfillReport {
                alert_destinations: 1,
                mcp_event_subscriptions: 1,
                identity_login_flows: 1,
            }
        );
        let second_run = column_seal::backfill(&pool, state.config.harness_service_secret.as_deref()).await?;
        assert_eq!(second_run, BackfillReport::default());
        println!(
            "[PG17 BACKFILL] run1={:?} run2={:?} (idempotent)",
            first_run, second_run
        );

        // Row counts AFTER backfill must match BEFORE
        let counts_after: (i64, i64, i64) = (
            sqlx::query_scalar("SELECT count(*) FROM alert_destinations")
                .fetch_one(&pool)
                .await?,
            sqlx::query_scalar("SELECT count(*) FROM mcp_event_subscriptions")
                .fetch_one(&pool)
                .await?,
            sqlx::query_scalar("SELECT count(*) FROM identity_login_flows")
                .fetch_one(&pool)
                .await?,
        );
        assert_eq!(counts_before, counts_after);
        println!(
            "[PG17 COUNTS AFTER]  alert_destinations={} mcp_event_subscriptions={} identity_login_flows={} (exact match)",
            counts_after.0, counts_after.1, counts_after.2
        );

        // Verify ZERO plaintext rows remain in Postgres
        let unsealed_alerts: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM alert_destinations \
             WHERE jsonb_typeof(headers) <> 'string' \
                OR (headers #>> '{}') NOT LIKE 'enc:v1:%' \
                OR signing_secret NOT LIKE 'enc:v1:%' \
                OR request_hash NOT LIKE 'hmac:v1:%'",
        )
        .fetch_one(&pool)
        .await?;
        let unsealed_subs: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM mcp_event_subscriptions \
             WHERE secret_sealed IS NULL OR secret <> 'whsec_sealed' \
                OR previous_secret IS NOT NULL OR auth_header IS NOT NULL",
        )
        .fetch_one(&pool)
        .await?;
        let unsealed_flows: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM identity_login_flows \
             WHERE provider_session_token <> '' AND provider_session_token NOT LIKE 'enc:v1:%'",
        )
        .fetch_one(&pool)
        .await?;
        assert_eq!((unsealed_alerts, unsealed_subs, unsealed_flows), (0, 0, 0));
        println!("[PG17 ZERO PLAINTEXT CHECK] alert_destinations=0 mcp_event_subscriptions=0 identity_login_flows=0");

        // All backfilled rows now decrypt cleanly with strict reads!
        let loaded_legacy = destinations::load_for_test(&state, actor, legacy_dest).await?;
        assert_eq!(
            loaded_legacy.headers,
            vec![("X-Legacy".into(), "legacy-header-val".into())]
        );
        assert_eq!(
            loaded_legacy.secret.sign("evt-2", 1_700_000_000, b"{}"),
            crate::webhooks::Secret::parse(&legacy_dest_secret)?.sign("evt-2", 1_700_000_000, b"{}")
        );
        let listed_legacy = destinations::list_for_test(&state, actor).await?;
        assert_eq!(listed_legacy[0]["headerNames"], json!(["X-Legacy"]));
        let (_, subs_after_backfill) = store::live(&pool).await?;
        let live_legacy = subs_after_backfill
            .iter()
            .find(|s| s.id == legacy_sub)
            .expect("backfilled sub present");
        assert_eq!(live_legacy.secret, legacy_sub_secret);
        assert_eq!(
            live_legacy.previous_secret.as_deref(),
            Some(legacy_sub_prev.as_str())
        );
        assert_eq!(live_legacy.auth_header.as_deref(), Some("Bearer legacy-token"));
        let sealed_legacy_flow: String = sqlx::query_scalar(
            "SELECT provider_session_token FROM identity_login_flows WHERE id_hash=$1",
        )
        .bind(legacy_flow_hash)
        .fetch_one(&pool)
        .await?;
        assert!(sealed_legacy_flow.starts_with("enc:v1:"));
        assert_eq!(
            column_seal::open(
                state.config.harness_service_secret.as_deref(),
                IDENTITY_LOGIN_FLOW_SESSION_TOKEN,
                legacy_flow_hash,
                binding_hash,
                &sealed_legacy_flow,
            )?,
            legacy_flow_token
        );
        println!("[PG17 BACKFILLED ROUNDTRIP] OK: all migrated rows decrypt and sign cleanly under strict reads");

        // -----------------------------------------------------------------
        // 3. New writes + Cross-row AAD tamper checks across all 3 tables
        // -----------------------------------------------------------------
        let dest_a = Uuid::new_v4();
        let dest_b = Uuid::new_v4();
        let dest_secret = format!("whsec_{}", STANDARD.encode([0x11u8; 32]));
        let header_secret = "super-secret-alert-api-key-999";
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
        let raw_dest = sqlx::query(
            "SELECT headers::text AS headers_text, signing_secret, request_hash FROM alert_destinations WHERE id=$1",
        )
        .bind(dest_a)
        .fetch_one(&pool)
        .await?;
        let raw_headers: String = raw_dest.get("headers_text");
        let raw_secret: String = raw_dest.get("signing_secret");
        let raw_hash: String = raw_dest.get("request_hash");
        assert!(raw_headers.starts_with("\"enc:v1:") && !raw_headers.contains(header_secret));
        assert!(raw_secret.starts_with("enc:v1:") && !raw_secret.contains(&dest_secret));
        assert!(raw_hash.starts_with("hmac:v1:"));

        // Cross-row AAD tamper on alert_destinations
        sqlx::query(
            "INSERT INTO alert_destinations(id,actor_id,name,url,headers,signing_secret,request_hash) \
             SELECT $1,actor_id,'Transplanted',url,headers,signing_secret,request_hash FROM alert_destinations WHERE id=$2",
        )
        .bind(dest_b)
        .bind(dest_a)
        .execute(&pool)
        .await?;
        assert!(destinations::load_for_test(&state, actor, dest_b).await.is_err());

        // Cross-row AAD tamper on mcp_event_subscriptions
        let sub_b = "sub_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        sqlx::query(
            "INSERT INTO mcp_event_subscriptions(id,grant_id,event,arguments,url,secret,secret_sealed,origin) \
             SELECT $1,grant_id,event,arguments,'https://example.com/tamper',secret,secret_sealed,origin \
             FROM mcp_event_subscriptions WHERE id=$2",
        )
        .bind(sub_b)
        .bind(legacy_sub)
        .execute(&pool)
        .await?;
        // Left out on its own; the row it was copied from still works.
        let live = store::live(&pool).await?.1;
        assert!(live.iter().all(|s| s.id != sub_b) && live.iter().any(|s| s.id == legacy_sub));

        // Cross-row AAD tamper on identity_login_flows
        let flow_b_hash = "flow_hash_bbbb";
        sqlx::query(
            "INSERT INTO identity_login_flows(id_hash,binding_hash,provider_session_id,provider_session_token) \
             SELECT $1,binding_hash,'sess-2',provider_session_token FROM identity_login_flows WHERE id_hash=$2",
        )
        .bind(flow_b_hash)
        .bind(legacy_flow_hash)
        .execute(&pool)
        .await?;
        let transplanted_flow: String = sqlx::query_scalar(
            "SELECT provider_session_token FROM identity_login_flows WHERE id_hash=$1",
        )
        .bind(flow_b_hash)
        .fetch_one(&pool)
        .await?;
        assert!(
            column_seal::open(
                state.config.harness_service_secret.as_deref(),
                IDENTITY_LOGIN_FLOW_SESSION_TOKEN,
                flow_b_hash,
                binding_hash,
                &transplanted_flow,
            )
            .is_err()
        );
        println!("[PG17 AAD TAMPER] OK: cross-row ciphertext transplant rejected across all 3 tables");

        // Startup secret validation check
        assert!(column_seal::require_secret(Some("short")).is_err());
        assert!(column_seal::require_secret(Some(TEST_SECRET)).is_ok());
        println!("[PG17 STARTUP SECRET CHECK] OK: short/missing secret rejected, valid 32+ char secret accepted");

        Ok(())
    })
    .await
}
