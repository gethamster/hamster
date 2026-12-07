//! In-process OIDC authority for isolated database contract probes.
//! Tests using this fixture run serially because installation configuration is process-wide.
use axum::{
    Json, Router,
    extract::State,
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::signature::{ECDSA_P384_SHA384_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
use serde_json::{Value, json};
use std::{os::unix::fs::PermissionsExt, sync::Arc};

struct Authority {
    issuer: String,
    jwks: Value,
    public: Vec<u8>,
}

pub(crate) struct Fixture {
    issuer: String,
    signing: jsonwebtoken::EncodingKey,
    _files: tempfile::TempDir,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Fixture {
    pub async fn start() -> anyhow::Result<Self> {
        let random = ring::rand::SystemRandom::new();
        let der = EcdsaKeyPair::generate_pkcs8(&ECDSA_P384_SHA384_FIXED_SIGNING, &random)
            .map_err(|_| anyhow::anyhow!("fixture key"))?;
        let pair =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P384_SHA384_FIXED_SIGNING, der.as_ref(), &random)
                .map_err(|_| anyhow::anyhow!("fixture key"))?;
        let point = pair.public_key().as_ref();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let issuer = format!("http://{}", listener.local_addr()?);
        let authority = Arc::new(Authority {
            issuer: issuer.clone(),
            public: point.to_vec(),
            jwks: json!({"keys":[{"kty":"EC","crv":"P-384","alg":"ES384","use":"sig",
                "kid":"fixture","x":URL_SAFE_NO_PAD.encode(&point[1..49]),
                "y":URL_SAFE_NO_PAD.encode(&point[49..])}]}),
        });
        let app = Router::new()
            .route("/.well-known/openid-configuration", get(|State(a): State<Arc<Authority>>| async move {
                Json(json!({"issuer":a.issuer,"jwks_uri":format!("{}/keys",a.issuer),
                    "token_endpoint":format!("{}/token",a.issuer),"introspection_endpoint":format!("{}/introspect",a.issuer)}))
            }))
            .route("/keys", get(|State(a): State<Arc<Authority>>| async move { Json(a.jwks.clone()) }))
            .route("/introspect", post(|State(a): State<Arc<Authority>>, axum::Form(form): axum::Form<std::collections::HashMap<String,String>>| async move {
                let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::ES384);
                validation.set_issuer(&[&a.issuer]); validation.set_audience(&["system"]);
                let value = form.get("token").and_then(|token| jsonwebtoken::decode::<Value>(token,
                    &jsonwebtoken::DecodingKey::from_ec_der(&a.public), &validation).ok());
                Json(match value { Some(v) => json!({"active":true,"sub":v.claims["sub"]}), None => json!({"active":false}) })
            }))
            .route("/v2/users/{id}", get(|axum::extract::Path(id): axum::extract::Path<String>| async move {
                Json(json!({"user":{"userId":id,"details":{"resourceOwner":"fixture-org"},"machine":{},"state":"USER_STATE_ACTIVE"}}))
            })).with_state(authority);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let files = tempfile::tempdir()?;
        let write = |name: &str, value: &str| -> anyhow::Result<std::path::PathBuf> {
            let path = files.path().join(name);
            std::fs::write(&path, value)?;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
            Ok(path)
        };
        let secret = write("secret", "synthetic-fixture-credential")?;
        let config = write(
            "identity.json",
            &json!({"issuer":issuer,"subject":"studio","audience":"system",
            "client_id":"studio","client_secret_file":secret,"introspection_client_id":"api",
            "introspection_client_secret_file":secret,"scopes":["openid"]})
            .to_string(),
        )?;
        // SAFETY: ignored database probes invoke this fixture serially, in their own process.
        #[allow(unsafe_code)]
        unsafe {
            std::env::remove_var("STUDIO_OIDC_ISSUER");
            for (name, value) in [
                (
                    "SYSTEM_SERVICE_IDENTITY_FILE",
                    config.to_string_lossy().into_owned(),
                ),
                ("STUDIO_ZITADEL_API_URL", issuer.clone()),
                (
                    "STUDIO_ZITADEL_SERVICE_TOKEN_FILE",
                    secret.to_string_lossy().into_owned(),
                ),
                ("STUDIO_OIDC_CLIENT_ID", "fixture-client".into()),
                ("STUDIO_ZITADEL_ORG_ID", "fixture-org".into()),
                ("SYSTEM_AGENT_SERVICE_SUBJECT", "runtime".into()),
                ("SYSTEM_OWNER_SUBJECT", "sandbox-owner".into()),
            ] {
                std::env::set_var(name, value);
            }
            std::env::remove_var("STUDIO_ZITADEL_SERVICE_KEY_FILE");
        }
        let fixture = Self {
            issuer,
            signing: jsonwebtoken::EncodingKey::from_ec_der(der.as_ref()),
            _files: files,
            server,
        };
        // SAFETY: fixture-backed database probes run serially in their own process.
        #[allow(unsafe_code)]
        unsafe {
            std::env::set_var("SYSTEM_TEST_RUNTIME_BEARER", fixture.token("runtime"));
        }
        Ok(fixture)
    }

    pub fn issuer(&self) -> &str {
        &self.issuer
    }

    pub fn enable_management(&self) {
        // SAFETY: the database probe runs alone and owns this process configuration.
        #[allow(unsafe_code)]
        unsafe {
            std::env::set_var("STUDIO_OIDC_ISSUER", &self.issuer);
        }
    }

    pub fn token(&self, subject: &str) -> String {
        let now = chrono::Utc::now().timestamp();
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::ES384);
        header.kid = Some("fixture".into());
        jsonwebtoken::encode(
            &header,
            &json!({"iss":self.issuer,"sub":subject,"aud":"system",
            "iat":now,"exp":now+300,"jti":uuid::Uuid::new_v4().to_string()}),
            &self.signing,
        )
        .unwrap()
    }
}

