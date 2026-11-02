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
