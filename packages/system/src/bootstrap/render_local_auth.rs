//! Mount dedicated identity API credentials into Studio for every composition scope.
use anyhow::{Result, ensure};
use serde_json::{Value, json};

pub(super) fn apply(_scope: &str, lock: &Value, composition: &mut Value) -> Result<()> {
    apply_rustfs(lock, composition)?;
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

fn apply_rustfs(lock: &Value, composition: &mut Value) -> Result<()> {
    let Some(identity) = lock.pointer("/application_runtime/rustfs_oidc") else {
        return Ok(());
    };
    let service = composition.pointer_mut("/services/rustfs").ok_or_else(|| {
        anyhow::anyhow!("explicit RustFS identity binding requires the owning service")
    })?;
    let path = std::path::Path::new(
        identity["env_file"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("private RustFS OIDC environment missing"))?,
    );
    let metadata = std::fs::symlink_metadata(path)?;
    use std::os::unix::fs::PermissionsExt;
    ensure!(
        path.is_absolute()
            && path.canonicalize()? == path
            && metadata.is_file()
            && metadata.permissions().mode() & 0o077 == 0
            && metadata.len() <= 16384,
        "RustFS OIDC environment must be a bounded private regular file"
    );
    if service.get("env_file").is_none() {
        service["env_file"] = json!([]);
    }
    let files = service["env_file"]
        .as_array_mut()
        .ok_or_else(|| anyhow::anyhow!("RustFS environment files must be an array"))?;
    ensure!(
        !files
            .iter()
            .any(|file| file["path"] == path.display().to_string()),
        "RustFS OIDC environment already projected"
    );
    files.push(json!({"path":path,"format":"raw"}));
    if let Some(environment) = service
        .get_mut("environment")
        .and_then(Value::as_object_mut)
    {
        environment.retain(|key, _| {
            !key.starts_with("RUSTFS_IDENTITY_OPENID_") && key != "RUSTFS_BROWSER_REDIRECT_URL"
        });
        if let Some(existing) = environment
            .get("RUSTFS_OUTBOUND_ALLOW_ORIGINS")
            .and_then(Value::as_str)
        {
            let issuer = identity["issuer"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("RustFS issuer missing"))?;
            let origins = if existing.trim().is_empty() {
                issuer.to_owned()
            } else if existing.split(',').any(|value| value.trim() == issuer) {
                existing.to_owned()
            } else {
                format!("{existing},{issuer}")
            };
            environment.insert("RUSTFS_OUTBOUND_ALLOW_ORIGINS".into(), json!(origins));
        }
    }
    Ok(())
}

#[cfg(test)]
mod service_identity_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn projects_private_oidc_environment_only_into_rustfs_preserving_machine_auth() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().canonicalize()?.join("rustfs-oidc.env");
        std::fs::write(
            &path,
            "RUSTFS_IDENTITY_OPENID_CLIENT_SECRET=synthetic
",
        )?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        let lock = json!({"application_runtime":{"rustfs_oidc":{"env_file":path,"issuer":"http://localhost:18883"}}});
        let mut composition = json!({"services":{"rustfs":{"environment":{"RUSTFS_ACCESS_KEY":"existing-machine-access","RUSTFS_SECRET_KEY":"existing-machine-secret","RUSTFS_OUTBOUND_ALLOW_ORIGINS":"https://existing.example"},"volumes":["existing-data:/data"]},"studio":{"environment":{}}}});
        apply("standalone", &lock, &mut composition)?;
        let service = &composition["services"]["rustfs"];
        assert_eq!(
            service["environment"]["RUSTFS_ACCESS_KEY"],
            "existing-machine-access"
        );
        assert_eq!(
            service["environment"]["RUSTFS_SECRET_KEY"],
            "existing-machine-secret"
        );
        assert_eq!(service["volumes"], json!(["existing-data:/data"]));
        assert_eq!(
            service["environment"]["RUSTFS_OUTBOUND_ALLOW_ORIGINS"],
            "https://existing.example,http://localhost:18883"
        );
        assert_eq!(service["env_file"], json!([{"path":path,"format":"raw"}]));
        assert_eq!(composition["services"]["studio"]["environment"], json!({}));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))?;
        assert!(apply("standalone", &lock, &mut composition).is_err());
        Ok(())
    }
}