pub(crate) fn runtime_bearer() -> String {
    std::env::var("SYSTEM_TEST_RUNTIME_BEARER")
        .expect("database probe must start its identity fixture")
}

pub(crate) fn session_context(token: &str, secret: &str) -> serde_json::Value {
    let key = system_identity::proof::SigningKey::derive_p384(secret, "system-to-agent").unwrap();
    system_identity::proof::verify(
        token,
        &key.public_key(),
        &crate::agent_access::local_principal().unwrap(),
        "adam-studio",
        chrono::Utc::now().timestamp() as u64,
    )
    .unwrap()
}

pub(crate) fn proof(
    claims: &serde_json::Value,
    secret: &[u8],
) -> Result<String, system_identity::Error> {
    let local =
        crate::agent_access::local_principal().map_err(|_| system_identity::Error::InvalidTrust)?;
    let subject = if claims["iss"] == "studio" {
        local.subject().to_owned()
    } else {
        studio_core::env::var("SYSTEM_AGENT_SERVICE_SUBJECT")
            .map_err(|_| system_identity::Error::InvalidTrust)?
    };
    proof_as(claims, secret, &subject)
}

pub(crate) fn proof_as(
    claims: &serde_json::Value,
    secret: &[u8],
    subject: &str,
) -> Result<String, system_identity::Error> {
    let local =
        crate::agent_access::local_principal().map_err(|_| system_identity::Error::InvalidTrust)?;
    let principal = system_identity::Principal::new(local.issuer(), subject)?;
    let direction = if claims["iss"] == "studio" {
        "system-to-agent"
    } else {
        "agent-to-system"
    };
    let key = system_identity::proof::SigningKey::derive_p384(
        std::str::from_utf8(secret).map_err(|_| system_identity::Error::InvalidTrust)?,
        direction,
    )?;
    key.sign(
        &principal,
        claims["aud"]
            .as_str()
            .ok_or(system_identity::Error::InvalidTrust)?,
        claims,
        claims["iat"]
            .as_u64()
            .ok_or(system_identity::Error::InvalidTrust)?,
    )
}

pub(crate) async fn bind_token(
    pool: &sqlx::PgPool,
    token: &str,
    binding: uuid::Uuid,
) -> anyhow::Result<()> {
    use sha2::Digest;
    sqlx::query("INSERT INTO agent_token_bindings(token_sha256,agent_principal_id,binding_id,generation,expires_at) SELECT $1,w.agent_principal_id,b.id,b.generation,now()+interval '5 minutes' FROM team_delivery_bindings b JOIN team_work w ON w.thread_id=b.thread_id WHERE b.id=$2 UNION ALL SELECT $1,w.agent_principal_id,b.id,b.generation,now()+interval '5 minutes' FROM team_workspace_bindings b JOIN team_workspaces w ON w.project_id=b.project_id WHERE b.id=$2")
        .bind(hex::encode(sha2::Sha256::digest(token.as_bytes()))).bind(binding).execute(pool).await?;
    Ok(())
}
