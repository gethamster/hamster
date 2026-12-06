use super::*;
use std::collections::HashMap;

fn proxy(settings: &[(&str, &str)]) -> anyhow::Result<Option<Proxy>> {
    let settings: HashMap<String, String> = settings
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
    Proxy::from_settings(
        |name| settings.get(name).cloned(),
        8080,
        Some("10.0.0.10".into()),
    )
}

const FULL: &[(&str, &str)] = &[
    ("STUDIO_PROXY_LISTEN", "0.0.0.0:8081"),
    ("STUDIO_PROXY_TLS_LISTEN", "0.0.0.0:8443"),
    ("STUDIO_PROXY_TLS_CERT", "/etc/studio-tls/tls.crt"),
    ("STUDIO_PROXY_TLS_KEY", "/etc/studio-tls/tls.key"),
    ("STUDIO_PUBLIC_ORIGIN", "https://team.example.dev"),
    (
        "STUDIO_PROXY_IDENTITY_UPSTREAM",
        "http://tenant-identity.team-a.svc.cluster.local:8080",
    ),
    (
        "STUDIO_SANDBOX_PREVIEW_UPSTREAM",
        "http://sandbox-preview.team-a.svc.cluster.local:8082",
    ),
    ("STUDIO_GIT_AUTH_URL", "http://127.0.0.1:17460/_auth/me"),
];

/// The plain server block and the TLS server block, in that order.
fn servers(config: &str) -> (&str, &str) {
    let tls = config
        .find("listen 0.0.0.0:8443 ssl;")
        .expect("TLS listener");
    config.split_at(tls)
}

#[test]
fn without_a_listener_studio_runs_no_proxy() {
    assert!(
        proxy(&[("STUDIO_PUBLIC_ORIGIN", "https://team.example.dev")])
            .unwrap()
            .is_none()
    );
}

#[test]
fn the_plain_listener_faces_the_public_and_the_tls_listener_stays_private() {
    let config = proxy(FULL)
        .unwrap()
        .unwrap()
        .render("/tmp/studio-proxy", SECRET);
    let (plain, tls) = servers(&config);
    for rule in [
        "location ~ ^/internal(?:/|$) { return 404; }",
        "set $sandbox_preview http://sandbox-preview.team-a.svc.cluster.local:8082;",
        "resolver 10.0.0.10 valid=10s ipv6=off;",
        "client_max_body_size 0;",
        "location ^~ /m/ {",
    ] {
        assert!(plain.contains(rule), "plain listener has {rule}");
        assert!(!tls.contains(rule), "TLS listener lacks {rule}");
    }
    assert!(tls.contains("ssl_certificate /etc/studio-tls/tls.crt;"));
    for server in [plain, tls] {
        assert!(server.contains("server_name team.example.dev;"));
        assert!(
            server.contains("proxy_pass http://tenant-identity.team-a.svc.cluster.local:8080;")
        );
        assert!(server.contains(
            "location ~ ^/(admin/v1|management/v1|system/v1|v2|debug)(/|$) { return 404; }"
        ));
        assert!(server.contains("proxy_pass http://127.0.0.1:8080;"));
        assert!(server.contains("proxy_set_header Host team.example.dev;"));
    }
    assert!(config.contains("pid /tmp/studio-proxy/nginx.pid;"));
}

#[test]
fn private_tls_uses_p384_and_strong_bulk_ciphers_without_changing_proxy_auth() {
    let config = proxy(FULL)
        .unwrap()
        .unwrap()
        .render("/tmp/studio-proxy", SECRET);
    let (plain, tls) = servers(&config);
    for directive in [
        "ssl_protocols TLSv1.2 TLSv1.3;",
        "ssl_ecdh_curve secp384r1;",
        "ssl_ciphers ECDHE-ECDSA-AES256-GCM-SHA384:ECDHE-RSA-AES256-GCM-SHA384:ECDHE-ECDSA-CHACHA20-POLY1305:ECDHE-RSA-CHACHA20-POLY1305;",
        "ssl_prefer_server_ciphers on;",
        "ssl_conf_command Ciphersuites TLS_AES_256_GCM_SHA384:TLS_CHACHA20_POLY1305_SHA256;",
    ] {
        assert_eq!(tls.matches(directive).count(), 1, "{directive}");
        assert!(
            !plain.contains(directive),
            "TLS policy stays on the private listener"
        );
    }
    for server in [plain, tls] {
        assert!(server.contains(&format!("proxy_set_header {PROXY_SECRET_HEADER} {SECRET};")));
        assert!(server.contains("proxy_set_header Host team.example.dev;"));
    }
}

