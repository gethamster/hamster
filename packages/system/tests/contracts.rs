use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use std::{fs, path::Path};
fn examples() -> Value {
    serde_json::from_str(include_str!("../../../contracts/examples.json")).unwrap()
}
fn schema(name: &str) -> Value {
    serde_json::from_slice(
        &fs::read(
            Path::new(env!("SYSTEM_REPOSITORY_ROOT"))
                .join(format!("contracts/v1/{name}.schema.json")),
        )
        .unwrap(),
    )
    .unwrap()
}
fn valid(name: &str, value: &Value) -> bool {
    jsonschema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .should_validate_formats(true)
        .build(&schema(name))
        .unwrap()
        .is_valid(value)
}
#[test]
fn schemas_accept_examples_and_reject_missing_fields_or_wrong_versions() {
    let examples = examples();
    let schemas = fs::read_dir(Path::new(env!("SYSTEM_REPOSITORY_ROOT")).join("contracts/v1"))
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|e| e == "json"))
        .count();
    assert_eq!(examples.as_object().unwrap().len(), schemas);
    for (name, message) in examples.as_object().unwrap() {
        assert!(valid(name, message), "{name}");
        for field in schema(name)["required"].as_array().unwrap() {
            let mut missing = message.clone();
            missing
                .as_object_mut()
                .unwrap()
                .remove(field.as_str().unwrap());
            assert!(!valid(name, &missing), "{name} missing {field}");
        }
        if message.get("schema_version").is_some() {
            let mut wrong = message.clone();
            wrong["schema_version"] = json!(2);
            assert!(!valid(name, &wrong));
        }
    }
}
#[test]
fn contracts_reject_mutable_artifacts_and_invalid_branches() {
    let examples = examples();
    for name in ["preview", "preview-record"] {
        let mut v = examples[name].clone();
        v["artifact_digest"] = json!("registry.example/app:latest");
        assert!(!valid(name, &v));
        v["artifact_digest"] = Value::Null;
        assert!(!valid(name, &v));
    }
    let mut v = examples["run"].clone();
    v["branch_ref"] = json!("refs/heads/horde/evil\nname");
    assert!(!valid("run", &v));
    let mut v = examples["feedback"].clone();
    v.as_object_mut().unwrap().remove("file_path");
    assert!(!valid("feedback", &v));
    let mut v = examples["acceptance-payload"].clone();
    v["decision"] = json!("reject");
    assert!(!valid("acceptance-payload", &v));
}
#[test]
fn preview_urls_allow_only_https_or_actual_loopback_http() {
    let examples = examples();
    for name in ["preview", "preview-record"] {
        for url in [
            "http://127.0.0.1:17430",
            "http://127.0.0.1:17430/",
            "http://localhost:17430/",
            "http://[::1]:17430/",
        ] {
            let mut v = examples[name].clone();
            v["url"] = json!(url);
            assert!(valid(name, &v), "{url}");
        }
        for url in [
            "http://public.example/",
            "http://localhost.attacker.example/",
            "http://127.0.0.1.attacker.example/",
        ] {
            let mut v = examples[name].clone();
            v["url"] = json!(url);
            assert!(!valid(name, &v));
        }
    }
}
#[test]
fn error_contract_does_not_turn_uncertain_outcomes_into_retries() {
    let examples = examples();
    for change in [
        json!({"retryable":"false"}),
        json!({"retryable":true}),
        json!({"code":""}),
        json!({"code":"internal error"}),
        json!({"message":""}),
        json!({"details":"private upstream diagnostics"}),
    ] {
        let mut v = examples["http-error"].clone();
        v["error"]
            .as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        assert!(!valid("http-error", &v));
    }
    let mut v = examples["http-error"].clone();
    v["error"]["code"] = json!("unavailable");
    v["error"]["retryable"] = json!(true);
    assert!(valid("http-error", &v));
}
#[test]
fn checkpoint_and_release_provenance_fields_are_validated() {
    let examples = examples();
    let mut v = examples["checkpoint-payload"].clone();
    v["tree_sha"] = json!("d".repeat(40));
    v["expected_main_head"] = json!("c".repeat(40));
    v["artifact_digest"] = examples["preview"]["artifact_digest"].clone();
    v["build_id"] = json!("build-1");
    assert!(valid("checkpoint-payload", &v));
    for field in ["tree_sha", "expected_main_head", "artifact_digest"] {
        let mut bad = v.clone();
        bad[field] = json!("mutable-or-invalid");
        assert!(!valid("checkpoint-payload", &bad));
    }
    let mut v = examples["release-record"].clone();
    v["validated_tree_sha"] = json!("d".repeat(40));
    v["expected_main_head"] = json!("c".repeat(40));
    v["merge_commit_sha"] = json!("e".repeat(40));
    assert!(valid("release-record", &v));
    for event in examples["run-events-response"]["events"]
        .as_array()
        .unwrap()
    {
        assert!(valid("event", event));
    }
}
fn signature(key: &[u8], prefix: &[u8], bytes: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
    mac.update(prefix);
    mac.update(bytes);
    format!("{:x}", mac.finalize().into_bytes())
}
#[test]
fn signing_vectors_and_encoded_fixture_signatures_match() {
    assert_eq!(
        signature(
            &[b'B'; 32],
            b"horde-run-checkpoint-v1\0",
            br#"{"run_id":"run-1"}"#
        ),
        "e15cecc20555668b8f23e261159e379e8a9c34b144e425826e528a1a77eda5c5"
    );
    let e = examples();
    let a = &e["checkpoint-attestation"];
    assert_eq!(
        signature(
            &[b'B'; 32],
            b"horde-run-checkpoint-v1\0",
            &STANDARD.decode(a["payload_b64"].as_str().unwrap()).unwrap()
        ),
        a["signature_hex"].as_str().unwrap()
    );
    let a = &e["release-request"];
    assert_eq!(
        signature(
            &[b'A'; 32],
            b"adam-run-acceptance-v1\0",
            &STANDARD
                .decode(a["acceptance_payload_b64"].as_str().unwrap())
                .unwrap()
        ),
        a["acceptance_signature_hex"].as_str().unwrap()
    );
}

#[test]
fn sync_contract_preserves_sha_identity_and_separate_publication_state() {
    let examples = examples();
    assert!(valid("sync-status", &examples["sync-status"]));
    for patch in [
        json!({"state":"succeeded"}),
        json!({"commit_sha":"main"}),
        json!({"attempts":-1}),
        json!({"reason":"unsafe\nupstream diagnostics"}),
    ] {
        let mut bad = examples["sync-status"].clone();
        bad["publications"][0]
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        assert!(!valid("sync-status", &bad));
    }
    let mut bad = examples["sync-status"].clone();
    bad["observations"][0]["source_ref"] = json!("refs/heads/main\nother");
    assert!(!valid("sync-status", &bad));
    let mut bad = examples["sync-status"].clone();
    bad["observations"][0]["archived_ref"] = json!("refs/heads/main");
    assert!(!valid("sync-status", &bad));
}
