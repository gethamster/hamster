//! A hosted tenant's own Studio host in its Docker-capable (Kata) placements.
//!
//! A hosted Docker sandbox reaches its tenant's Our Git at the tenant Studio's public
//! host. The Kata placement policy every hosted tenant shares cannot name that host,
//! so a tenant's lifecycle owner sends the operator-pinned Kata policy with exactly one
//! more endpoint: its own Studio host on 443, inspected so the host broker supplies the
//! Our Git token. Access accepts that policy only for the tenant whose registered
//! identity issuer is that host, and only when no other live tenant and not the
//! platform itself uses that issuer. Any other difference from the pinned policy is
//! still refused. The Kata driver and node guard check the same host against the
//! operator's grant on the tenant's Kata namespace.
use anyhow::{Context, ensure};
use prost::Message;
use system_sandbox_placement_policy::{NetworkEndpoint, SandboxPolicy};

/// The port of a tenant's own Studio host.
pub(crate) const PORT: u32 = 443;

/// The pinned Kata policy `pinned` with the tenant's own host added: the endpoint the
/// Kata placement form writes for an inspected host (OpenShell REST, read-write,
/// enforced), inserted into the policy's only rule in (host, port) order.
pub(crate) fn with_own_origin(pinned: &[u8], host: &str) -> anyhow::Result<Vec<u8>> {
    let mut policy = SandboxPolicy::decode(pinned).context("pinned policy")?;
    ensure!(
        policy.filesystem.is_none() && policy.landlock.is_none() && policy.process.is_none(),
        "only a Kata placement policy takes the tenant's own host"
    );
    ensure!(
        policy.network_policies.len() == 1,
        "a Kata placement policy has exactly one rule"
    );
    let rule = policy
        .network_policies
        .values_mut()
        .next()
        .context("Kata rule")?;
    ensure!(
        rule.endpoints
            .iter()
            .all(|endpoint| endpoint.host != host && endpoint.ports.is_empty()),
        "the pinned policy already names the tenant's own host"
    );
    let at = rule
        .endpoints
        .iter()
        .position(|endpoint| (endpoint.host.as_str(), endpoint.port) > (host, PORT))
        .unwrap_or(rule.endpoints.len());
    rule.endpoints.insert(
        at,
        NetworkEndpoint {
            host: host.to_owned(),
            port: PORT,
            protocol: "rest".into(),
            enforcement: 1,
            access: 2,
            ..Default::default()
        },
    );
    Ok(policy.canonical())
}

/// The host of `issuer` when it is an exact public HTTPS origin: a lowercase DNS name
/// with at least two labels, on the default port, with no path, user or query.
pub(crate) fn issuer_host(issuer: &str) -> Option<String> {
    let url = url::Url::parse(issuer).ok()?;
    let host = match url.host()? {
        url::Host::Domain(host) => host.to_owned(),
        _ => return None,
    };
    let exact = url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && matches!(url.path(), "" | "/")
        && host.len() <= 253
        && host.split('.').count() >= 2
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        });
    exact.then_some(host)
}

#[cfg(test)]
#[path = "own_origin_tests.rs"]
mod tests;
