//! Bounded OpenShell protocol encoding shared with the access-policy verifier.
use prost::Message;
use prost_reflect::{DescriptorPool, DynamicMessage};
use serde_json::Value;

fn descriptor(name: &str) -> Result<prost_reflect::MessageDescriptor, String> {
    let pool =
        DescriptorPool::decode(include_bytes!(concat!(env!("OUT_DIR"), "/openshell.bin")).as_ref())
            .map_err(|_| "Invalid OpenShell protocol.")?;
    pool.get_message_by_name(&format!("openshell.v1.{name}"))
        .ok_or_else(|| "Unknown OpenShell message.".into())
}
pub fn encode(name: &str, value: &Value) -> Result<Vec<u8>, String> {
    let text = serde_json::to_string(value).map_err(|_| "Invalid OpenShell request.")?;
    let mut json = serde_json::Deserializer::from_str(&text);
    let message = DynamicMessage::deserialize(descriptor(name)?, &mut json)
        .map_err(|_| "Invalid OpenShell request.")?;
    Ok(message.encode_to_vec())
}
pub fn decode(name: &str, value: &[u8]) -> Result<Value, String> {
    let message = DynamicMessage::decode(descriptor(name)?, value)
        .map_err(|_| "Invalid OpenShell response.")?;
    serde_json::to_value(message).map_err(|_| "Invalid OpenShell response.".into())
}
pub fn validate_profile(bytes: &[u8]) -> Result<(), String> {
    validate_profile_for_scope(bytes, crate::ExecutionScope::Process)
}

pub fn validate_profile_for_scope(
    bytes: &[u8],
    execution_scope: crate::ExecutionScope,
) -> Result<(), String> {
    let descriptor = descriptor("ProviderProfile")?;
    let message = DynamicMessage::decode(descriptor.clone(), bytes)
        .map_err(|_| "Invalid provider profile.")?;
    let value = serde_json::to_value(&message).map_err(|_| "Invalid provider profile.")?;
    let id = value["id"]
        .as_str()
        .and_then(crate::profile_id)
        .ok_or("Invalid provider profile name.")?;
    let annotations = &value["annotations"];
    let expected_scope = (execution_scope == crate::ExecutionScope::Sandbox).then_some("sandbox");
    if annotations["system.provider-execution-scope"].as_str() != expected_scope {
        return Err("Provider execution scope differs from the installation.".into());
    }
    let library = annotations["system.library"]
        .as_str()
        .ok_or("Missing provider library entry.")?;
    let method = annotations["system.method"]
        .as_str()
        .ok_or("Missing provider method.")?;
    let public = serde_json::from_str(
        annotations["system.config"]
            .as_str()
            .ok_or("Missing provider configuration.")?,
    )
    .map_err(|_| "Invalid provider configuration.")?;
    let expected = crate::resolve_for_scope(library, method, id, &public, execution_scope)?;
    let encoded = encode("ProviderProfile", &expected.profile)?;
    let expected = DynamicMessage::decode(descriptor, encoded.as_slice())
        .map_err(|_| "Invalid provider profile.")?;
    if message != expected {
        return Err("Provider profile differs from its library recipe.".into());
    }
    Ok(())
}

/// Recognize only exact published recipes that can be upgraded in place.
pub fn is_previous_profile(
    bytes: &[u8],
    execution_scope: crate::ExecutionScope,
) -> Result<bool, String> {
    let descriptor = descriptor("ProviderProfile")?;
    let message = DynamicMessage::decode(descriptor.clone(), bytes)
        .map_err(|_| "Invalid provider profile.")?;
    let value = serde_json::to_value(&message).map_err(|_| "Invalid provider profile.")?;
    let annotations = &value["annotations"];
    let (library, method) = match (
        annotations["system.library"].as_str(),
        annotations["system.method"].as_str(),
        execution_scope,
    ) {
        (Some("codex"), Some("subscription"), crate::ExecutionScope::Process) => {
            ("codex", "subscription")
        }
        (Some("our-git"), Some("token"), _) => ("our-git", "token"),
        _ => return Ok(false),
    };
    let id = value["id"]
        .as_str()
        .and_then(crate::profile_id)
        .ok_or("Invalid provider profile name.")?;
    let public = serde_json::from_str(
        annotations["system.config"]
            .as_str()
            .ok_or("Missing provider configuration.")?,
    )
    .map_err(|_| "Invalid provider configuration.")?;
    let mut expected =
        crate::resolve_for_scope(library, method, id, &public, execution_scope)?.profile;
    if library == "our-git" {
        expected["credentials"][0]["envVars"] = serde_json::json!([crate::OUR_GIT_TOKEN_KEY]);
    } else {
        expected["binaries"] = serde_json::json!([{"path":"/usr/local/bin/codex"}]);
    }
    let expected =
        DynamicMessage::decode(descriptor, encode("ProviderProfile", &expected)?.as_slice())
            .map_err(|_| "Invalid provider profile.")?;
    Ok(message == expected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_upgrade_recognizes_only_the_exact_previous_process_recipe() {
        let current = crate::resolve(
            "codex",
            "subscription",
            "0123456789abcdef0123456789abcdef",
            &[("accountId".into(), "account-example".into())].into(),
        )
        .unwrap()
        .profile;
        assert_eq!(
            current["binaries"],
            serde_json::json!([
                {"path":"/usr/local/bin/codex"}, {"path":"/usr/local/bin/system-agent"}
            ])
        );
        let check = |value: &Value| {
            is_previous_profile(
                &encode("ProviderProfile", value).unwrap(),
                crate::ExecutionScope::Process,
            )
            .unwrap()
        };
        assert!(!check(&current));
        let mut previous = current;
        previous["binaries"] = serde_json::json!([{"path":"/usr/local/bin/codex"}]);
        assert!(check(&previous));
        assert!(validate_profile(&encode("ProviderProfile", &previous).unwrap()).is_err());
        let mut widened = previous.clone();
        widened["binaries"][0]["path"] = serde_json::json!("/**");
        assert!(!check(&widened));
        previous["endpoints"][0]["host"] = serde_json::json!("attacker.example");
        assert!(!check(&previous));
    }

    #[test]
    fn our_git_upgrade_changes_only_the_workload_alias() {
        let connection = "0123456789abcdef0123456789abcdef";
        let public = [(
            "remote".into(),
            "https://git.example.test/team/app.git".into(),
        )]
        .into();
        for scope in [
            crate::ExecutionScope::Process,
            crate::ExecutionScope::Sandbox,
        ] {
            let current = crate::resolve_for_scope("our-git", "token", connection, &public, scope)
                .unwrap()
                .profile;
            let check = |value: &Value| {
                is_previous_profile(&encode("ProviderProfile", value).unwrap(), scope).unwrap()
            };
            assert!(!check(&current));
            let mut previous = current;
            previous["credentials"][0]["envVars"] = serde_json::json!([crate::OUR_GIT_TOKEN_KEY]);
            assert!(check(&previous));
            previous["endpoints"][0]["path"] = serde_json::json!("/**");
            assert!(!check(&previous));
        }
    }
}
