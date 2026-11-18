//! Studio starts its edge proxy (nginx) as its own child process, as it starts Our Git,
//! so an installation needs no proxy container beside Studio. `STUDIO_PROXY_PROGRAM`
//! names the program (the image sets it) and `STUDIO_PROXY_LISTEN` the plain listener;
//! without both Studio starts nothing. Studio writes the configuration itself from its
//! environment, so one copy of the rules serves every installation:
//!
//! - The plain listener refuses `/internal` and serves `/sandbox-previews` and `/git/`.
//! - `STUDIO_PROXY_TLS_LISTEN`, `STUDIO_PROXY_TLS_CERT` and `STUDIO_PROXY_TLS_KEY` add the
//!   private TLS listener, which keeps `/internal` open.
//! - `STUDIO_PROXY_IDENTITY_UPSTREAM` sends the sign-in routes to the identity service and
//!   refuses its administration APIs on both listeners.
//! - `STUDIO_SANDBOX_PREVIEW_UPSTREAM` sends `/sandbox-previews` to the preview service.
//!   Without it the route answers 404, as before previews are turned on.
//! - `STUDIO_GIT_AUTH_URL` (Our Git) adds the `/git/` transfer rule.
//!
//! Every other path goes to Studio with the public host from `STUDIO_PUBLIC_ORIGIN`.
use crate::our_git_child::{FIRST_RESTART_DELAY, Group, MAX_RESTART_DELAY, SETTLED};
use anyhow::{Context, bail};
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    process::Stdio,
    time::Instant,
};
use tokio::process::Command;

const LOG_TARGET: &str = "studio::proxy_child";
const RESOLV_CONF: &str = "/etc/resolv.conf";

#[derive(Debug)]
struct Tls {
    listen: SocketAddr,
    cert: String,
    key: String,
}

/// What the configuration needs, each value checked before it is written into it.
#[derive(Debug)]
struct Proxy {
    listen: SocketAddr,
    tls: Option<Tls>,
    /// The public host and port, sent upstream as `Host`.
    host: String,
    /// The public host alone: nginx reads a port in a server name as a suspicious symbol.
    name: String,
    /// What the public sees: `https` behind a hosted ingress, `http` on a local stack.
    scheme: &'static str,
    studio_port: u16,
    identity: Option<String>,
    preview: Option<String>,
    resolver: Option<String>,
    git: bool,
}

/// Write the configuration and start the supervisor when this installation asks
/// Studio to run its proxy. A setting that cannot be used stops Studio's start.
pub fn start(studio: SocketAddr) -> anyhow::Result<Option<tokio::task::JoinHandle<()>>> {
    let get = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
    let Some(program) = get("STUDIO_PROXY_PROGRAM") else {
        return Ok(None);
    };
    let resolver = std::fs::read_to_string(RESOLV_CONF)
        .ok()
        .and_then(|text| nameserver(&text));
    let Some(proxy) = Proxy::from_settings(get, studio.port(), resolver)? else {
        return Ok(None);
    };
    let directory = std::env::temp_dir().join("studio-proxy");
    std::fs::create_dir_all(&directory)
        .with_context(|| format!("create {}", directory.display()))?;
    let config = directory.join("nginx.conf");
    std::fs::write(&config, proxy.render(&directory.display().to_string()))
        .with_context(|| format!("write {}", config.display()))?;
    tracing::info!(target: LOG_TARGET, listen = %proxy.listen, tls = proxy.tls.is_some(), identity = proxy.identity.is_some(), previews = proxy.preview.is_some(), git = proxy.git, "Studio proxy configured");
    Ok(Some(tokio::spawn(supervise(
        program.into(),
        directory,
        config,
    ))))
}

impl Proxy {
    fn from_settings(
        get: impl Fn(&str) -> Option<String>,
        studio_port: u16,
        resolver: Option<String>,
    ) -> anyhow::Result<Option<Self>> {
        let Some(listen) = get("STUDIO_PROXY_LISTEN") else {
            return Ok(None);
        };
        let listen = address("STUDIO_PROXY_LISTEN", &listen)?;
        let tls = match (
            get("STUDIO_PROXY_TLS_LISTEN"),
            get("STUDIO_PROXY_TLS_CERT"),
            get("STUDIO_PROXY_TLS_KEY"),
        ) {
            (None, None, None) => None,
            (Some(listen), Some(cert), Some(key)) => Some(Tls {
                listen: address("STUDIO_PROXY_TLS_LISTEN", &listen)?,
                cert: file("STUDIO_PROXY_TLS_CERT", cert)?,
                key: file("STUDIO_PROXY_TLS_KEY", key)?,
            }),
            _ => bail!(
                "set all of STUDIO_PROXY_TLS_LISTEN, STUDIO_PROXY_TLS_CERT and STUDIO_PROXY_TLS_KEY, or none"
            ),
        };
        let origin = get("STUDIO_PUBLIC_ORIGIN")
            .context("STUDIO_PROXY_LISTEN needs STUDIO_PUBLIC_ORIGIN")?;
        let origin = url::Url::parse(&origin).context("STUDIO_PUBLIC_ORIGIN must be a URL")?;
        let Some(name) = origin.host_str().filter(|host| plain_host(host)) else {
            bail!("STUDIO_PUBLIC_ORIGIN must name a host");
        };
        let name = name.to_owned();
        let host = match origin.port() {
            Some(port) => format!("{name}:{port}"),
            None => name.clone(),
        };
        let scheme = match origin.scheme() {
            "https" => "https",
            "http" => "http",
            _ => bail!("STUDIO_PUBLIC_ORIGIN must be an http or https URL"),
        };
        let identity = get("STUDIO_PROXY_IDENTITY_UPSTREAM")
            .map(|value| upstream("STUDIO_PROXY_IDENTITY_UPSTREAM", &value))
            .transpose()?;
        let preview = get("STUDIO_SANDBOX_PREVIEW_UPSTREAM")
            .map(|value| upstream("STUDIO_SANDBOX_PREVIEW_UPSTREAM", &value))
            .transpose()?;
        if preview.is_some() && resolver.is_none() {
            bail!("STUDIO_SANDBOX_PREVIEW_UPSTREAM needs a nameserver in {RESOLV_CONF}");
        }
        Ok(Some(Self {
            listen,
            tls,
            host,
            name,
            scheme,
            studio_port,
            identity,
            preview,
            resolver,
            git: get("STUDIO_GIT_AUTH_URL").is_some(),
        }))
    }