#[test]
fn media_links_reach_studio_as_reads_without_a_session() {
    let config = proxy(FULL)
        .unwrap()
        .unwrap()
        .render("/tmp/studio-proxy", SECRET);
    let (plain, _) = servers(&config);
    let start = plain.find("location ^~ /m/ {").expect("media link route");
    let route = &plain[start..start + plain[start..].find("\n  }").expect("end")];
    for rule in [
        "limit_except GET { deny all; }",
        "proxy_set_header Cookie \"\"; proxy_set_header Authorization \"\";",
        "proxy_pass http://127.0.0.1:8080;",
    ] {
        assert!(route.contains(rule), "{route}");
    }
}

#[test]
fn optional_routes_stay_out_until_their_setting_is_set() {
    let config = proxy(&FULL[..5])
        .unwrap()
        .unwrap()
        .render("/tmp/studio-proxy", SECRET);
    assert!(config.contains("location ^~ /sandbox-previews { return 404; }"));
    assert!(!config.contains("resolver "));
    assert!(!config.contains("location /git/"));
    assert!(!config.contains("oauth/v2"));
}

#[test]
fn settings_that_would_change_the_configuration_are_refused() {
    let with = |name: &str, value: &str| {
        let mut settings = FULL.to_vec();
        settings.retain(|(n, _)| *n != name);
        settings.push((name, value));
        proxy(&settings).map(|_| ())
    };
    assert!(with("STUDIO_PROXY_LISTEN", "8081; include /etc/passwd").is_err());
    assert!(with("STUDIO_PROXY_TLS_CERT", "/x.crt; ssl_verify off").is_err());
    assert!(
        with(
            "STUDIO_PROXY_IDENTITY_UPSTREAM",
            "http://identity:8080/path"
        )
        .is_err()
    );
    assert!(with("STUDIO_SANDBOX_PREVIEW_UPSTREAM", "https://preview").is_err());
    for origin in ["https://a;b", "https://a{b}", "https://a$b"] {
        assert!(with("STUDIO_PUBLIC_ORIGIN", origin).is_err(), "{origin}");
    }
    for upstream in ["http://a;b:1", "http://a{b}:1", "http://a$b"] {
        assert!(
            with("STUDIO_PROXY_IDENTITY_UPSTREAM", upstream).is_err(),
            "{upstream}"
        );
    }
    assert!(with("STUDIO_PROXY_IDENTITY_UPSTREAM", "http://[fd00::1]:8080").is_ok());
    let partial_tls: Vec<_> = FULL
        .iter()
        .copied()
        .filter(|(n, _)| *n != "STUDIO_PROXY_TLS_KEY")
        .collect();
    assert!(proxy(&partial_tls).is_err(), "TLS needs all three settings");
    let no_origin: Vec<_> = FULL
        .iter()
        .copied()
        .filter(|(n, _)| *n != "STUDIO_PUBLIC_ORIGIN")
        .collect();
    assert!(proxy(&no_origin).is_err());
}

const TRUSTED: &str = "10.64.0.0/14, 35.191.0.0/16,130.211.0.0/22, 2400:cb00::/32 ,192.0.2.10";
const SECRET: &str = "9a8b7c6d5e4f30211203f4e5d6c7b8a99a8b7c6d5e4f30211203f4e5d6c7b8a9";

fn render_with_trusted(trusted: Option<&str>) -> String {
    let mut settings = FULL.to_vec();
    settings.extend(trusted.map(|value| ("STUDIO_PROXY_TRUSTED_PROXIES", value)));
    proxy(&settings)
        .unwrap()
        .unwrap()
        .render("/tmp/studio-proxy", SECRET)
}

