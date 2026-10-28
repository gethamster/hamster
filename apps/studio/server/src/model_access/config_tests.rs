use super::*;
fn policy() -> Policy {
    Policy {
        max_calls: 20,
        max_input_bytes: 4_194_304,
        max_output_bytes: 1_048_576,
        max_output_tokens: 4096,
        duration_seconds: 3600,
        aggregate: Aggregate {
            max_calls: 200,
            max_input_bytes: 67_108_864,
            max_output_bytes: 16_777_216,
            window_seconds: 3600,
        },
    }
}
#[test]
fn complete_finite_policy_is_required() {
    assert!(policy().validate().is_ok());
    let value = serde_json::to_value(policy()).unwrap();
    for key in [
        "max_calls",
        "max_input_bytes",
        "max_output_bytes",
        "max_output_tokens",
        "duration_seconds",
        "aggregate",
    ] {
        let mut missing = value.clone();
        missing.as_object_mut().unwrap().remove(key);
        assert!(serde_json::from_value::<Policy>(missing).is_err());
    }
    for key in [
        "max_calls",
        "max_input_bytes",
        "max_output_bytes",
        "max_output_tokens",
        "duration_seconds",
    ] {
        for invalid in [0, i64::MAX] {
            let mut bad = value.clone();
            bad[key] = invalid.into();
            assert!(serde_json::from_value::<Policy>(bad).map_or(true, |p| p.validate().is_err()));
        }
    }
    for key in [
        "max_calls",
        "max_input_bytes",
        "max_output_bytes",
        "window_seconds",
    ] {
        for invalid in [0, i64::MAX] {
            let mut bad = value.clone();
            bad["aggregate"][key] = invalid.into();
            assert!(serde_json::from_value::<Policy>(bad).map_or(true, |p| p.validate().is_err()));
        }
    }
    let mut unknown = value;
    unknown["unmetered"] = true.into();
    assert!(serde_json::from_value::<Policy>(unknown).is_err());
}
#[test]
fn broker_authority_is_exact_and_duplicate_headers_fail_closed() {
    let secret = "isolated-broker-authority-not-production";
    let cfg = Config::new("tenant-a".into(), secret.into(), policy()).unwrap();
    let mut headers = axum::http::HeaderMap::new();
    assert!(cfg.authenticate(&headers).is_err());
    headers.insert("authorization", format!("Bearer {secret}").parse().unwrap());
    assert!(cfg.authenticate(&headers).is_ok());
    headers.append("authorization", format!("Bearer {secret}").parse().unwrap());
    assert!(cfg.authenticate(&headers).is_err());
    headers.clear();
    headers.insert(
        "authorization",
        "Bearer forged-native-service-token".parse().unwrap(),
    );
    assert!(cfg.authenticate(&headers).is_err());
    for tenant in ["", "tenant/a", "tenant a"] {
        assert!(Config::new(tenant.into(), secret.into(), policy()).is_err());
    }
    assert!(Config::new("tenant-a".into(), "short".into(), policy()).is_err());
}
