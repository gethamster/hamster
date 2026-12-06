//! A local OIDC authority used by transport contract tests.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::json;
use std::os::unix::fs::PermissionsExt;

pub struct IdentityFixture {
    pub path: std::path::PathBuf,
    pub token: String,
    _root: tempfile::TempDir,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for IdentityFixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl IdentityFixture {
    pub async fn start() -> Self {
        Self::serve(None).await
    }

    /// An issuer whose every token request gets a new token that lives `seconds`, for
    /// tests of what a caller does when its token is about to expire.
    pub async fn start_with_lifetime(seconds: u64) -> Self {
        Self::serve(Some(seconds)).await
    }

    async fn serve(lifetime: Option<u64>) -> Self {
        let root = tempfile::tempdir().unwrap();
        let pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384).unwrap();
        let point = pair.public_key_raw();
        let x = URL_SAFE_NO_PAD.encode(&point[1..49]);
        let y = URL_SAFE_NO_PAD.encode(&point[49..]);
        let key = jsonwebtoken::EncodingKey::from_ec_pem(pair.serialize_pem().as_bytes()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::ES384);
        header.kid = Some("fixture".into());
        let mint = {
            let issuer = issuer.clone();
            move |issued_at: u64, lifetime: u64, id: String| {
                jsonwebtoken::encode(&header,&json!({"iss":issuer,"sub":"test-agent","aud":"test","iat":issued_at,"exp":issued_at+lifetime,"jti":id}),&key).unwrap()
            }
        };
        let token = mint(now, lifetime.unwrap_or(300), "fixture".into());
        let metadata = json!({"issuer":issuer,"jwks_uri":format!("{issuer}/keys"),"token_endpoint":format!("{issuer}/token"),"introspection_endpoint":format!("{issuer}/introspect")});
        let keys = json!({"keys":[{"kty":"EC","crv":"P-384","alg":"ES384","use":"sig","kid":"fixture","x":x,"y":y}]});
        let endpoint_token = token.clone();
        let app = axum::Router::new()
            .route(
                "/.well-known/openid-configuration",
                axum::routing::get(move || {
                    let metadata = metadata.clone();
                    async move { axum::Json(metadata) }
                }),
            )
            .route(
                "/keys",
                axum::routing::get(move || {
                    let keys = keys.clone();
                    async move { axum::Json(keys) }
                }),
            )
            .route(
                "/token",
                axum::routing::post(move || {
                    let token = match lifetime {
                        Some(lifetime) => {
                            let now = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap();
                            mint(
                                now.as_secs(),
                                lifetime,
                                format!("fixture-{}", now.as_nanos()),
                            )
                        }
                        None => endpoint_token.clone(),
                    };
                    async move { axum::Json(json!({"access_token":token,"token_type":"Bearer"})) }
                }),
            );
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let path = configuration(root.path(), &issuer, "test-agent");
        Self {
            path,
            token,
            _root: root,
            task,
        }
    }
}

/// Write an owner-only synthetic configuration without starting an issuer.
pub fn configuration(root: &std::path::Path, issuer: &str, subject: &str) -> std::path::PathBuf {
    let secret = root.join(format!("{subject}-secret"));
    std::fs::write(&secret, "synthetic-credential").unwrap();
    std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o600)).unwrap();
    let path = root.join(format!("{subject}-identity.json"));
    std::fs::write(&path, json!({"issuer":issuer,"subject":subject,"audience":"test","client_id":subject,"client_secret_file":secret,"introspection_client_id":"api","introspection_client_secret_file":secret,"scopes":["openid"]}).to_string()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    path
}
