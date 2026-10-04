//! Private single-writer native runtime with isolated AX execution.
use super::{name, text, validate};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
const AX_REVISION: &str = "d8ed0fe38bceb7842d3c47817d53d16ccdfcb601";
pub fn enabled(stack: &Value) -> bool {
    stack["applications"]["agent"]["enabled"] == true
}
fn digest(raw: &str, prefix: &str, length: usize) -> bool {
    raw.strip_prefix(prefix).is_some_and(|value| {
        value.len() == length
            && value
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}
pub fn values(stack: &Value, images: &Value) -> Result<Value> {
    let application = &stack["applications"]["agent"];
    ensure!(
        application.is_null() || application["enabled"].is_boolean(),
        "native enabled must be boolean"
    );
    if !enabled(stack) {
        return Ok(json!({"enabled":false}));
    }
    let cfg = &stack["applications"]["agent"];
    let pin = &images["applications"]["agent"];
    ensure!(
        super::cloud::enabled(stack),
        "cloud native agent requires Studio"
    );
    ensure!(
        validate::image(text(pin, "image")?)
            && digest(text(pin, "source_revision")?, "", 40)
            && digest(text(pin, "application_revision")?, "source:", 64)
            && digest(text(pin, "native_deployment_id")?, "build:", 32)
            && pin["sandbox_backend"] == "ax",
        "native cloud image requires verified AX package identities"
    );
    let actor = &images["dependencies"]["native_actor"];
    ensure!(
        validate::image(text(actor, "image")?)
            && digest(text(actor, "source_revision")?, "", 40)
            && actor["ax_revision"] == AX_REVISION,
        "native actor image requires pinned source and AX revision"
    );
    for key in ["existing_secret", "owner_secret", "atespace"] {
        ensure!(name(text(cfg, key)?), "invalid native cloud setting: {key}");
    }
    let storage = cfg["storage_gib"]
        .as_u64()
        .filter(|v| *v > 0 && *v <= 1024)
        .ok_or_else(|| anyhow::anyhow!("invalid native persistent storage"))?;
    ensure!(
        stack["ax_management_tunnels"]["enabled"] == true,
        "native AX runtime requires exact pod management tunnels"
    );
    let ns = text(&stack["cluster"], "namespace")?;
    ensure!(
        stack["applications"]["studio"]["native_origin"]
            == format!("http://native-agent.{ns}.svc.cluster.local:8080"),
        "Studio must bind the native cloud service"
    );
    Ok(
        json!({"enabled":true,"image":pin["image"],"existingSecret":cfg["existing_secret"],"ownerSecret":cfg["owner_secret"],"storageGi":storage,"atespace":cfg["atespace"],"actorImage":actor["image"],"axRevision":AX_REVISION,"applicationRevision":pin["application_revision"],"nativeDeploymentId":pin["native_deployment_id"]}),
    )
}
pub fn secrets(
    stack: &Value,
    images: &Value,
    native: &Value,
    studio: &Value,
    owner: &Value,
) -> Result<()> {
    for key in ["SYSTEM_AGENT_INTERNAL_SECRET", "ADAM_OAUTH_SECRET"] {
        ensure!(
            text(native, key)?.len() >= 32,
            "native persistent authentication secret required: {key}"
        );
    }
    ensure!(
        native["ADAM_FOUNDRY_SERVICE_AUDIENCE"]
            .as_str()
            .unwrap_or("adam-foundry")
            == studio["FOUNDRY_ADAM_SERVICE_AUDIENCE"]
                .as_str()
                .unwrap_or("adam-foundry"),
        "Studio/native assertion audience differs"
    );
    ensure!(
        !text(native, "SYSTEM_AGENT_AX_TOKEN_SECRET")?
            .trim()
            .is_empty()
            && text(native, "SYSTEM_AGENT_AX_TOKEN_SECRET")?.len() >= 32,
        "native AX private token secret required"
    );
    ensure!(
        native.get("ADAM_SANDBOX").is_none() || native["ADAM_SANDBOX"] == "ax",
        "native cloud runtime cannot override compiled AX backend"
    );
    ensure!(
        native["ADAM_FOUNDRY_SERVICE_SECRET"] == studio["FOUNDRY_ADAM_SERVICE_SECRET"],
        "Studio/native service secret differs"
    );
    let routes: Value =
        serde_json::from_str(text(native, "ADAM_FOUNDRY_ORGANIZATION_EXECUTION_JSON")?)
            .map_err(|_| anyhow::anyhow!("invalid native organization routes"))?;
    let bindings: Value =
        serde_json::from_str(text(studio, "FOUNDRY_ORGANIZATION_EXECUTION_JSON")?)
            .map_err(|_| anyhow::anyhow!("invalid Studio organization routes"))?;
    ensure!(
        routes == bindings,
        "Studio/native organization routes differ"
    );
    let routes = routes
        .as_object()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| anyhow::anyhow!("native organization grants required"))?;
    for route in routes.values() {
        ensure!(
            route["applicationId"] == "system-agent"
                && route["revision"] == images["applications"]["agent"]["application_revision"],
            "native route differs from verified package revision"
        );
    }
    ensure!(
        !text(owner, "access.json")?.is_empty(),
        "explicit model owner access file required"
    );
    // Parse only to establish that this is the explicit access-only credential shape.
    let credential: Value = serde_json::from_str(text(owner, "access.json")?)
        .map_err(|_| anyhow::anyhow!("invalid model owner access file"))?;
    ensure!(
        credential["auth_mode"] == "chatgpt"
            && credential["tokens"]["access_token"]
                .as_str()
                .is_some_and(|v| !v.is_empty())
            && credential["tokens"]["account_id"]
                .as_str()
                .is_some_and(|v| !v.is_empty())
            && credential["tokens"].get("refresh_token").is_none()
            && text(owner, "access.json")?.len() <= 64 * 1024,
        "model owner access file must contain explicit access-only owner credentials"
    );
    ensure!(
        text(&stack["applications"]["agent"], "atespace")?.len() <= 63,
        "invalid native AX namespace"
    );
    Ok(())
}