/// Every location block that sends requests to Studio.
fn studio_locations(config: &str) -> Vec<&str> {
    config
        .match_indices("proxy_pass http://127.0.0.1:8080;")
        .map(|(at, _)| {
            let start = config[..at].rfind("location").expect("location");
            let end = at + config[at..].find('}').expect("end of location");
            &config[start..end]
        })
        .collect()
}

/// Studio believes `X-Real-IP` only from its own proxy, which it knows by the secret, so
/// the proxy sets both on every request it sends Studio, replacing what a client sent.
/// The secret goes nowhere else.
fn assert_studio_gets_the_proxys_headers(config: &str) {
    let locations = studio_locations(config);
    assert_eq!(
        locations.len(),
        4,
        "/git/, /m/ and / on the plain listener, / on TLS"
    );
    let headers = format!(
        "proxy_set_header X-Real-IP $remote_addr; proxy_set_header x-studio-proxy-secret {SECRET};"
    );
    for location in &locations {
        assert!(location.contains(&headers), "{location}");
    }
    assert_eq!(config.matches(SECRET).count(), locations.len());
}

#[test]
fn the_public_listener_believes_x_forwarded_for_only_from_trusted_hops() {
    let config = render_with_trusted(Some(TRUSTED));
    let (plain, tls) = servers(&config);
    let real_ip = "
  set_real_ip_from 10.64.0.0/14;
  set_real_ip_from 35.191.0.0/16;
  set_real_ip_from 130.211.0.0/22;
  set_real_ip_from 2400:cb00::/32;
  set_real_ip_from 192.0.2.10;
  real_ip_header X-Forwarded-For;
  real_ip_recursive on;
";
    let directives = plain.find(real_ip).expect("real IP directives");
    assert!(directives < plain.find("location").expect("a location"));
    assert!(
        !tls.contains("real_ip_"),
        "the private listener trusts no hop"
    );
    assert_studio_gets_the_proxys_headers(&config);
}

#[test]
fn without_trusted_hops_the_proxy_believes_no_forwarded_address() {
    for trusted in [None, Some(""), Some("  ")] {
        let config = render_with_trusted(trusted);
        assert!(!config.contains("real_ip_"), "{trusted:?}");
        assert_studio_gets_the_proxys_headers(&config);
    }
}

#[test]
fn a_trusted_hop_list_that_is_not_addresses_stops_the_start() {
    for trusted in [
        "10.0.0.0/33",
        "2001:db8::/129",
        "10.0.0.0/",
        "10.0.0.1;",
        "10.0.0.1 10.0.0.2",
        "10.0.0.0/8; real_ip_header X-Real-IP",
        "proxy.example",
        "unix:",
        "10.0.0.1,,10.0.0.2",
        "10.0.0.1,",
    ] {
        let mut settings = FULL.to_vec();
        settings.push(("STUDIO_PROXY_TRUSTED_PROXIES", trusted));
        let error = proxy(&settings).expect_err(trusted).to_string();
        assert!(error.contains("STUDIO_PROXY_TRUSTED_PROXIES"), "{error}");
    }
}

#[test]
fn the_resolver_is_the_first_nameserver() {
    assert_eq!(
        nameserver("search a\nnameserver 169.254.20.10\nnameserver 10.0.0.1\n").as_deref(),
        Some("169.254.20.10")
    );
    assert_eq!(
        nameserver("nameserver fd00::a\n").as_deref(),
        Some("[fd00::a]")
    );
    assert_eq!(nameserver("search a\n"), None);
}

