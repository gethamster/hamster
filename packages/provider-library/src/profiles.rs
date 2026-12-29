use crate::{Configuration, EndpointReach, ExecutionScope, entry, profile_name};
use serde_json::{Value, json};

/// Libraries whose model endpoints are fixed hosts, not member configuration.
/// In the process scope their conversation endpoints opt out of OpenShell's
/// reserved-syntax scan, and their stored profiles may be updated in place to the
/// current recipe. The sandbox scope (Kata) recipes are unchanged. A library
/// whose endpoint comes from configuration keeps the scan: an in-place update there
/// could move a stored credential to another host.
pub const FIXED_MODEL_HOSTS: &[&str] = &[
    "openrouter",
    "tuara",
    "openai",
    "anthropic",
    "claude-code",
    "codex",
    "cursor",
];

/// Model hosts that the shipped sandbox policies name themselves, each with the built-in
/// library that connects to it. OpenShell starts no sandbox when two rules for one address
/// disagree about the addresses the host may resolve to. A policy names these hosts without
/// such a list and an entered endpoint always has one, so an OpenAI-compatible connection to
/// one of them stops every new thread, and for the hosts of the team policy Chief as well.
pub const POLICY_MODEL_HOSTS: &[(&str, &str)] = &[
    ("openrouter.ai", "openrouter"),
    ("tuara.com", "tuara"),
    ("aiplatform.googleapis.com", "gcp"),
    ("api.anthropic.com", "anthropic"),
    ("chatgpt.com", "codex"),
    ("api2.cursor.sh", "cursor"),
];

/// The host and the built-in library to connect it with, for an OpenAI-compatible recipe that
/// no sandbox policy can hold ([`POLICY_MODEL_HOSTS`]).
pub fn built_in_host(profile: &Value) -> Option<(&'static str, &'static str)> {
    if profile["annotations"]["system.library"] != "openai-compatible" {
        return None;
    }
    POLICY_MODEL_HOSTS.iter().copied().find(|(host, _)| {
        profile["endpoints"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|endpoint| endpoint["host"] == *host && endpoint["port"] == 443)
    })
}

/// The host for which two recipes have different rules, so that no sandbox can hold both.
pub fn conflicting_host<'a>(left: &'a Value, right: &Value) -> Option<&'a str> {
    let others = right["endpoints"].as_array()?;
    left["endpoints"]
        .as_array()?
        .iter()
        .find(|endpoint| {
            others.iter().any(|other| {
                endpoint["host"] == other["host"]
                    && endpoint["port"] == other["port"]
                    && *endpoint != other
            })
        })
        .and_then(|endpoint| endpoint["host"].as_str())
}

pub struct Resolved {
    pub execution_scope: ExecutionScope,
    /// What the recipe's endpoint was allowed to reach. A check of the stored profile uses
    /// the same rule, never a wider one.
    pub endpoint_reach: EndpointReach,
    pub profile: Value,
    pub config: Configuration,
    pub credentials: Vec<String>,
    pub refresh: Option<Refresh>,
}
pub struct Refresh {
    pub credential: &'static str,
    pub strategy: i32,
    pub material: Vec<&'static str>,
}
fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-:".contains(&b))
}
/// A model endpoint that `reach` accepts: a public HTTPS hostname, or with
/// [`EndpointReach::Host`] also a loopback URL on the installation's own computer.
pub(crate) fn endpoint(value: &str, reach: EndpointReach) -> Result<url::Url, String> {
    let url = url::Url::parse(value).map_err(|_| "Enter an HTTPS endpoint.")?;
    let host = url.host_str().ok_or("Enter an HTTPS endpoint.")?;
    let normalized = host.trim_end_matches('.');
    let plain = url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none();
    if crate::endpoints::loopback(&url) {
        return match reach {
            EndpointReach::Host if plain && matches!(url.scheme(), "http" | "https") => Ok(url),
            EndpointReach::Host => Err(
                "Use a local model URL such as http://127.0.0.1:11434/v1, without credentials, query parameters, or a fragment.".into(),
            ),
            EndpointReach::Public => Err(
                "This installation cannot reach a model server on its own computer. Use an HTTPS hostname without credentials, query parameters, or a fragment.".into(),
            ),
        };
    }
    if url.scheme() != "https"
        || !plain
        || [
            "host.openshell.internal",
            "host.containers.internal",
            "host.docker.internal",
        ]
        .contains(&normalized)
        || !host.contains('.')
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.parse::<std::net::IpAddr>().is_ok()
    {
        return Err(
            "Use an HTTPS hostname without credentials, query parameters, or a fragment.".into(),
        );
    }
    Ok(url)
}
pub fn resolve(
    id: &str,
    method: &str,
    connection: &str,
    public: &Configuration,
) -> Result<Resolved, String> {
    resolve_for_scope(id, method, connection, public, ExecutionScope::Process)
}

