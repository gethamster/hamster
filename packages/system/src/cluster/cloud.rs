//! Optional private Studio composition. Credentials remain in existing Secrets.
use super::{name, text, validate};
use anyhow::{Result, ensure};
use reqwest::Url;
use serde_json::{Value, json};

pub fn enabled(stack: &Value) -> bool {
    stack["applications"]["studio"]["enabled"] == true
}
fn origin(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).map_err(|_| anyhow::anyhow!("invalid Studio/native origin"))?;
    ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none(),
        "Studio/native origins must not contain credentials, paths or query parameters"
    );
    Ok(url)
}
pub fn values(stack: &Value, images: &Value) -> Result<Value> {
    ensure!(
        !super::cloud_agent::enabled(stack) || enabled(stack),
        "cloud native agent requires Studio"
    );
    let cfg = &stack["applications"]["studio"];
    if cfg.is_null() {
        return Ok(json!({"studio":{"enabled":false}}));
    }
    ensure!(
        cfg["enabled"].is_boolean(),
        "Studio enabled must be boolean"
    );
    if !enabled(stack) {
        return Ok(json!({"studio":{"enabled":false}}));
    }
    let pin = &images["applications"]["studio"];
    let revision = text(pin, "source_revision")?;
    ensure!(
        validate::image(text(pin, "image")?)
            && revision.len() == 40
            && revision
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "Studio requires an immutable image and complete source revision"
    );
    let secret = text(cfg, "existing_secret")?;
    let database = text(cfg, "database_secret")?;
    ensure!(
        name(secret) && name(database) && secret != database,
        "Studio requires distinct existing environment and database Secrets"
    );
    let public = origin(text(cfg, "public_origin")?)?;
    ensure!(
        public.scheme() == "https" && public.host_str().is_some(),
        "cloud Studio requires a private HTTPS origin"
    );
    let native = origin(text(cfg, "native_origin")?)?;
    let namespace = text(&stack["cluster"], "namespace")?;
    let suffix = format!(".{namespace}.svc.cluster.local");
    let native_service = native
        .host_str()
        .and_then(|host| host.strip_suffix(&suffix));
    ensure!(
        ["http", "https"].contains(&native.scheme()) && native_service.is_some_and(name),
        "native origin must name a private Service in the selected namespace"
    );
    ensure!(
        name(text(cfg, "installation")?),
        "invalid Studio installation scope"
    );
    Ok(json!({"studio": {
        "enabled":true,"image":pin["image"],"existingSecret":secret,
        "databaseSecret":database,"publicOrigin":cfg["public_origin"],
        "installation":cfg["installation"],"releaseSnapshot":cfg["release_snapshot"].as_bool().unwrap_or(false)
    }, "agent":super::cloud_agent::values(stack, images)?}))
}
pub fn secrets(stack: &Value, env: &Value, database: &Value) -> Result<()> {
    ensure!(
        env.get("FOUNDRY_SMOKE_TOKEN").is_none(),
        "cloud Studio cannot use a smoke identity"
    );
    for key in [
        "FOUNDRY_GOOGLE_CLIENT_ID",
        "FOUNDRY_GOOGLE_CLIENT_SECRET",
        "FOUNDRY_BOOTSTRAP_SUBJECT",
        "FOUNDRY_ADAM_SERVICE_SECRET",
    ] {
        ensure!(
            !text(env, key)?.trim().is_empty(),
            "Studio Secret required key missing: {key}"
        );
    }
    ensure!(
        text(env, "FOUNDRY_ADAM_SERVICE_SECRET")?.len() >= 32,
        "Studio/native service secret must be at least 32 bytes"
    );
    let db = Url::parse(text(database, "DATABASE_URL")?)
        .map_err(|_| anyhow::anyhow!("invalid Studio PostgreSQL connection"))?;
    let modes: Vec<_> = db
        .query_pairs()
        .filter(|(key, _)| ["sslmode", "ssl-mode"].contains(&key.as_ref()))
        .map(|(_, value)| value.into_owned())
        .collect();
    ensure!(
        ["postgres", "postgresql"].contains(&db.scheme())
            && db.host_str().is_some()
            && db.path().len() > 1
            && modes.len() == 1
            && ["require", "verify-ca", "verify-full"].contains(&modes[0].as_str()),
        "cloud Studio requires external PostgreSQL with TLS"
    );
    let legacy = origin(text(env, "FOUNDRY_ADAM_URL")?)?;
    let suffix = format!(
        ".{}.svc.cluster.local",
        text(&stack["cluster"], "namespace")?
    );
    ensure!(
        ["http", "https"].contains(&legacy.scheme())
            && legacy
                .host_str()
                .is_some_and(|host| host.ends_with(&suffix)),
        "Studio legacy Adam endpoint must stay private in the selected namespace"
    );
    let bindings: Value = serde_json::from_str(text(env, "FOUNDRY_BACKEND_CREDENTIALS_JSON")?)
        .map_err(|_| anyhow::anyhow!("invalid Studio backend credentials JSON"))?;
    ensure!(
        bindings.is_object(),
        "Studio backend credentials must be an object"
    );
    let routes: Value = serde_json::from_str(text(env, "FOUNDRY_ORGANIZATION_EXECUTION_JSON")?)
        .map_err(|_| anyhow::anyhow!("invalid Studio organization execution JSON"))?;
    let routes = routes
        .as_object()
        .filter(|routes| !routes.is_empty())
        .ok_or_else(|| anyhow::anyhow!("Studio requires explicit organization execution routes"))?;
    for (organization, route) in routes {
        ensure!(
            uuid::Uuid::parse_str(organization).is_ok(),
            "Studio route requires an organization UUID"
        );
        let object = route
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("Studio route must be an object"))?;
        ensure!(
            object.keys().all(|key| [
                "tenantId",
                "projectId",
                "runtimeUrl",
                "applicationId",
                "revision"
            ]
            .contains(&key.as_str())),
            "unknown Studio organization route field"
        );
        ensure!(
            route["applicationId"] == "system-agent",
            "Studio organization route requires system-agent"
        );
        for key in ["tenantId", "projectId", "applicationId", "revision"] {
            let value = text(route, key)?;
            ensure!(
                !value.trim().is_empty()
                    && value != "*"
                    && value.len() <= 256
                    && !value.chars().any(char::is_control),
                "Studio route identity missing: {key}"
            );
        }
        ensure!(
            route["runtimeUrl"] == stack["applications"]["studio"]["native_origin"],
            "Studio organization route differs from selected private native origin"
        );
    }
    Ok(())
}