#[tokio::test]
async fn nginx_is_started_with_its_configuration_and_started_again_when_it_stops() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("starts");
    let program = directory.path().join("nginx");
    std::fs::write(
        &program,
        format!("#!/bin/sh\necho \"$*\" >> {}\n", log.display()),
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let config = directory.path().join("nginx.conf");
    let task = tokio::spawn(supervise(program, directory.path().into(), config.clone()));
    let starts = || std::fs::read_to_string(&log).unwrap_or_default();
    for _ in 0..100 {
        if starts().lines().count() >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    task.abort();
    let text = starts();
    assert!(text.lines().count() >= 2, "restarted after exit: {text}");
    assert_eq!(
        text.lines().next().unwrap(),
        format!(
            "-e stderr -p {} -c {}",
            directory.path().display(),
            config.display()
        )
    );
}

#[test]
fn studio_hears_the_scheme_the_public_uses() {
    let https = proxy(FULL).unwrap().unwrap().render("/tmp/p", SECRET);
    assert!(
        https.contains("X-Forwarded-Proto https;") && !https.contains("X-Forwarded-Proto http;")
    );
    let local = proxy(&[
        ("STUDIO_PROXY_LISTEN", "127.0.0.1:8081"),
        ("STUDIO_PUBLIC_ORIGIN", "http://localhost:18760"),
    ])
    .unwrap()
    .unwrap()
    .render("/tmp/p", SECRET);
    assert!(
        local.contains("X-Forwarded-Proto http;")
            && local.contains("server_name localhost;")
            && local.contains("Host localhost:18760;")
    );
}

#[tokio::test]
async fn workers_left_by_a_stopped_nginx_are_stopped_before_it_starts_again() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let workers = directory.path().join("workers");
    let program = directory.path().join("nginx");
    // Like an nginx master killed outright: its worker keeps running in its group.
    std::fs::write(
        &program,
        format!("#!/bin/sh\nsleep 300 &\necho $! >> {}\n", workers.display()),
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let task = tokio::spawn(supervise(
        program,
        directory.path().into(),
        directory.path().join("nginx.conf"),
    ));
    let pids = || std::fs::read_to_string(&workers).unwrap_or_default();
    for _ in 0..100 {
        if pids().lines().count() >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    task.abort();
    let text = pids();
    let first: libc::pid_t = text.lines().next().expect("first worker").parse().unwrap();
    assert!(text.lines().count() >= 2, "started again: {text}");
    assert!(
        !crate::process_fixture::running(first),
        "the first worker was stopped"
    );
}

#[test]
fn access_log_strips_query_strings_and_suppresses_2xx_probes() {
    let config = proxy(FULL)
        .unwrap()
        .unwrap()
        .render("/tmp/studio-proxy", SECRET);
    assert!(
        config.contains("\"$request_method $uri $server_protocol\""),
        "log_format must log $uri without query strings"
    );
    assert!(
        !config.contains("\"$request\""),
        "log_format must not log raw $request (which leaks query strings)"
    );
    assert!(
        !config.contains("$http_referer"),
        "log_format must not log $http_referer (which can carry callback tokens)"
    );
    for path in [
        "/readyz 1;",
        "/healthz 1;",
        "/health 1;",
        "/oauth/v2/introspect 1;",
        "/internal/sandbox/authorize 1;",
    ] {
        assert!(config.contains(path), "missing quiet probe rule {path}");
    }
    assert!(config.contains("map \"$quiet_probe_path:$status\" $log_access"));
    assert!(config.contains("~^1:2[0-9][0-9]$ 0;"));
    assert!(config.contains("access_log /dev/stdout main if=$log_access;"));
}

#[test]
fn gzip_is_enabled_for_compressible_types_and_excludes_streams() {
    let config = proxy(FULL)
        .unwrap()
        .unwrap()
        .render("/tmp/studio-proxy", SECRET);
    for directive in [
        "gzip on;",
        "gzip_vary on;",
        "gzip_proxied any;",
        "gzip_comp_level 5;",
        "gzip_min_length 256;",
    ] {
        assert!(config.contains(directive), "missing {directive}");
    }
    let types_line = config
        .lines()
        .find(|line| line.trim_start().starts_with("gzip_types "))
        .expect("gzip_types directive");
    for mime in [
        "application/json",
        "application/javascript",
        "text/css",
        "image/svg+xml",
    ] {
        assert!(types_line.contains(mime), "gzip_types missing {mime}");
    }
    for excluded in ["text/event-stream", "application/x-ndjson"] {
        assert!(
            !types_line.contains(excluded),
            "gzip_types must exclude streaming type {excluded}"
        );
    }
}
