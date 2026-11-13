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
    ) {
        (Some("our-git"), Some("token")) => ("our-git", "token"),
        (Some(library), Some(method)) if crate::FIXED_MODEL_HOSTS.contains(&library) => {
            (library, method)
        }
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
    let current = crate::resolve_for_scope(library, method, id, &public, execution_scope)?.profile;
    for previous in previous_recipes(library, current, execution_scope) {
        let previous = DynamicMessage::decode(
            descriptor.clone(),
            encode("ProviderProfile", &previous)?.as_slice(),
        )
        .map_err(|_| "Invalid provider profile.")?;
        if message == previous {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Every recipe this library published before the current one, newest first.
fn previous_recipes(
    library: &str,
    mut recipe: Value,
    execution_scope: crate::ExecutionScope,
) -> Vec<Value> {
    if library == "our-git" {
        recipe["credentials"][0]["envVars"] = serde_json::json!([crate::OUR_GIT_TOKEN_KEY]);
        return vec![recipe];
    }
    // A model library changed only in the process scope: its endpoint did not opt
    // out of the reserved-syntax scan. A sandbox-scoped recipe has no earlier form.
    if execution_scope != crate::ExecutionScope::Process {
        return Vec::new();
    }
    let current = recipe.clone();
    if let Some(endpoints) = recipe["endpoints"].as_array_mut() {
        for endpoint in endpoints {
            if let Some(endpoint) = endpoint.as_object_mut() {
                endpoint.remove("allowUninspectedCredentials");
            }
        }
    }
    let mut recipes = vec![recipe.clone()];
    // Before that, the Codex recipe named only the Codex binary.
    if library == "codex" {
        recipe["binaries"] = serde_json::json!([{"path":"/usr/local/bin/codex"}]);
        recipes.push(recipe);
    } else if library == "cursor" {
        // Until the thread image moved the Cursor CLI under /usr, both recipes named
        // its node under /opt, which the thread's Landlock read list never covered.
        let opt = serde_json::json!([{"path":"/opt/cursor-agent/node"}]);
        for mut previous in [current, recipe] {
            previous["binaries"] = opt.clone();
            recipes.push(previous);
        }
    }
    recipes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_upgrade_recognizes_only_the_exact_previous_recipes() {
        let resolve = |scope| {
            crate::resolve_for_scope(
                "codex",
                "subscription",
                "0123456789abcdef0123456789abcdef",
                &[("accountId".into(), "account-example".into())].into(),
                scope,
            )
            .unwrap()
            .profile
        };
        let check = |value: &Value, scope| {
            is_previous_profile(&encode("ProviderProfile", value).unwrap(), scope).unwrap()
        };
        let process = crate::ExecutionScope::Process;
        let current = resolve(process);
        assert_eq!(
            current["binaries"],
            serde_json::json!([
                {"path":"/usr/local/bin/codex"}, {"path":"/usr/local/bin/system-agent"}
            ])
        );
        // The Responses websocket carries conversation text: see `profiles.rs`.
        assert_eq!(current["endpoints"][0]["allowUninspectedCredentials"], true);
        assert!(!check(&current, process));

        // The recipe before the websocket fix scanned messages for reserved syntax.
        let mut scanned = current.clone();
        scanned["endpoints"][0]
            .as_object_mut()
            .unwrap()
            .remove("allowUninspectedCredentials");
        assert!(check(&scanned, process));
        assert!(validate_profile(&encode("ProviderProfile", &scanned).unwrap()).is_err());

        // The first recipe also named only the Codex binary.
        let mut first = scanned.clone();
        first["binaries"] = serde_json::json!([{"path":"/usr/local/bin/codex"}]);
        assert!(check(&first, process));
        // That binary list never existed together with the opt-out.
        let mut mixed = current.clone();
        mixed["binaries"] = serde_json::json!([{"path":"/usr/local/bin/codex"}]);
        assert!(!check(&mixed, process));

        let mut widened = first.clone();
        widened["binaries"][0]["path"] = serde_json::json!("/**");
        assert!(!check(&widened, process));
        first["endpoints"][0]["host"] = serde_json::json!("attacker.example");
        assert!(!check(&first, process));

        // A sandbox-scoped recipe is the Kata runtime's: it keeps the scan and has
        // no earlier form.
        let sandbox = crate::ExecutionScope::Sandbox;
        let current = resolve(sandbox);
        assert!(
            current["endpoints"][0]
                .get("allowUninspectedCredentials")
                .is_none()
        );
        assert!(!check(&current, sandbox));
        assert!(
            validate_profile_for_scope(&encode("ProviderProfile", &current).unwrap(), sandbox)
                .is_ok()
        );
        assert!(!check(&current, process));
    }

    #[test]
    fn cursor_upgrade_moves_a_stored_recipe_off_the_unreadable_opt_binary() {
        let process = crate::ExecutionScope::Process;
        let current = crate::resolve_for_scope(
            "cursor",
            "subscription",
            "0123456789abcdef0123456789abcdef",
            &Default::default(),
            process,
        )
        .unwrap()
        .profile;
        let check = |value: &Value| {
            is_previous_profile(&encode("ProviderProfile", value).unwrap(), process).unwrap()
        };
        assert_eq!(
            current["binaries"],
            serde_json::json!([{"path":"/usr/local/toolchains/cursor-agent/node"}])
        );
        assert!(!check(&current));
        let mut stored = current.clone();
        stored["binaries"] = serde_json::json!([{"path":"/opt/cursor-agent/node"}]);
        assert!(check(&stored));
        assert!(validate_profile(&encode("ProviderProfile", &stored).unwrap()).is_err());
        let mut scanned = stored.clone();
        for endpoint in scanned["endpoints"].as_array_mut().unwrap() {
            endpoint
                .as_object_mut()
                .unwrap()
                .remove("allowUninspectedCredentials");
        }
        assert!(check(&scanned));
        let mut widened = stored;
        widened["binaries"] = serde_json::json!([{"path":"/opt/**"}]);
        assert!(!check(&widened));
    }

    #[test]
    fn every_fixed_host_model_recipe_has_one_scanned_previous_form() {
        for library in crate::FIXED_MODEL_HOSTS {
            let entry = crate::entry(library).unwrap();
            let public: crate::Configuration = if *library == "codex" {
                [("accountId".into(), "account-example".into())].into()
            } else {
                Default::default()
            };
            for method in entry.methods {
                let resolve = |scope| {
                    crate::resolve_for_scope(
                        library,
                        method.id,
                        "0123456789abcdef0123456789abcdef",
                        &public,
                        scope,
                    )
                    .unwrap()
                    .profile
                };
                let check = |value: &Value, scope| {
                    is_previous_profile(&encode("ProviderProfile", value).unwrap(), scope).unwrap()
                };
                let process = crate::ExecutionScope::Process;
                let current = resolve(process);
                assert!(!check(&current, process), "{library}");
                let mut scanned = current;
                for endpoint in scanned["endpoints"].as_array_mut().unwrap() {
                    assert_eq!(endpoint["allowUninspectedCredentials"], true, "{library}");
                    endpoint
                        .as_object_mut()
                        .unwrap()
                        .remove("allowUninspectedCredentials");
                }
                assert!(check(&scanned, process), "{library}");
                scanned["endpoints"][0]["host"] = serde_json::json!("attacker.example");
                assert!(!check(&scanned, process), "{library}");
                // The Kata runtime refuses the opt-out, so its recipes keep the scan.
                let sandbox = crate::ExecutionScope::Sandbox;
                let kata = resolve(sandbox);
                for endpoint in kata["endpoints"].as_array().unwrap() {
                    assert!(
                        endpoint.get("allowUninspectedCredentials").is_none(),
                        "{library}"
                    );
                }
                assert!(!check(&kata, sandbox), "{library}");
            }
        }
        // A configured endpoint keeps the scan and has no in-place update.
        for (library, method, public) in [
            (
                "openai-compatible",
                "api-key",
                [("endpoint", "https://models.example.com/v1")],
            ),
            ("bedrock", "api-key", [("region", "us-east-1")]),
        ] {
            let public = public.map(|(k, v)| (k.to_owned(), v.to_owned())).into();
            let profile =
                crate::resolve(library, method, "0123456789abcdef0123456789abcdef", &public)
                    .unwrap()
                    .profile;
            assert!(
                profile["endpoints"][0]
                    .get("allowUninspectedCredentials")
                    .is_none()
            );
            assert!(
                !is_previous_profile(
                    &encode("ProviderProfile", &profile).unwrap(),
                    crate::ExecutionScope::Process
                )
                .unwrap()
            );
        }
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
