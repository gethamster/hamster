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
        coding: None,
    }
}
/// The limits of one call are the only required ones. The hourly amounts may be sent, as an
/// account site from before they stopped limiting anything does, or left out.
#[test]
fn a_policy_needs_only_the_limits_of_one_call() {
    let short: Policy =
        serde_json::from_str(r#"{"max_input_bytes":4194304,"max_output_tokens":4096}"#).unwrap();
    assert!(short.validate().is_ok());
    assert_eq!(
        serde_json::to_value(&short).unwrap(),
        serde_json::to_value(policy()).unwrap()
    );
    assert_eq!(short.coding_limits(), policy().coding_limits());
}
#[test]
fn a_finite_policy_is_required() {
    assert!(policy().validate().is_ok());
    let value = serde_json::to_value(policy()).unwrap();
    for key in ["max_input_bytes", "max_output_tokens"] {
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

/// A policy without a `coding` block keeps today's shape and gets the built-in coding
/// budget; a block overrides any of its fields and keeps the rest.
#[test]
fn coding_budget_defaults_and_overrides() {
    let value = serde_json::to_value(policy()).unwrap();
    assert!(value.get("coding").is_none(), "{value}");
    let parsed: Policy = serde_json::from_value(value.clone()).unwrap();
    assert!(parsed.validate().is_ok());
    assert_eq!(
        parsed.coding(),
        Coding {
            max_calls: CODING_MAX_CALLS,
            max_output_tokens: CODING_MAX_OUTPUT_TOKENS,
            duration_seconds: CODING_DURATION_SECONDS,
            max_input_bytes: None,
            max_output_bytes: None,
            aggregate: CodingAggregate {
                max_calls: CODING_AGGREGATE_MAX_CALLS
            },
        }
    );
    assert_eq!((CODING_MAX_CALLS, CODING_MAX_OUTPUT_TOKENS), (300, 16_384));
    assert_eq!(
        (CODING_DURATION_SECONDS, CODING_AGGREGATE_MAX_CALLS),
        (3600, 3000)
    );
    let mut partial = value.clone();
    partial["coding"] = serde_json::json!({"max_calls": 12, "aggregate": {"max_calls": 40}});
    let parsed: Policy = serde_json::from_value(partial).unwrap();
    assert!(parsed.validate().is_ok());
    let coding = parsed.coding();
    assert_eq!(coding.max_calls, 12);
    assert_eq!(coding.aggregate.max_calls, 40);
    assert_eq!(coding.max_output_tokens, CODING_MAX_OUTPUT_TOKENS);
    assert_eq!(coding.duration_seconds, CODING_DURATION_SECONDS);
    let mut full = value.clone();
    full["coding"] = serde_json::json!({"max_calls": 1000, "max_output_tokens": 64000,
        "duration_seconds": 60, "aggregate": {"max_calls": 10000}});
    let parsed: Policy = serde_json::from_value(full).unwrap();
    assert!(parsed.validate().is_ok());
}

#[test]
fn coding_budget_is_finite() {
    let value = serde_json::to_value(policy()).unwrap();
    for (key, invalid) in [
        ("max_calls", serde_json::json!(0)),
        ("max_calls", serde_json::json!(1001)),
        ("max_output_tokens", serde_json::json!(0)),
        ("max_output_tokens", serde_json::json!(64_001)),
        ("duration_seconds", serde_json::json!(59)),
        ("duration_seconds", serde_json::json!(3601)),
        ("max_calls", serde_json::json!("300")),
        ("max_calls", serde_json::json!(i64::MAX)),
        ("max_input_bytes", serde_json::json!(1023)),
        ("max_input_bytes", serde_json::json!(67_108_865)),
        ("max_output_bytes", serde_json::json!(1023)),
        ("max_output_bytes", serde_json::json!(16_777_217)),
    ] {
        let mut bad = value.clone();
        bad["coding"] = serde_json::json!({ key: invalid });
        assert!(
            serde_json::from_value::<Policy>(bad).map_or(true, |p| p.validate().is_err()),
            "{key}: {invalid}"
        );
    }
    for invalid in [0, 10_001] {
        let mut bad = value.clone();
        bad["coding"] = serde_json::json!({"aggregate": {"max_calls": invalid}});
        assert!(serde_json::from_value::<Policy>(bad).map_or(true, |p| p.validate().is_err()));
    }
    // Unknown fields fail closed, as everywhere in the policy. The coding count shares the
    // instance's aggregate window, so it has no window length of its own.
    for unknown in [
        serde_json::json!({"unmetered": true}),
        serde_json::json!({"aggregate": {"window_seconds": 3600}}),
        serde_json::json!({"max_input_tokens": 1024}),
    ] {
        let mut bad = value.clone();
        bad["coding"] = unknown.clone();
        assert!(serde_json::from_value::<Policy>(bad).is_err(), "{unknown}");
    }
}

/// The policy deployed on hosted instances, with no `coding` block: a coding call keeps
/// the policy's per-call bytes, and the coding window and aggregate count are not held to
/// the conversation's or the instance's byte totals.
#[test]
fn deployed_policy_gets_the_scaled_coding_budget() {
    let deployed = r#"{"max_calls":12,"duration_seconds":600,"max_input_bytes":1048576,"max_output_bytes":524288,"max_output_tokens":2048,"aggregate":{"max_calls":100,"max_input_bytes":16777216,"max_output_bytes":8388608,"window_seconds":3600}}"#;
    let policy: Policy = serde_json::from_str(deployed).unwrap();
    assert!(policy.validate().is_ok());
    let limits = policy.coding_limits();
    assert_eq!(
        limits,
        CodingLimits {
            max_calls: 300,
            max_output_tokens: 16_384,
            duration_seconds: 3600,
            call_input_bytes: 1_048_576,
            call_output_bytes: 524_288,
            aggregate_max_calls: 3000,
        }
    );
    // 300 calls of 1 MiB in and 512 KiB out exceed a window's ceilings, so the ceilings hold.
    assert_eq!(
        limits.window_bytes(),
        (WINDOW_INPUT_CEILING, WINDOW_OUTPUT_CEILING)
    );
    // 3000 calls: far above the instance's 16 MiB and 8 MiB, capped at the hard ceilings.
    assert_eq!(
        limits.aggregate_bytes(limits.aggregate_max_calls),
        (AGGREGATE_INPUT_CEILING, AGGREGATE_OUTPUT_CEILING)
    );
    assert!(limits.aggregate_bytes(3000).0 > policy.aggregate.max_input_bytes);
    // Below the ceilings the totals scale with the call limits.
    let mut small: Policy = serde_json::from_str(deployed).unwrap();
    small.coding = Some(Coding {
        max_calls: 10,
        max_input_bytes: Some(4096),
        max_output_bytes: Some(2048),
        aggregate: CodingAggregate { max_calls: 20 },
        ..Coding::default()
    });
    assert!(small.validate().is_ok());
    let limits = small.coding_limits();
    assert_eq!(limits.window_bytes(), (40_960, 20_480));
    assert_eq!(limits.aggregate_bytes(20), (81_920, 40_960));
}
