use super::*;
use sha2::{Digest, Sha256};

#[test]
fn selects_only_the_host_scoped_tenant_session_and_rejects_duplicates() {
    let origin = "https://tenant-a.tryhamster.dev";
    let name = format!(
        "__Host-studio-session-{}",
        &hex::encode(Sha256::digest(origin))[..12]
    );
    let mut headers = HeaderMap::new();
    let token = "a".repeat(43);
    headers.insert(
        "cookie",
        format!("unrelated=private; {name}={token}; studio-session=attacker")
            .parse()
            .expect("fixture header"),
    );
    assert_eq!(
        session_cookie(&headers, origin).expect("valid own session"),
        format!("{name}={token}")
    );
    headers.append(
        "cookie",
        format!("{name}={token}").parse().expect("fixture header"),
    );
    assert!(session_cookie(&headers, origin).is_err());
    assert!(session_cookie(&headers, "https://tenant-b.tryhamster.dev").is_err());
}

#[test]
fn rejects_cross_origin_csrf_cookie_tossing_and_ambiguous_headers() {
    let mut headers = HeaderMap::new();
    let token = "c".repeat(43);
    headers.insert(
        "origin",
        "https://one.tryhamster.dev".parse().expect("fixture"),
    );
    headers.insert("x-studio-csrf", token.parse().expect("fixture"));
    assert!(csrf(&headers, "https://one.tryhamster.dev", &token).is_ok());
    assert!(csrf(&headers, "https://two.tryhamster.dev", &token).is_err());
    assert!(csrf(&headers, "https://one.tryhamster.dev", &"x".repeat(43)).is_err());
    headers.append(
        "origin",
        "https://one.tryhamster.dev".parse().expect("fixture"),
    );
    assert!(csrf(&headers, "https://one.tryhamster.dev", &token).is_err());
    headers.insert("cookie", "__Host-preview=short".parse().expect("fixture"));
    assert!(preview_cookie(&headers).is_err());
    headers.insert(
        "cookie",
        format!("__Host-preview={}", "b".repeat(64))
            .parse()
            .expect("fixture"),
    );
    assert!(preview_cookie(&headers).is_ok());
}

#[test]
fn strips_authority_in_both_directions_and_denies_tunnel_smuggling() {
    let mut headers = HeaderMap::new();
    for key in [
        "cookie",
        "authorization",
        "x-studio-actor-id",
        "x-openshell-sandbox-id",
        "x-preview-ticket",
        "x-forwarded-host",
        "forwarded",
        "set-cookie",
    ] {
        headers.insert(
            http::HeaderName::from_bytes(key.as_bytes()).expect("fixture"),
            "private".parse().expect("fixture"),
        );
    }
    headers.insert("content-type", "text/html".parse().expect("fixture"));
    headers.insert("connection", "x-custom".parse().expect("fixture"));
    headers.insert("x-custom", "private".parse().expect("fixture"));
    let request = guest_headers(&headers).expect("safe filtered headers");
    assert_eq!(request.len(), 2);
    let response = response_headers(&headers).expect("safe response");
    assert!(!response.contains_key("set-cookie"));
    assert_eq!(response["content-type"], "text/html");
    headers.insert("upgrade", "websocket".parse().expect("fixture"));
    assert!(guest_headers(&headers).is_err());
    assert!(!method_allowed(&Method::CONNECT));
}

#[test]
fn hosts_and_sandbox_names_are_exact_not_suffix_matches() {
    let host = format!("pv-{}.tryhamster.dev", "a".repeat(32));
    assert!(preview_host(&host, "tryhamster.dev", "pv"));
    for bad in [
        format!("{host}.attacker"),
        format!("{host}:443"),
        "pv-a.tryhamster.dev".into(),
    ] {
        assert!(!preview_host(&bad, "tryhamster.dev", "pv"));
    }
    assert!(sandbox_name("s1234"));
    for bad in ["", "../other", "foreign/name", "-bad", "a:b", "A"] {
        assert!(!sandbox_name(bad));
    }
}

#[test]
fn cohort_hosts_match_only_the_configured_prefix() {
    let nonce = "a".repeat(32);
    let host = format!("pv-r012345abcdef-{nonce}.tryhamster.dev");
    assert!(preview_host(&host, "tryhamster.dev", "pv-r012345abcdef"));
    for prefix in ["pv", "pv-rfedcba654321", "pv-r012345abcdef-"] {
        assert!(!preview_host(&host, "tryhamster.dev", prefix), "{prefix}");
    }
    for host in [
        format!("pv-{nonce}.tryhamster.dev"),
        format!("pv-r012345abcdef-{nonce}.tryhamster.dev.attacker.test"),
        "pv-r012345abcdef-a.tryhamster.dev".into(),
    ] {
        assert!(!preview_host(&host, "tryhamster.dev", "pv-r012345abcdef"));
    }
}

#[test]
fn tenant_prefixes_fit_one_dns_label_and_cohorts_stay_distinct() {
    let longest = format!("pv-{}", "a".repeat(27));
    assert!(preview_prefix(&longest));
    assert_eq!(format!("{longest}-{}", "0".repeat(32)).len(), 63);
    let host = format!("{longest}-{}.tryhamster.dev", "0".repeat(32));
    assert!(preview_host(&host, "tryhamster.dev", &longest));
    assert!(!preview_host(&host, "tryhamster.dev", "pv"));
    for good in ["pv", "pv-tenant-a", "pv-p0123456789abcdef01", "pv-rabc"] {
        assert!(preview_prefix(good), "{good}");
        assert_eq!(cohort_suffix(good), None, "{good}");
    }
    assert_eq!(cohort_suffix("pv-r012345abcdef"), Some("012345abcdef"));
    for bad in [
        format!("pv-{}", "a".repeat(28)),
        "pv-".into(),
        "pv--".into(),
        "pv--a".into(),
        "pv-a-".into(),
        "pv-Tenant".into(),
        "pv-a.b".into(),
        "pvx".into(),
        "pv_a".into(),
    ] {
        assert!(!preview_prefix(&bad), "{bad}");
    }
}