    /// The whole nginx configuration. `directory` holds its process and temporary files,
    /// so the container's root filesystem can stay read-only.
    fn render(&self, directory: &str) -> String {
        let mut servers = vec![self.server(&format!("listen {};", self.listen), "", true)];
        if let Some(tls) = &self.tls {
            let certificate = format!(
                "ssl_certificate {}; ssl_certificate_key {}; ssl_protocols TLSv1.2 TLSv1.3;",
                tls.cert, tls.key
            );
            servers.push(self.server(&format!("listen {} ssl;", tls.listen), &certificate, false));
        }
        // ponytail: one worker. The sidecar image's `auto` counts the node's cores, not
        // the pod's CPU limit; raise it only if one worker measurably falls short.
        // The log format and keepalive match that image's defaults.
        format!(
            r#"worker_processes 1;
daemon off;
pid {directory}/nginx.pid;
error_log stderr warn;
events {{ worker_connections 1024; }}
http {{
  log_format main '$remote_addr - $remote_user [$time_local] "$request" '
                  '$status $body_bytes_sent "$http_referer" '
                  '"$http_user_agent" "$http_x_forwarded_for"';
  access_log /dev/stdout main;
  keepalive_timeout 65;
  server_tokens off;
  client_body_temp_path {directory}/client;
  proxy_temp_path {directory}/proxy;
  fastcgi_temp_path {directory}/fastcgi;
  uwsgi_temp_path {directory}/uwsgi;
  scgi_temp_path {directory}/scgi;
  map $http_upgrade $connection_upgrade {{ default upgrade; "" close; }}
{}
}}
"#,
            servers.join("\n")
        )
    }

    fn server(&self, listener: &str, tls: &str, public: bool) -> String {
        let host = &self.host;
        let scheme = self.scheme;
        let name = &self.name;
        let studio = format!("http://127.0.0.1:{}", self.studio_port);
        let public_routes = if public {
            self.public_routes(&studio)
        } else {
            String::new()
        };
        let identity = self.identity.as_deref().map_or(String::new(), |upstream| {
            format!(
                r#"
  location = /.well-known/openid-configuration {{
    proxy_pass {upstream};
    proxy_set_header Host {host}; proxy_set_header X-Forwarded-Proto {scheme};
    proxy_set_header x-zitadel-instance-host ""; proxy_set_header x-zitadel-public-host "";
  }}
  location ~ ^/(oauth/v2|oidc/v1|idps)(/|$) {{
    proxy_pass {upstream};
    proxy_set_header Host {host}; proxy_set_header X-Forwarded-Proto {scheme};
    proxy_set_header x-zitadel-instance-host ""; proxy_set_header x-zitadel-public-host "";
  }}
  location ~ ^/(admin/v1|management/v1|system/v1|v2|debug)(/|$) {{ return 404; }}"#
            )
        });
        format!(
            r#"  server {{
  {listener}
  server_name {name};
  {tls}
  client_max_body_size 128m;{public_routes}{identity}
  location / {{
    proxy_pass {studio};
    proxy_http_version 1.1; proxy_set_header Host {host};
    proxy_set_header X-Forwarded-Proto {scheme};
    proxy_read_timeout 3600s; proxy_buffering off;
    proxy_set_header Upgrade $http_upgrade; proxy_set_header Connection $connection_upgrade;
  }}
  }}"#
        )
    }

    /// Routes only the plain listener has: it faces the public ingress.
    fn public_routes(&self, studio: &str) -> String {
        let host = &self.host;
        let scheme = self.scheme;
        // The preview Service exists only where the installation places it, so its
        // name is resolved per request: nginx still starts without it. Only nginx's
        // own 502 for a name that did not resolve leaves no upstream address; that
        // answers 404, as the ingress answers a host it has not published.
        let previews = match (&self.preview, &self.resolver) {
            (Some(upstream), Some(resolver)) => format!(
                r#"
  resolver {resolver} valid=10s ipv6=off;
  resolver_timeout 2s;
  location ^~ /sandbox-previews {{
    set $sandbox_preview {upstream};
    proxy_pass $sandbox_preview;
    proxy_http_version 1.1;
    proxy_set_header Host $http_host;
    proxy_set_header X-Forwarded-Proto {scheme};
    proxy_read_timeout 3600s; proxy_buffering off;
    proxy_set_header Upgrade $http_upgrade; proxy_set_header Connection $connection_upgrade;
    error_page 502 = @sandbox_preview_unavailable;
  }}
  location @sandbox_preview_unavailable {{
    if ($upstream_addr = "") {{ return 404; }}
    return 502;
  }}"#
            ),
            // ponytail: previews are not turned on yet; the route stays so turning
            // them on is one setting.
            _ => "\n  location ^~ /sandbox-previews { return 404; }".to_owned(),
        };
        // Git transfers are large and long. nginx stops sending an upload it buffers
        // once Studio answers, so request buffering stays off.
        let git = if self.git {
            format!(
                r#"
  location /git/ {{
    proxy_pass {studio};
    proxy_http_version 1.1; proxy_set_header Host {host};
    proxy_set_header X-Forwarded-Proto {scheme};
    client_max_body_size 0;
    proxy_request_buffering off; proxy_buffering off;
    proxy_read_timeout 3600s; proxy_send_timeout 3600s;
  }}"#
            )
        } else {
            String::new()
        };
        format!("\n  location ~ ^/internal(?:/|$) {{ return 404; }}{previews}{git}")
    }
}

