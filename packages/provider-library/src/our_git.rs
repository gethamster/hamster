//! A repository-scoped Git credential; never an account-wide network grant.
use crate::{
    Configuration, EndpointReach, ExecutionScope, Resolved, connection_id, connection_name,
    profile_name,
};
use serde_json::json;
use std::{collections::BTreeSet, net::IpAddr};

pub const OUR_GIT_TOKEN_KEY: &str = "OUR_GIT_TOKEN";

/// The variable that holds the credential of repository `repository` in a sandbox.
pub fn our_git_token_alias(repository: &str) -> String {
    format!("{OUR_GIT_TOKEN_KEY}_{repository}")
}

fn is_id(value: &str) -> bool {
    connection_id(&connection_name(value)) == Some(value)
}

pub(super) fn resolve(
    method: &str,
    connection: &str,
    public: &Configuration,
    execution_scope: ExecutionScope,
) -> Result<Resolved, String> {
    if method != "token"
        || !is_id(connection)
        || public
            .keys()
            .any(|key| !["remote", "allowedIps", "repository"].contains(&key.as_str()))
        || public.values().any(|value| value.len() > 4096)
    {
        return Err("Invalid Our Git credential configuration.".into());
    }
    // A repository's own connection has the repository's id. Another connection to it names
    // the repository, so a sandbox finds either credential in the same variable.
    let repository = public.get("repository").map_or(connection, String::as_str);
    if !is_id(repository) {
        return Err("Invalid Our Git repository id.".into());
    }
    let alias = our_git_token_alias(repository);
    let remote = url::Url::parse(
        public
            .get("remote")
            .ok_or("Select an Our Git repository.")?,
    )
    .map_err(|_| "Invalid Our Git repository URL.")?;
    let parts: Vec<_> = remote.path().trim_start_matches('/').split('/').collect();
    if !matches!(remote.scheme(), "http" | "https")
        || remote.host_str().is_none()
        || remote.path().starts_with("//")
        || !remote.username().is_empty()
        || remote.password().is_some()
        || remote.query().is_some()
        || remote.fragment().is_some()
        || parts.len() < 2
        || !parts.last().is_some_and(|part| part.ends_with(".git"))
        || parts.iter().any(|part| {
            part.is_empty()
                || [".", "..", ".git"].contains(part)
                || !part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
    {
        return Err(
            "Use an exact owner/repository.git URL without credentials or query parameters.".into(),
        );
    }
    let addresses: Vec<IpAddr> =
        serde_json::from_str(public.get("allowedIps").map(String::as_str).unwrap_or("[]"))
            .map_err(|_| "Our Git allowed addresses must be a JSON list of exact IP addresses.")?;
    if addresses.len() > 16
        || addresses.iter().any(|ip| match ip {
            IpAddr::V4(ip) => {
                ip.is_loopback()
                    || ip.is_link_local()
                    || ip.is_unspecified()
                    || ip.is_multicast()
                    || ip.is_broadcast()
            }
            IpAddr::V6(ip) => {
                ip.is_loopback()
                    || ip.to_ipv4_mapped().is_some()
                    || ip.is_unicast_link_local()
                    || ip.is_unspecified()
                    || ip.is_multicast()
            }
        })
    {
        return Err("Our Git cannot use loopback, link-local, or wildcard addresses.".into());
    }
    if remote.scheme() == "http"
        && (addresses.is_empty()
            || addresses.iter().any(|ip| match ip {
                IpAddr::V4(ip) => !ip.is_private(),
                IpAddr::V6(ip) => !ip.is_unique_local(),
            }))
    {
        return Err(
            "Unencrypted Our Git transport requires explicit private service addresses.".into(),
        );
    }
    let (host, address) = match remote.host() {
        Some(url::Host::Domain(host)) => (host.to_owned(), None),
        Some(url::Host::Ipv4(ip)) => (ip.to_string(), Some(IpAddr::V4(ip))),
        Some(url::Host::Ipv6(ip)) => (ip.to_string(), Some(IpAddr::V6(ip))),
        None => return Err("Our Git needs a host.".into()),
    };
    if address.is_some_and(|address| !addresses.contains(&address)) {
        return Err("An IP-literal Our Git URL requires that exact allowed address.".into());
    }
    let base = remote.path();
    let rules = [
        ("GET", "info/refs"),
        ("HEAD", "info/refs"),
        ("POST", "git-upload-pack"),
        ("POST", "git-receive-pack"),
    ]
    .into_iter()
    .map(|(method, suffix)| json!({"allow":{"method":method,"path":format!("{base}/{suffix}")}}))
    .collect::<Vec<_>>();
    let addresses: Vec<String> = addresses
        .into_iter()
        .map(|ip| ip.to_string())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let binaries = if execution_scope == ExecutionScope::Sandbox {
        vec!["/**"]
    } else {
        vec!["/usr/bin/git", "/usr/local/bin/git"]
    };
    let encoded = serde_json::to_string(public).map_err(|_| "Invalid Our Git configuration.")?;
    let mut profile = json!({"id":profile_name(connection),"displayName":"Our Git","category":4,"inferenceCapable":false,
        "credentials":[{"name":OUR_GIT_TOKEN_KEY,"envVars":[alias,OUR_GIT_TOKEN_KEY],"required":true,"authStyle":"bearer","headerName":"authorization"}],
        "endpoints":[{"host":host,"port":remote.port_or_known_default(),"protocol":"rest","enforcement":1,"path":format!("{base}/**"),"rules":rules,"allowedIps":addresses}],
        "binaries":binaries.into_iter().map(|path|json!({"path":path})).collect::<Vec<_>>(),
        "annotations":{"system.library":"our-git","system.method":"token","system.config":encoded}});
    let mut config = Configuration::from([
        ("SYSTEM_PROVIDER_LIBRARY".into(), "our-git".into()),
        ("SYSTEM_PROVIDER_METHOD".into(), "token".into()),
        ("SYSTEM_PROVIDER_CONFIGURATION".into(), encoded),
        ("OUR_GIT_REMOTE".into(), remote.to_string()),
    ]);
    if execution_scope == ExecutionScope::Sandbox {
        profile["annotations"]["system.provider-execution-scope"] = json!("sandbox");
        config.insert("SYSTEM_PROVIDER_EXECUTION_SCOPE".into(), "sandbox".into());
    }
    Ok(Resolved {
        execution_scope,
        endpoint_reach: EndpointReach::Public,
        profile,
        config,
        credentials: vec![alias],
        refresh: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    const ID: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn one_repository_has_exact_transport_rules_and_no_management_access() {
        let public = Configuration::from([(
            "remote".into(),
            "https://git.example.test/team/app.git".into(),
        )]);
        for scope in [ExecutionScope::Process, ExecutionScope::Sandbox] {
            let resolved =
                crate::resolve_for_scope("our-git", "token", ID, &public, scope).unwrap();
            assert_eq!(resolved.credentials, [our_git_token_alias(ID)]);
            assert_eq!(
                resolved.profile["credentials"][0]["envVars"],
                json!([our_git_token_alias(ID), OUR_GIT_TOKEN_KEY])
            );
            assert_eq!(resolved.profile["inferenceCapable"], false);
            let endpoint = &resolved.profile["endpoints"][0];
            assert_eq!(endpoint["host"], "git.example.test");
            assert_eq!(endpoint["path"], "/team/app.git/**");
            assert_eq!(
                endpoint["rules"],
                json!([
                    {"allow":{"method":"GET","path":"/team/app.git/info/refs"}},
                    {"allow":{"method":"HEAD","path":"/team/app.git/info/refs"}},
                    {"allow":{"method":"POST","path":"/team/app.git/git-upload-pack"}},
                    {"allow":{"method":"POST","path":"/team/app.git/git-receive-pack"}}
                ])
            );
            let bytes = crate::wire::encode("ProviderProfile", &resolved.profile).unwrap();
            crate::wire::validate_profile_for_scope(&bytes, scope).unwrap();
            let mut wider = resolved.profile;
            wider["endpoints"][0]["rules"][0]["allow"]["path"] = json!("/**");
            assert!(
                crate::wire::validate_profile_for_scope(
                    &crate::wire::encode("ProviderProfile", &wider).unwrap(),
                    scope
                )
                .is_err()
            );
        }
        assert!(crate::catalog().iter().all(|entry| entry.id != "our-git"));
        let public = Configuration::from([
            ("remote".into(), "https://[fd00::1]/team/app.git".into()),
            ("allowedIps".into(), "[\"fd00::1\"]".into()),
        ]);
        assert_eq!(
            resolve("token", ID, &public, ExecutionScope::Process)
                .unwrap()
                .profile["endpoints"][0]["host"],
            "fd00::1"
        );
        assert!(
            resolve(
                "token",
                ID,
                &Configuration::from([("remote".into(), "https://[fd00::1]/team/app.git".into())]),
                ExecutionScope::Process
            )
            .is_err()
        );
    }

    #[test]
    fn a_connection_can_name_the_repository_whose_variable_it_fills() {
        const REPOSITORY: &str = "fedcba9876543210fedcba9876543210";
        let own = Configuration::from([(
            "remote".into(),
            "https://git.example.test/team/app.git".into(),
        )]);
        let mut named = own.clone();
        named.insert("repository".into(), REPOSITORY.into());
        for scope in [ExecutionScope::Process, ExecutionScope::Sandbox] {
            let resolved = crate::resolve_for_scope("our-git", "token", ID, &named, scope).unwrap();
            assert_eq!(resolved.credentials, [our_git_token_alias(REPOSITORY)]);
            assert_eq!(
                resolved.profile["credentials"][0]["envVars"],
                json!([our_git_token_alias(REPOSITORY), OUR_GIT_TOKEN_KEY])
            );
            // The connection keeps its own profile, with the same access as any other.
            let other = crate::resolve_for_scope("our-git", "token", ID, &own, scope).unwrap();
            for part in ["id", "endpoints", "binaries", "inferenceCapable"] {
                assert_eq!(resolved.profile[part], other.profile[part], "{part}");
            }
            crate::wire::validate_profile_for_scope(
                &crate::wire::encode("ProviderProfile", &resolved.profile).unwrap(),
                scope,
            )
            .unwrap();
        }
        for repository in ["", "app", &REPOSITORY[1..], &REPOSITORY.to_uppercase()] {
            named.insert("repository".into(), repository.into());
            assert!(
                resolve("token", ID, &named, ExecutionScope::Process).is_err(),
                "{repository}"
            );
        }
    }

    #[test]
    fn private_services_require_explicit_addresses_and_cannot_target_host_metadata() {
        let mut public = Configuration::from([
            ("remote".into(), "http://git.internal/team/app.git".into()),
            ("allowedIps".into(), "[\"10.20.30.40\"]".into()),
        ]);
        assert!(resolve("token", ID, &public, ExecutionScope::Process).is_ok());
        for ips in [
            "[]",
            "[\"0.0.0.0\"]",
            "[\"127.0.0.1\"]",
            "[\"169.254.169.254\"]",
            "[\"1.1.1.1\"]",
            "[\"::ffff:127.0.0.1\"]",
        ] {
            public.insert("allowedIps".into(), ips.into());
            assert!(
                resolve("token", ID, &public, ExecutionScope::Process).is_err(),
                "{ips}"
            );
        }
        public.insert(
            "remote".into(),
            "https://git.example.test/team/app.git".into(),
        );
        public.insert("allowedIps".into(), "[\"::ffff:127.0.0.1\"]".into());
        assert!(resolve("token", ID, &public, ExecutionScope::Process).is_err());
        for remote in [
            "https://key@git.example.test/team/app.git",
            "https://git.example.test/team/app.git?token=x",
            "https://git.example.test/team/app.git#x",
            "https://git.example.test/team/%2fapp.git",
            "https://git.example.test/team/app.git/extra",
            "https://git.example.test//team/app.git",
            "https://git.example.test/team/.git",
        ] {
            let public = Configuration::from([("remote".into(), remote.into())]);
            assert!(
                resolve("token", ID, &public, ExecutionScope::Process).is_err(),
                "{remote}"
            );
        }
    }
}
