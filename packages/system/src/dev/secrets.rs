//! Private developer credentials, generated once and kept outside every checkout.
//! The runtime files use the layout the existing local helpers already read.
use super::layout::{Layout, ports};
use anyhow::{Context, Result};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
};

#[derive(Serialize, Deserialize)]
pub struct Secrets {
    pub organization: String,
    pub smoke_token: String,
    pub service_secret: String,
    pub transport_token: String,
    pub postgres_password: String,
    pub s3_access_key: String,
    pub s3_secret_key: String,
    pub bucket: String,
}

pub fn token() -> Result<String> {
    let mut bytes = [0u8; 32];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

pub fn private_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// Atomically writes an owner-only file.
pub fn private_file(path: &Path, contents: &[u8]) -> Result<()> {
    let temporary = path.with_extension("tmp");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temporary)?;
    file.write_all(contents)?;
    file.sync_all()?;
    fs::rename(&temporary, path)?;
    Ok(())
}

pub fn ensure(layout: &Layout) -> Result<Secrets> {
    private_dir(&layout.state)?;
    let path = layout.path("dev.json");
    if path.exists() {
        return serde_json::from_slice(&fs::read(&path)?).context("read dev.json");
    }
    let secrets = Secrets {
        organization: uuid::Uuid::new_v4().to_string(),
        smoke_token: token()?,
        service_secret: token()?,
        transport_token: token()?,
        postgres_password: token()?,
        s3_access_key: format!("dev{}", &token()?[..17]).to_lowercase(),
        s3_secret_key: token()?,
        bucket: "supabuild-dev-knowledge".into(),
    };
    private_file(&path, &serde_json::to_vec_pretty(&secrets)?)?;
    Ok(secrets)
}

pub fn database_url(secrets: &Secrets) -> String {
    format!(
        "postgres://supabuild:{}@127.0.0.1:{}/supabuild",
        secrets.postgres_password,
        ports().postgres
    )
}

pub fn execution(secrets: &Secrets, runtime_url: Option<String>) -> Value {
    let mut entry = json!({"tenantId":"local-team","projectId":"coordination",
        "applicationId":"system-agent","revision":"local-dev"});
    if let Some(url) = runtime_url {
        entry["runtimeUrl"] = json!(url);
    }
    json!({ secrets.organization.as_str(): entry })
}

/// Private runtime files: the owner reads execution.json; local tools
/// and evaluations read the service and knowledge configuration.
pub fn write_runtime_files(layout: &Layout, secrets: &Secrets) -> Result<()> {
    let write = |name: &str, value: Value| -> Result<()> {
        private_file(&layout.path(name), &serde_json::to_vec_pretty(&value)?)
    };
    write(
        "service.json",
        json!({"organization":secrets.organization,"smoke_token":secrets.smoke_token}),
    )?;
    write(
        "mcp-service.env.json",
        json!({"ADAM_STUDIO_SERVICE_SECRET":secrets.service_secret}),
    )?;
    // The owner's execution.json is exactly Studio's STUDIO_ORGANIZATION_EXECUTION_JSON.
    write(
        "execution.json",
        execution(
            secrets,
            Some(format!("http://127.0.0.1:{}", super::layout::ports().chief)),
        ),
    )?;
    write(
        "knowledge-env.json",
        json!({
            "TEST_DATABASE_URL": database_url(secrets),
            "SYSTEM_KNOWLEDGE_S3_ENDPOINT": format!("http://127.0.0.1:{}", ports().rustfs),
            "SYSTEM_KNOWLEDGE_S3_BUCKET": secrets.bucket,
            "SYSTEM_KNOWLEDGE_S3_ACCESS_KEY": secrets.s3_access_key,
            "SYSTEM_KNOWLEDGE_S3_SECRET_KEY": secrets.s3_secret_key,
        }),
    )?;
    private_file(
        &layout.path("transport-token"),
        secrets.transport_token.as_bytes(),
    )?;
    Ok(())
}