fn address(name: &str, value: &str) -> anyhow::Result<SocketAddr> {
    value
        .parse()
        .with_context(|| format!("{name} must be an address such as 0.0.0.0:8081"))
}

/// An HTTP origin, written into the configuration as `http://host:port`.
fn upstream(name: &str, value: &str) -> anyhow::Result<String> {
    let url = url::Url::parse(value).with_context(|| format!("{name} must be a URL"))?;
    let host = url.host_str().filter(|host| {
        plain_host(host)
            && url.scheme() == "http"
            && url.username().is_empty()
            && url.password().is_none()
            && matches!(url.path(), "" | "/")
            && url.query().is_none()
            && url.fragment().is_none()
    });
    let Some(host) = host else {
        bail!("{name} must be an HTTP origin such as http://identity:8080");
    };
    Ok(match url.port() {
        Some(port) => format!("http://{host}:{port}"),
        None => format!("http://{host}"),
    })
}

/// A host name or IP address: nothing nginx would read as more than one value.
fn plain_host(host: &str) -> bool {
    !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'))
}

/// A file path, refused when nginx would read it as more than one value.
fn file(name: &str, value: String) -> anyhow::Result<String> {
    if !value.starts_with('/')
        || value
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, ';' | '{' | '}' | '"' | '\'' | '$' | '\\'))
    {
        bail!("{name} must be an absolute file path");
    }
    Ok(value)
}

/// The first nameserver the container uses, in nginx's resolver form.
fn nameserver(resolv_conf: &str) -> Option<String> {
    let address: std::net::IpAddr = resolv_conf
        .lines()
        .find_map(|line| line.trim().strip_prefix("nameserver"))?
        .trim()
        .parse()
        .ok()?;
    Some(match address {
        std::net::IpAddr::V4(v4) => v4.to_string(),
        std::net::IpAddr::V6(v6) => format!("[{v6}]"),
    })
}

async fn supervise(program: PathBuf, directory: PathBuf, config: PathBuf) {
    let mut delay = FIRST_RESTART_DELAY;
    loop {
        let started = Instant::now();
        match command(&program, &directory, &config).spawn() {
            Ok(child) => {
                tracing::info!(target: LOG_TARGET, "Studio proxy started");
                let id = child.id();
                let mut group = Group { child, id };
                let status = group.child.wait().await;
                tracing::warn!(target: LOG_TARGET, ?status, "Studio proxy stopped; Studio restarts it");
                group.stop();
            }
            Err(error) => {
                tracing::error!(target: LOG_TARGET, %error, program = %program.display(), "Studio proxy did not start");
            }
        }
        if started.elapsed() >= SETTLED {
            delay = FIRST_RESTART_DELAY;
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(MAX_RESTART_DELAY);
    }
}

fn command(program: &Path, directory: &Path, config: &Path) -> Command {
    let mut command = Command::new(program);
    // `-e stderr` keeps nginx from opening its built-in log path before it reads the
    // configuration: the root filesystem is read-only.
    command
        .arg("-e")
        .arg("stderr")
        .arg("-p")
        .arg(directory)
        .arg("-c")
        .arg(config)
        .stdin(Stdio::null())
        .process_group(0)
        .kill_on_drop(true);
    command
}

#[cfg(test)]
#[path = "proxy_child_tests.rs"]
mod tests;
