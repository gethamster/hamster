//! Mount dedicated identity API credentials into Studio for every composition scope.
use anyhow::{Result, ensure};
use serde_json::{Value, json};

pub(super) fn apply(_scope: &str, lock: &Value, composition: &mut Value) -> Result<()> {
    let Some(identity) = lock.pointer("/application_runtime/studio_local_auth") else {
        return Ok(());
    };
    let Some(service) = composition.pointer_mut("/services/studio") else {
        return Ok(());
    };
    let uid = identity["uid"]
        .as_u64()
        .filter(|uid| *uid > 0 && *uid <= u32::MAX as u64)
        .ok_or_else(|| anyhow::anyhow!("non-root identity owner missing"))?;
    let gid = identity["gid"]
        .as_u64()
        .filter(|gid| *gid <= u32::MAX as u64)
        .ok_or_else(|| anyhow::anyhow!("identity group missing"))?;
    let user = format!("{uid}:{gid}");
    ensure!(
        service.get("user").is_none_or(|existing| existing == &user),
        "Studio container user conflicts with identity credential owner"
    );
    if service.get("volumes").is_none() {
        service["volumes"] = json!([]);
    }
    if service.get("environment").is_none() {
        service["environment"] = json!({});
    }
    let environment = identity["environment"]
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("identity configuration missing"))?;
    for (key, value) in environment {
        service["environment"][key] = value.clone();
    }
    for file in identity["files"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("identity credential mounts missing"))?
    {
        let source = file["file"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("identity credential source missing"))?;
        let path = std::path::Path::new(source);
        let metadata = std::fs::symlink_metadata(path)?;
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        ensure!(
            path.is_absolute()
                && path.canonicalize()? == path
                && metadata.is_file()
                && metadata.nlink() == 1
                && metadata.permissions().mode() & 0o077 == 0
                && metadata.uid() as u64 == uid
                && metadata.gid() as u64 == gid,
            "identity credential ownership or permissions differ"
        );
        let target = file["target"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("identity credential target missing"))?;
        let key = file["key"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("identity credential setting missing"))?;
        ensure!(
            matches!(
                (key, target),
                (
                    "STUDIO_ZITADEL_SERVICE_KEY_FILE",
                    "/run/studio-identity/service-key.json"
                ) | (
                    "STUDIO_ZITADEL_SERVICE_TOKEN_FILE",
                    "/run/studio-identity/service-token"
                ) | (
                    "STUDIO_IDENTITY_SETUP_TOKEN_FILE",
                    "/run/studio-identity/setup-token"
                )
            ),
            "invalid identity mount target"
        );
        let volumes = service["volumes"]
            .as_array_mut()
            .ok_or_else(|| anyhow::anyhow!("Studio volumes must be an array"))?;
        ensure!(
            !volumes.iter().any(|mount| mount["target"] == target),
            "identity credential target already mounted"
        );
        volumes.push(json!({"type":"bind","source":source,"target":target,"read_only":true,"bind":{"create_host_path":false}}));
        service["environment"][key] = json!(target);
    }
    service["user"] = json!(user);
    Ok(())
}
