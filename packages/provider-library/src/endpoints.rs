//! Where an endpoint that a member enters may point.
use url::{Host, Url};

/// The name a sandbox uses for the computer that runs the installation. OpenShell pins it
/// to the host gateway address that the sandbox driver gives the sandbox.
pub const HOST_ALIAS: &str = "host.openshell.internal";

/// Which model endpoints an installation accepts. Trusted installation configuration,
/// never a connection form field.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum EndpointReach {
    /// Public HTTPS hostnames only. Hosted installations use this, and it is the default.
    #[default]
    Public,
    /// Also a model server on the installation's own computer (`http://127.0.0.1:11434/v1`,
    /// as Ollama and LM Studio give). Sandboxes reach it through [`HOST_ALIAS`]. Only local
    /// and standalone installations, where that computer is the member's own.
    Host,
}

/// Whether `url` names this computer's loopback interface.
pub(crate) fn loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(name)) => name.trim_end_matches('.').eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// A loopback endpoint as a sandbox reaches it: the same URL on [`HOST_ALIAS`]. A
/// sandbox's own loopback is the sandbox, not the computer that runs the model server.
pub(crate) fn for_sandbox(url: &Url) -> Url {
    let mut sandbox = url.clone();
    if loopback(url) {
        sandbox
            .set_host(Some(HOST_ALIAS))
            .expect("a loopback URL has a host");
    }
    sandbox
}

/// The base URL that a sandboxed agent uses for a connection's `endpoint`, or `None` when
/// the endpoint is not a valid model endpoint for `reach`.
pub fn sandbox_base_url(endpoint: &str, reach: EndpointReach) -> Option<String> {
    let url = crate::profiles::endpoint(endpoint, reach).ok()?;
    Some(
        for_sandbox(&url)
            .to_string()
            .trim_end_matches('/')
            .to_owned(),
    )
}

/// Whether `endpoint` is a model server on the installation's own computer that `reach`
/// accepts. Studio, on that computer, may then read the server's model list itself.
pub fn local_endpoint(endpoint: &str, reach: EndpointReach) -> Option<Url> {
    crate::profiles::endpoint(endpoint, reach)
        .ok()
        .filter(loopback)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_endpoints_become_the_host_alias_only_where_the_host_is_reachable() {
        for endpoint in [
            "http://127.0.0.1:11434/v1",
            "http://localhost:11434/v1/",
            "http://[::1]:11434/v1",
        ] {
            assert_eq!(
                sandbox_base_url(endpoint, EndpointReach::Host).as_deref(),
                Some("http://host.openshell.internal:11434/v1"),
                "{endpoint}"
            );
            assert_eq!(sandbox_base_url(endpoint, EndpointReach::Public), None);
        }
        assert!(local_endpoint("http://127.0.0.1:11434/v1", EndpointReach::Host).is_some());
        assert!(local_endpoint("http://127.0.0.1:11434/v1", EndpointReach::Public).is_none());
        assert!(local_endpoint("https://models.example.com/v1", EndpointReach::Host).is_none());
        assert_eq!(
            sandbox_base_url("https://models.example.com/v1", EndpointReach::Host).as_deref(),
            Some("https://models.example.com/v1")
        );
        for refused in [
            "http://models.example.com/v1",
            "http://user:secret@127.0.0.1:11434/v1",
            "http://127.0.0.1:11434/v1?key=1",
            "http://127.0.0.1:11434/v1#x",
            "http://10.0.0.5:11434/v1",
            "http://host.openshell.internal:11434/v1",
            "ftp://127.0.0.1/v1",
        ] {
            assert_eq!(
                sandbox_base_url(refused, EndpointReach::Host),
                None,
                "{refused}"
            );
        }
    }
}
