//! Bind only a validated local setup capability into the local Studio container.
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};

pub(super) fn apply(scope: &str, lock: &Value, composition: &mut Value) -> Result<()> {
    let Some(local) = lock.pointer("/application_runtime/studio_local_auth") else {
        return Ok(());
    };
    let Some(service) = composition.pointer_mut("/services/studio") else {
        return Ok(());
    };
    ensure!(
        scope == "local",
        "local Studio authentication cannot be mounted in another scope"
    );
    let origin_text = local["origin"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("local Studio origin missing"))?;
    let origin = url::Url::parse(origin_text)?;
    let loopback = match origin.host() {
        Some(url::Host::Domain(host)) => host == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    ensure!(
        loopback
            && matches!(origin.scheme(), "http" | "https")
            && origin.origin().ascii_serialization() == origin_text
            && origin.username().is_empty()
            && origin.password().is_none(),
        "local Studio origin must be canonical loopback"
    );
    ensure!(
        private_publication(service, &origin),
        "local Studio authentication requires an explicit loopback port publication"
    );
    let uid = local["uid"]
        .as_u64()
        .and_then(|value| u32::try_from(value).ok())
        .filter(|uid| *uid != 0)
        .ok_or_else(|| anyhow::anyhow!("local Studio container requires a non-root owner"))?;
    let gid = local["gid"]
        .as_u64()
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| anyhow::anyhow!("local Studio group is invalid"))?;
    let path = Path::new(
        local["file"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("local setup capability file missing"))?,
    );
    ensure!(
        path.is_absolute() && path.canonicalize()? == path,
        "local setup capability path must be canonical"
    );
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.nlink() == 1
            && metadata.permissions().mode() & 0o077 == 0
            && (32..=256).contains(&metadata.len())
            && metadata.uid() == uid
            && metadata.gid() == gid,
        "local setup capability ownership or permissions differ"
    );
    crate::install::apps::local_auth::validate_capability(path)?;
    let user = format!("{uid}:{gid}");
    ensure!(
        service.get("user").is_none_or(|existing| existing == &user),
        "local Studio container user conflicts with capability owner"
    );
    if service.get("volumes").is_none() {
        service["volumes"] = json!([]);
    }
    let volumes = service["volumes"]
        .as_array_mut()
        .ok_or_else(|| anyhow::anyhow!("Studio volume declarations must be an array"))?;
    ensure!(
        !volumes
            .iter()
            .any(|mount| mount["target"] == "/run/studio-local-setup-token"),
        "local setup capability target is already mounted"
    );
    volumes.push(json!({"type":"bind","source":path,"target":"/run/studio-local-setup-token","read_only":true,"bind":{"create_host_path":false}}));
    service["user"] = json!(user);
    if service.get("environment").is_none() {
        service["environment"] = json!({});
    }
    service["environment"]["FOUNDRY_LOCAL_AUTH"] = json!("true");
    service["environment"]["FOUNDRY_LOCAL_SETUP_TOKEN_FILE"] =
        json!("/run/studio-local-setup-token");
    Ok(())
}

fn private_publication(service: &Value, origin: &url::Url) -> bool {
    if service.get("network_mode").is_some() {
        return false;
    }
    let Some(ports) = service["ports"]
        .as_array()
        .filter(|ports| !ports.is_empty())
    else {
        return false;
    };
    ports.iter().all(|port| {
        let Some(port) = port.as_str() else {
            return false;
        };
        let mut fields = port.strip_suffix("/tcp").unwrap_or(port).rsplitn(3, ':');
        let target = fields.next();
        let published = fields.next().and_then(|value| value.parse::<u16>().ok());
        let host = fields.next().and_then(|value| {
            value
                .trim_start_matches('[')
                .trim_end_matches(']')
                .parse::<std::net::IpAddr>()
                .ok()
        });
        target == Some("8080")
            && published == origin.port_or_known_default()
            && host.is_some_and(|host| host.is_loopback())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, Value, Value) {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().canonicalize().unwrap().join("setup-token");
        fs::write(&path, "a".repeat(64)).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        if fs::metadata(&path).unwrap().uid() == 0 {
            std::os::unix::fs::chown(&path, Some(10001), Some(10001)).unwrap();
        }
        let m = fs::metadata(&path).unwrap();
        let lock = json!({"application_runtime":{"studio_local_auth":{"file":path,"uid":m.uid(),"gid":m.gid(),"origin":"http://localhost:17410"}}});
        (
            temp,
            lock,
            json!({"services":{"studio":{"environment":{},"ports":["127.0.0.1:17410:8080"]}}}),
        )
    }

    #[test]
    fn local_profile_binds_only_its_private_file_as_its_nonroot_owner() {
        let (_temp, lock, mut composition) = fixture();
        apply("local", &lock, &mut composition).unwrap();
        let expected = &lock["application_runtime"]["studio_local_auth"];
        let service = &composition["services"]["studio"];
        assert_eq!(
            service["user"],
            format!("{}:{}", expected["uid"], expected["gid"])
        );
        assert_eq!(
            service["volumes"],
            json!([{"type":"bind","source":expected["file"],"target":"/run/studio-local-setup-token","read_only":true,"bind":{"create_host_path":false}}])
        );
        assert_eq!(service["ports"], json!(["127.0.0.1:17410:8080"]));
    }

    #[test]
    fn disabled_and_remote_profiles_never_receive_local_mounts() {
        let (_temp, lock, mut composition) = fixture();
        assert!(apply("foundry", &lock, &mut composition).is_err());
        let before = composition.clone();
        apply("foundry", &json!({}), &mut composition).unwrap();
        assert_eq!(composition, before);
    }

    #[test]
    fn public_or_implicit_network_publication_cannot_enable_local_auth() {
        let (_temp, lock, composition) = fixture();
        for ports in [
            json!(["17410:8080"]),
            json!(["0.0.0.0:17410:8080"]),
            json!(["127.0.0.1:17411:8080"]),
            json!([]),
        ] {
            let mut invalid = composition.clone();
            invalid["services"]["studio"]["ports"] = ports;
            assert!(apply("local", &lock, &mut invalid).is_err());
            assert!(invalid["services"]["studio"].get("user").is_none());
        }
        let mut invalid = composition;
        invalid["services"]["studio"]["network_mode"] = json!("host");
        assert!(apply("local", &lock, &mut invalid).is_err());
    }

    #[test]
    fn root_owner_or_loose_permissions_cannot_be_rendered() {
        let (_temp, mut lock, mut composition) = fixture();
        let proper = lock.clone();
        lock["application_runtime"]["studio_local_auth"]["uid"] = json!(0);
        assert!(apply("local", &lock, &mut composition).is_err());
        lock = proper;
        fs::set_permissions(
            Path::new(
                lock["application_runtime"]["studio_local_auth"]["file"]
                    .as_str()
                    .unwrap(),
            ),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        assert!(apply("local", &lock, &mut composition).is_err());
    }
}
