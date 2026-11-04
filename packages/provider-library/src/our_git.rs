//! A repository-scoped Git credential; never an account-wide network grant.
use crate::{
    Configuration, ExecutionScope, Resolved, connection_id, connection_name, profile_name,
};
use serde_json::json;
use std::{collections::BTreeSet, net::IpAddr};

pub(super) fn resolve(
    method: &str,
    connection: &str,
    public: &Configuration,
    execution_scope: ExecutionScope,
) -> Result<Resolved, String> {
    if method != "token"
        || connection_id(&connection_name(connection)) != Some(connection)
        || public
            .keys()
            .any(|key| !["remote", "allowedIps"].contains(&key.as_str()))
        || public.values().any(|value| value.len() > 4096)
    {
        return Err("Invalid Our Git credential configuration.".into());
    }
    let remote = url::Url::parse(
        public
            .get("remote")
            .ok_or("Select an Our Git repository.")?,
    )
    .map_err(|_| "Invalid Our Git repository URL.")?;
    let parts: Vec<_> = remote.path().trim_start_matches('/').split('/').collect();
    if !matches!(remote.scheme(), "http" | "https")
        || remote.host_str().is_none()
        || !remote.username().is_empty()
        || remote.password().is_some()
        || remote.query().is_some()
        || remote.fragment().is_some()
        || parts.len() != 2
        || !parts[1].ends_with(".git")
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
    if let Ok(address) = remote.host_str().unwrap_or_default().parse::<IpAddr>()
        && !addresses.contains(&address)
    {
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
        "credentials":[{"name":"OUR_GIT_TOKEN","envVars":["OUR_GIT_TOKEN"],"required":true,"authStyle":"bearer","headerName":"authorization"}],
        "endpoints":[{"host":remote.host_str(),"port":remote.port_or_known_default(),"protocol":"rest","enforcement":1,"path":format!("{base}/**"),"rules":rules,"allowedIps":addresses}],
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
        profile,
        config,
        credentials: vec!["OUR_GIT_TOKEN".into()],
        refresh: None,
    })
}
