use std::{env, net::SocketAddr, path::PathBuf};

#[derive(Clone)]
pub struct Config {
    pub federation: crate::auth::federation::FederationConfig,
    pub local_auth: crate::auth::local::LocalAuthConfig,
    pub bind: SocketAddr,
    pub database_url: String,
    pub public_origin: String,
    pub web_dir: PathBuf,
    pub google_client_id: Option<String>,
    pub google_client_secret: Option<String>,
    pub bootstrap_subject: Option<String>,
    pub installation: String,
    pub smoke_token: Option<String>,
    pub local_container: bool,
    pub agent_mcp_url: Option<String>,
    pub agent_oauth_clients: Vec<crate::agent_access::OAuthClient>,
    pub harness_service_secret: Option<String>,
}

impl Config {
    pub fn google_oauth_allowed(&self) -> bool {
        matches!(
            origin_policy_with_container(
                &self.public_origin,
                self.bind,
                self.smoke_token.is_some(),
                self.local_container
            ),
            Ok(OriginPolicy::Https | OriginPolicy::LoopbackHttp)
        )
    }

    pub fn from_env() -> anyhow::Result<Self> {
        let public_origin = studio_core::env::var("STUDIO_PUBLIC_ORIGIN")
            .unwrap_or_else(|_| "https://foundry.horde.sh:17310".into());
        let harness_service_secret = studio_core::env::var("STUDIO_HARNESS_SERVICE_SECRET").ok();
        let config = Self {
            agent_mcp_url: agent_mcp_url(
                studio_core::env::var("STUDIO_AGENT_MCP_URL").ok(),
                &public_origin,
                studio_core::env::var("STUDIO_SYSTEM_AGENT_URL").is_ok(),
            ),
            federation: crate::auth::federation::FederationConfig::from_env()?,
            local_auth: crate::auth::local::LocalAuthConfig::from_env()?,
            bind: studio_core::env::var("STUDIO_BIND")
                .unwrap_or_else(|_| "127.0.0.1:17310".into())
                .parse()?,
            database_url: env::var("DATABASE_URL")?,
            public_origin,
            web_dir: studio_core::env::var_os("STUDIO_WEB_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("web/dist")),
            google_client_id: studio_core::env::var("STUDIO_GOOGLE_CLIENT_ID").ok(),
            google_client_secret: studio_core::env::var("STUDIO_GOOGLE_CLIENT_SECRET").ok(),
            bootstrap_subject: studio_core::env::var("STUDIO_BOOTSTRAP_SUBJECT").ok(),
            installation: studio_core::env::var("STUDIO_INSTALLATION")
                .unwrap_or_else(|_| "foundry".into()),
            smoke_token: studio_core::env::var("STUDIO_SMOKE_TOKEN").ok(),
            local_container: match studio_core::env::var("STUDIO_LOCAL_MODE").as_deref() {
                Err(env::VarError::NotPresent) | Ok("") => false,
                Ok("loopback-compose") => true,
                Err(env::VarError::NotUnicode(_)) | Ok(_) => {
                    anyhow::bail!("unsupported Studio local mode")
                }
            },
            agent_oauth_clients: serde_json::from_str(
                &studio_core::env::var("STUDIO_AGENT_OAUTH_CLIENTS_JSON")
                    .unwrap_or_else(|_| "[]".into()),
            )?,
            harness_service_secret,
        };
        anyhow::ensure!(
            config.smoke_token.is_none()
                || (config.bind.ip().is_loopback()
                    && config.smoke_token.as_ref().is_some_and(|v| v.len() >= 32)),
            "smoke identity is restricted to explicitly configured loopback candidates"
        );
        anyhow::ensure!(
            config.google_client_id.is_some() == config.google_client_secret.is_some(),
            "Google credentials must be configured together"
        );
        anyhow::ensure!(
            config
                .google_client_id
                .as_ref()
                .is_none_or(|v| !v.trim().is_empty())
                && config
                    .google_client_secret
                    .as_ref()
                    .is_none_or(|v| !v.trim().is_empty()),
            "Google credentials must be nonempty"
        );
        anyhow::ensure!(
            config
                .bootstrap_subject
                .as_ref()
                .is_none_or(|v| !v.trim().is_empty() && v.len() <= 255),
            "bootstrap subject must be a nonempty Google subject"
        );
        origin_policy_with_container(
            &config.public_origin,
            config.bind,
            config.smoke_token.is_some(),
            config.local_container,
        )?;
        anyhow::ensure!(
            !config.federation.allow_loopback
                || (config.bind.ip().is_loopback()
                    && crate::auth::federation::config::origin(&config.public_origin, true)
                        .is_ok_and(|url| url.scheme() == "http")),
            "Federation loopback test mode requires a loopback-bound HTTP installation"
        );
        config.local_auth.validate(
            &config.public_origin,
            config.bind,
            config.local_container,
            &config.federation.mode,
        )?;
        crate::agent_access::validate_config(&config)?;
        studio_core::model_access_config::from_env()
            .map_err(|_| anyhow::anyhow!("Invalid hosted model configuration"))?;
        studio_core::model_access_vertex_config::from_env()
            .map_err(|_| anyhow::anyhow!("Invalid native Vertex configuration"))?;
        Ok(config)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum OriginPolicy {
    Https,
    LoopbackHttp,
    SmokeHttp,
}

#[cfg(test)]
fn origin_policy(
    origin: &str,
    bind: SocketAddr,
    smoke_enabled: bool,
) -> anyhow::Result<OriginPolicy> {
    origin_policy_with_container(origin, bind, smoke_enabled, false)
}

fn origin_policy_with_container(
    origin: &str,
    bind: SocketAddr,
    smoke_enabled: bool,
    local_container: bool,
) -> anyhow::Result<OriginPolicy> {
    let url = url::Url::parse(origin)?;
    anyhow::ensure!(
        url.origin().ascii_serialization() == origin,
        "public origin must be canonical"
    );
    if url.scheme() == "https" {
        return Ok(OriginPolicy::Https);
    }
    anyhow::ensure!(
        url.scheme() == "http"
            && (bind.ip().is_loopback() || (local_container && bind.ip().is_unspecified())),
        "public origin requires HTTPS outside a loopback listener"
    );
    let loopback_host = match url.host() {
        Some(url::Host::Domain(host)) => host == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    if loopback_host {
        return Ok(OriginPolicy::LoopbackHttp);
    }
    anyhow::ensure!(
        !local_container
            && smoke_enabled
            && matches!(url.host(), Some(url::Host::Domain(host)) if host.ends_with(".localhost")),
        "HTTP public origin must use localhost or a loopback IP; .localhost requires smoke mode"
    );
    Ok(OriginPolicy::SmokeHttp)
}

/// Studio serves System MCP at `{public_origin}/mcp`, forwarding to the System agent at
/// `STUDIO_SYSTEM_AGENT_URL`. `STUDIO_AGENT_MCP_URL` overrides the advertised URL.
fn agent_mcp_url(
    explicit: Option<String>,
    public_origin: &str,
    system_agent: bool,
) -> Option<String> {
    explicit
        .or_else(|| system_agent.then(|| format!("{}/mcp", public_origin.trim_end_matches('/'))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permits_local_oauth_and_retains_https_for_public_origins() {
        let loopback = "127.0.0.1:17310".parse().unwrap();
        for origin in [
            "http://localhost:17310",
            "http://127.0.0.1:17310",
            "http://127.0.0.2:17310",
            "http://[::1]:17310",
        ] {
            assert_eq!(
                origin_policy(origin, loopback, false).unwrap(),
                OriginPolicy::LoopbackHttp
            );
            assert!(origin_policy(origin, "0.0.0.0:17310".parse().unwrap(), true).is_err());
            assert_eq!(
                origin_policy_with_container(origin, "0.0.0.0:17310".parse().unwrap(), false, true)
                    .unwrap(),
                OriginPolicy::LoopbackHttp
            );
        }
        assert_eq!(
            origin_policy(
                "https://foundry.example",
                "0.0.0.0:17310".parse().unwrap(),
                false
            )
            .unwrap(),
            OriginPolicy::Https
        );
        for origin in [
            "http://foundry.example:17310",
            "http://192.168.1.2:17310",
            "http://[::2]:17310",
            "http://localhost.example:17310",
            "http://localhost:17310/",
            "http://user@localhost:17310",
            "http://127.1:17310",
        ] {
            assert!(origin_policy(origin, loopback, true).is_err(), "{origin}");
            assert!(
                origin_policy_with_container(origin, "0.0.0.0:17310".parse().unwrap(), false, true)
                    .is_err(),
                "{origin}"
            );
        }
    }

    #[test]
    fn localhost_subdomains_remain_smoke_only() {
        let loopback = "[::1]:17310".parse().unwrap();
        assert!(origin_policy("http://foundry.localhost:17310", loopback, false).is_err());
        assert_eq!(
            origin_policy("http://foundry.localhost:17310", loopback, true).unwrap(),
            OriginPolicy::SmokeHttp
        );
        assert!(
            origin_policy(
                "http://foundry.localhost:17310",
                "[::]:17310".parse().unwrap(),
                true
            )
            .is_err()
        );
    }

    #[test]
    fn mcp_url_follows_the_public_origin_when_studio_reaches_the_system_agent() {
        assert_eq!(
            agent_mcp_url(None, "https://acme.tryhamster.dev/", true).as_deref(),
            Some("https://acme.tryhamster.dev/mcp")
        );
        assert_eq!(
            agent_mcp_url(None, "https://acme.tryhamster.dev", false),
            None
        );
        assert_eq!(
            agent_mcp_url(
                Some("http://127.0.0.1:28801/mcp".into()),
                "http://localhost:28800",
                true
            )
            .as_deref(),
            Some("http://127.0.0.1:28801/mcp")
        );
    }
}