pub fn resolve_for_scope(
    id: &str,
    method: &str,
    connection: &str,
    public: &Configuration,
    execution_scope: ExecutionScope,
) -> Result<Resolved, String> {
    resolve_for_reach(
        id,
        method,
        connection,
        public,
        execution_scope,
        EndpointReach::Public,
    )
}

/// [`resolve_for_scope`] on an installation whose endpoints may reach `reach`.
pub fn resolve_for_reach(
    id: &str,
    method: &str,
    connection: &str,
    public: &Configuration,
    execution_scope: ExecutionScope,
    reach: EndpointReach,
) -> Result<Resolved, String> {
    // Source credentials have their own settings and must not appear in the
    // model-provider catalog. They still use the same exact-profile verifier.
    if id == "our-git" {
        return crate::our_git::resolve(method, connection, public, execution_scope);
    }
    let entry = entry(id).ok_or("Unknown provider.")?;
    if !entry.methods.iter().any(|choice| choice.id == method) {
        return Err("Unsupported connection method.".into());
    }
    let allowed: &[&str] = match id {
        "azure" | "openai-compatible" => &["endpoint"],
        "bedrock" => &["region"],
        "gcp" => &["project", "location"],
        "codex" => &["accountId"],
        _ => &[],
    };
    if public.keys().any(|key| !allowed.contains(&key.as_str()))
        || public.values().any(|value| value.len() > 4096)
    {
        return Err("Invalid provider configuration.".into());
    }
    let mut config = Configuration::new();
    let mut binaries = vec!["/usr/local/bin/system-agent"];
    let mut hosts = Vec::new();
    let mut endpoint_port = 443;
    let mut credentials = Vec::new();
    let mut refresh = None;
    // The endpoint is this computer's model server, reached through OpenShell's host alias.
    let mut host_alias = false;
    let mut primary = |key: &'static str, style: &str, header: &str| {
        credentials.push(json!({"name":key,"envVars":[key],"required":true,"authStyle":style,"headerName":header}));
    };
    match id {
        "openrouter" => {
            hosts.push("openrouter.ai".to_owned());
            primary("OPENROUTER_API_KEY", "bearer", "authorization");
            config.insert(
                "OPENROUTER_BASE_URL".into(),
                "https://openrouter.ai/api/v1".into(),
            );
        }
        "tuara" => {
            hosts.push("tuara.com".into());
            primary("TUARA_API_KEY", "bearer", "authorization");
            config.insert(
                "TUARA_BASE_URL".into(),
                "https://tuara.com/router/v1".into(),
            );
        }
        "openai" => {
            hosts.push("api.openai.com".into());
            primary("OPENAI_API_KEY", "bearer", "authorization");
        }
        "anthropic" => {
            hosts.push("api.anthropic.com".into());
            primary("ANTHROPIC_API_KEY", "header", "x-api-key");
        }
        "claude-code" => {
            hosts.push("api.anthropic.com".into());
            binaries = vec!["/usr/local/bin/claude"];
            primary("CLAUDE_CODE_OAUTH_TOKEN", "bearer", "authorization");
        }
        "codex" => {
            hosts.push("chatgpt.com".into());
            binaries = vec!["/usr/local/bin/codex", "/usr/local/bin/system-agent"];
            primary("CODEX_ACCESS_TOKEN", "bearer", "authorization");
            credentials[0]["envVars"] = json!(["SYSTEM_CODEX_ACCESS_TOKEN"]);
            let account = public
                .get("accountId")
                .filter(|value| identifier(value))
                .ok_or("Invalid Codex account.")?;
            config.insert("CODEX_ACCOUNT_ID".into(), account.clone());
            refresh = Some((
                "SYSTEM_CODEX_ACCESS_TOKEN",
                3,
                "https://auth.openai.com/oauth/token",
                vec!["client_id", "refresh_token"],
            ));
        }
        "cursor" => {
            hosts.push("api2.cursor.sh".into());
            // ponytail: the old path stays while thread images built before the move are in use.
            binaries = vec!["/usr/local/lib/cursor-agent/node", "/opt/cursor-agent/node"];
            primary("CURSOR_AUTH_TOKEN", "bearer", "authorization");
            refresh = Some((
                "CURSOR_AUTH_TOKEN",
                7,
                "https://api2.cursor.sh/auth/exchange_user_api_key",
                vec!["api_key"],
            ));
        }
        "azure" | "openai-compatible" => {
            // Only an OpenAI-compatible server may run on the installation's own computer.
            let reach = if id == "azure" {
                EndpointReach::Public
            } else {
                reach
            };
            let entered = endpoint(public.get("endpoint").ok_or("Enter the endpoint.")?, reach)?;
            let local = crate::endpoints::loopback(&entered);
            let url = crate::endpoints::for_sandbox(&entered);
            let host = url.host_str().ok_or("Invalid endpoint.")?;
            endpoint_port = u32::from(
                url.port_or_known_default()
                    .ok_or("Invalid endpoint port.")?,
            );
            if id == "azure"
                && !(host.ends_with(".openai.azure.com")
                    || host.ends_with(".services.ai.azure.com")
                    || host.ends_with(".cognitiveservices.azure.com"))
            {
                return Err("Use your Azure AI Foundry resource endpoint.".into());
            }
            hosts.push(host.into());
            host_alias = local;
            let key = if id == "azure" {
                "AZURE_API_KEY"
            } else {
                "OPENAI_API_KEY"
            };
            primary(
                key,
                if id == "azure" { "header" } else { "bearer" },
                if id == "azure" {
                    "api-key"
                } else {
                    "authorization"
                },
            );
            config.insert(
                if id == "azure" {
                    "AZURE_OPENAI_ENDPOINT"
                } else {
                    "OPENAI_BASE_URL"
                }
                .into(),
                url.to_string().trim_end_matches('/').into(),
            );
        }
        "bedrock" => {
            let region = public
                .get("region")
                .filter(|value| identifier(value) && value.contains('-'))
                .ok_or("Enter an AWS region.")?;
            hosts.push(format!("bedrock-runtime.{region}.amazonaws.com"));
            config.insert("AWS_REGION".into(), region.clone());
            if method == "api-key" {
                primary("AWS_BEARER_TOKEN_BEDROCK", "bearer", "authorization");
            } else {
                for (key, required) in [
                    ("AWS_ACCESS_KEY_ID", true),
                    ("AWS_SECRET_ACCESS_KEY", true),
                    ("AWS_SESSION_TOKEN", false),
                ] {
                    credentials.push(json!({"name":key,"envVars":[key],"required":required}));
                }
            }
        }
        "gcp" => {
            let project = public
                .get("project")
                .filter(|value| identifier(value))
                .ok_or("Enter a Google Cloud project.")?;
            let location = public
                .get("location")
                .filter(|value| identifier(value))
                .ok_or("Enter a location.")?;
            hosts.push("aiplatform.googleapis.com".into());
            if location != "global" {
                hosts.push(format!("{location}-aiplatform.googleapis.com"));
            }
            for key in ["VERTEX_AI_PROJECT_ID", "GOOGLE_CLOUD_PROJECT"] {
                config.insert(key.into(), project.clone());
            }
            config.insert("VERTEX_AI_LOCATION".into(), location.clone());
            primary("GOOGLE_OAUTH_ACCESS_TOKEN", "bearer", "authorization");
            refresh = Some(if method == "adc" {
                (
                    "GOOGLE_OAUTH_ACCESS_TOKEN",
                    3,
                    "https://oauth2.googleapis.com/token",
                    vec!["client_id", "client_secret", "refresh_token"],
                )
            } else {
                (
                    "GOOGLE_OAUTH_ACCESS_TOKEN",
                    5,
                    "https://oauth2.googleapis.com/token",
                    vec!["client_email", "private_key"],
                )
            });
        }
        _ => return Err("Unknown provider.".into()),
    }
    let refresh = refresh.map(|(credential, strategy, url, material)| {
        let scopes=if id=="gcp" {vec!["https://www.googleapis.com/auth/cloud-platform"]} else {Vec::new()};
        let spec=json!({"strategy":strategy,"tokenUrl":url,"scopes":scopes,"refreshBefore":"300s","maxLifetime":"3600s","material":material.iter().map(|name|json!({"name":name,"required":true,"secret":true})).collect::<Vec<_>>()});
        credentials[0]["refresh"]=spec;
        Refresh { credential, strategy, material }
    });
    let keys = credentials
        .iter()
        .flat_map(|value| value["envVars"].as_array().into_iter().flatten())
        .filter_map(|value| value.as_str().map(str::to_owned))
        .collect();
    let endpoints=hosts.into_iter().map(|host| {
        let mut value=json!({"host":host,"port":endpoint_port,"protocol":"rest","access":2,"enforcement":1});
        // OpenShell pins the host alias to the sandbox's host gateway; allowed IPs do not apply to it.
        if matches!(id, "openai-compatible" | "azure") && !host_alias { value["allowedIps"] = json!(crate::public_egress::CIDRS); }
        if id=="bedrock" && method=="aws-credentials" {
            value["credentialSigning"]=json!("sigv4:body"); value["signingService"]=json!("bedrock"); value["signingRegion"]=json!(public["region"]);
        }
        // A model conversation is free text that can hold OpenShell's reserved
        // reference syntax, for example after an agent reads source that names it.
        // OpenShell then refuses the request body, or closes the websocket (1008),
        // unless the endpoint opts out of that scan. The credential stays a header
        // that the gateway injects; nothing in a body is ever resolved.
        // Only the process scope opts out: the sandbox scope is the Kata runtime,
        // whose driver refuses an inspected endpoint that carries this field.
        if FIXED_MODEL_HOSTS.contains(&id) && execution_scope == ExecutionScope::Process {
            value["allowUninspectedCredentials"] = json!(true);
        }
        value
    }).collect::<Vec<_>>();
    if execution_scope == ExecutionScope::Sandbox {
        binaries = vec!["/**"];
    }
    let mut profile = json!({"id":profile_name(connection),"displayName":entry.name,"category":1,"inferenceCapable":true,"credentials":credentials,"endpoints":endpoints,"binaries":binaries.into_iter().map(|path|json!({"path":path})).collect::<Vec<_>>(),"annotations":{"system.library":id,"system.method":method,"system.config":serde_json::to_string(public).map_err(|_|"Invalid configuration.")?}});
    // Process is the original exact recipe. Only the broader VM enforcement
    // scope changes its canonical bytes; existing process providers can rotate.
    if execution_scope == ExecutionScope::Sandbox {
        profile["annotations"]["system.provider-execution-scope"] = json!("sandbox");
        config.insert("SYSTEM_PROVIDER_EXECUTION_SCOPE".into(), "sandbox".into());
    }
    config.insert("SYSTEM_PROVIDER_LIBRARY".into(), id.into());
    config.insert("SYSTEM_PROVIDER_METHOD".into(), method.into());
    config.insert(
        "SYSTEM_PROVIDER_CONFIGURATION".into(),
        serde_json::to_string(public).map_err(|_| "Invalid configuration.")?,
    );
    Ok(Resolved {
        execution_scope,
        endpoint_reach: reach,
        profile,
        config,
        credentials: keys,
        refresh,
    })
}

#[cfg(test)]
#[path = "profiles_tests.rs"]
mod tests;
