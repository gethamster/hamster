use super::*;

#[test]
fn an_issuer_names_its_host_only_as_an_exact_public_https_origin() {
    assert_eq!(
        issuer_host("https://team-a.tryhamster.dev").as_deref(),
        Some("team-a.tryhamster.dev")
    );
    assert_eq!(
        issuer_host("https://team-a.tryhamster.dev/").as_deref(),
        Some("team-a.tryhamster.dev")
    );
    for refused in [
        "http://team-a.tryhamster.dev",
        "https://team-a.tryhamster.dev:8443",
        "https://team-a.tryhamster.dev/issuer",
        "https://user@team-a.tryhamster.dev",
        "https://team-a.tryhamster.dev?x=1",
        "https://10.0.0.1",
        "https://localhost",
        "https://*.tryhamster.dev",
        "not a url",
    ] {
        assert_eq!(issuer_host(refused), None, "{refused}");
    }
}

#[test]
fn the_own_host_joins_the_only_rule_in_order_and_nothing_else_changes() {
    let pinned = SandboxPolicy::parse(
        r#"{"version":1,"network_policies":{"r":{"name":"r","binaries":[{"path":"/**"}],"endpoints":[
            {"host":"aiplatform.googleapis.com","port":443,"tls":"skip"},
            {"host":"zz.example.com","port":443,"tls":"skip"}]}}}"#,
    )
    .expect("pinned");
    let own = SandboxPolicy::decode(
        with_own_origin(&pinned.canonical(), "team-a.tryhamster.dev")
            .expect("own")
            .as_slice(),
    )
    .expect("decode");
    let hosts: Vec<_> = own.network_policies["r"]
        .endpoints
        .iter()
        .map(|endpoint| endpoint.host.as_str())
        .collect();
    assert_eq!(
        hosts,
        [
            "aiplatform.googleapis.com",
            "team-a.tryhamster.dev",
            "zz.example.com"
        ]
    );
    let added = &own.network_policies["r"].endpoints[1];
    assert_eq!(
        (
            added.port,
            added.protocol.as_str(),
            added.access,
            added.enforcement,
            added.tls
        ),
        (443, "rest", 2, 1, 0)
    );
    // A pinned policy that already names the host, or is not a Kata form, takes nothing.
    assert!(with_own_origin(&own.canonical(), "team-a.tryhamster.dev").is_err());
    let normal = SandboxPolicy::parse(
        "version: 1\nlandlock:\n  compatibility: hard_requirement\nnetwork_policies:\n  r:\n    name: r\n    endpoints:\n      - host: a.example.com\n        port: 443\n",
    )
    .expect("normal");
    assert!(with_own_origin(&normal.canonical(), "team-a.tryhamster.dev").is_err());
}
