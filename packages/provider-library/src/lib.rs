//! The connection recipes shared by Studio and the OpenShell authorization boundary.
mod catalog;
pub mod codex_models;
mod endpoints;
mod execution_scope;
mod our_git;
mod profiles;
mod public_egress;
pub mod wire;
pub use catalog::{Entry, Field, Method, catalog, entry};
pub use endpoints::{EndpointReach, HOST_ALIAS, local_endpoint, sandbox_base_url};
pub use execution_scope::ExecutionScope;
pub use our_git::{OUR_GIT_TOKEN_KEY, our_git_token_alias};
pub use profiles::{
    FIXED_MODEL_HOSTS, POLICY_MODEL_HOSTS, Resolved, built_in_host, conflicting_host, resolve,
    resolve_for_reach, resolve_for_scope,
};
pub use public_egress::is_public_address;
use std::collections::BTreeMap;

pub type Configuration = BTreeMap<String, String>;

pub fn connection_name(id: &str) -> String {
    format!("system-provider-{id}")
}
pub fn profile_name(id: &str) -> String {
    format!("system-profile-{id}")
}
pub fn connection_id(name: &str) -> Option<&str> {
    scoped_id(name, "system-provider-")
}
pub fn profile_id(name: &str) -> Option<&str> {
    scoped_id(name, "system-profile-")
}
fn scoped_id<'a>(name: &'a str, prefix: &str) -> Option<&'a str> {
    name.strip_prefix(prefix).filter(|id| {
        id.len() == 32
            && id
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    const ID: &str = "0123456789abcdef0123456789abcdef";
    #[test]
    fn every_library_recipe_round_trips_and_rejects_wider_profile_permissions() {
        for entry in catalog() {
            for method in entry.methods {
                let public = match entry.id {
                    "gcp" => [("project", "project-example"), ("location", "global")]
                        .into_iter()
                        .map(|(k, v)| (k.into(), v.into()))
                        .collect(),
                    "codex" => [("accountId".into(), "account-example".into())].into(),
                    "azure" => [(
                        "endpoint".into(),
                        "https://example.openai.azure.com/openai/v1".into(),
                    )]
                    .into(),
                    "openai-compatible" => {
                        [("endpoint".into(), "https://models.example.com/v1".into())].into()
                    }
                    "bedrock" => [("region".into(), "us-east-1".into())].into(),
                    _ => Configuration::new(),
                };
                let resolved = resolve(entry.id, method.id, ID, &public).unwrap();
                if entry.id == "codex" {
                    assert_eq!(resolved.credentials, ["SYSTEM_CODEX_ACCESS_TOKEN"]);
                    assert_eq!(
                        resolved.refresh.as_ref().unwrap().credential,
                        "SYSTEM_CODEX_ACCESS_TOKEN"
                    );
                    assert_eq!(
                        resolved.profile["credentials"][0]["envVars"],
                        serde_json::json!(["SYSTEM_CODEX_ACCESS_TOKEN"])
                    );
                }
                let encoded = wire::encode("ProviderProfile", &resolved.profile).unwrap();
                wire::validate_profile(&encoded).unwrap();
                let mut wider = resolved.profile.clone();
                wider["endpoints"][0]["tls"] = serde_json::json!(2);
                assert!(
                    wire::validate_profile(&wire::encode("ProviderProfile", &wider).unwrap())
                        .is_err()
                );
            }
        }
    }
    #[test]
    fn custom_endpoints_are_https_and_do_not_accept_userinfo_or_literal_ips() {
        for endpoint in [
            "http://example.com/v1",
            "https://key@example.com/v1",
            "https://127.0.0.1/v1",
            "https://host.docker.internal/v1",
            "https://HOST.OPENSheLL.INTERNAL./v1",
            "https://host.containers.internal/v1",
            "https://localhost/v1",
            "https://example.com/v1?key=secret",
            "https://example.com/#secret",
        ] {
            assert!(
                resolve(
                    "openai-compatible",
                    "api-key",
                    ID,
                    &[("endpoint".into(), endpoint.into())].into()
                )
                .is_err()
            );
        }
        let profile = resolve(
            "openai-compatible",
            "api-key",
            ID,
            &[(
                "endpoint".into(),
                "https://models.example.com:8443/v1".into(),
            )]
            .into(),
        )
        .unwrap();
        assert_eq!(profile.profile["endpoints"][0]["port"], 8443);
        assert_eq!(
            profile.profile["endpoints"][0]["host"],
            "models.example.com"
        );
    }
    #[test]
    fn scoped_names_cannot_overlap_another_connection() {
        assert_eq!(connection_id(&connection_name(ID)), Some(ID));
        assert_eq!(profile_id(&profile_name(ID)), Some(ID));
        assert_eq!(
            connection_id("system-provider-0123456789ABCDEF0123456789ABCDEF"),
            None
        );
    }

    #[test]
    fn execution_scope_is_bound_to_the_profile_and_provider_configuration() {
        let public = Configuration::new();
        let process = resolve("openrouter", "api-key", ID, &public).unwrap();
        let sandbox = resolve_for_scope(
            "openrouter",
            "api-key",
            ID,
            &public,
            ExecutionScope::Sandbox,
        )
        .unwrap();
        assert_eq!(
            process.profile["binaries"],
            serde_json::json!([{"path":"/usr/local/bin/system-agent"}])
        );
        assert_eq!(
            sandbox.profile["binaries"],
            serde_json::json!([{"path":"/**"}])
        );
        assert!(
            !process
                .config
                .contains_key("SYSTEM_PROVIDER_EXECUTION_SCOPE")
        );
        assert_eq!(sandbox.config["SYSTEM_PROVIDER_EXECUTION_SCOPE"], "sandbox");
        assert_ne!(process.profile, sandbox.profile);
        for (resolved, scope) in [
            (&process, ExecutionScope::Process),
            (&sandbox, ExecutionScope::Sandbox),
        ] {
            let bytes = wire::encode("ProviderProfile", &resolved.profile).unwrap();
            wire::validate_profile_for_scope(&bytes, scope).unwrap();
            let other = if scope == ExecutionScope::Process {
                ExecutionScope::Sandbox
            } else {
                ExecutionScope::Process
            };
            assert!(wire::validate_profile_for_scope(&bytes, other).is_err());
        }
        let mut forged = sandbox.profile;
        forged["annotations"]["system.provider-execution-scope"] = serde_json::json!("process");
        assert!(
            wire::validate_profile(&wire::encode("ProviderProfile", &forged).unwrap()).is_err()
        );
        assert!(
            resolve(
                "openrouter",
                "api-key",
                ID,
                &[("SYSTEM_PROVIDER_EXECUTION_SCOPE".into(), "sandbox".into())].into()
            )
            .is_err()
        );
    }
}
