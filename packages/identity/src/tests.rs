use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::{
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair},
};
use serde_json::json;

pub(super) fn fixture() -> (jsonwebtoken::EncodingKey, JwkSet, Value) {
    let der = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).expect("test key");
    let pair = Ed25519KeyPair::from_pkcs8(der.as_ref()).expect("test key pair");
    let key = jsonwebtoken::EncodingKey::from_ed_der(der.as_ref());
    let keys = serde_json::from_value(json!({"keys":[{
        "kty":"OKP", "crv":"Ed25519", "alg":"EdDSA", "use":"sig", "kid":"test",
        "x": URL_SAFE_NO_PAD.encode(pair.public_key().as_ref())
    }]}))
    .expect("test public keys");
    (
        key,
        keys,
        json!({"iss":"https://identity.example", "sub":"agent-123", "aud":"system",
        "iat":1000, "exp":1060, "jti":"operation-1", "grant_id":"grant-1"}),
    )
}

pub(super) fn token(key: &jsonwebtoken::EncodingKey, claims: &Value) -> String {
    let mut header = jsonwebtoken::Header::new(Algorithm::EdDSA);
    header.kid = Some("test".into());
    jsonwebtoken::encode(&header, claims, key).expect("test signature")
}

const TRUST: Trust<'static> = Trust {
    issuer: "https://identity.example",
    audience: "system",
    max_lifetime_seconds: 60,
};

#[test]
fn verifies_identity_without_rewriting_subject_or_application_claims() {
    let (key, keys, claims) = fixture();
    let verified = verify(&token(&key, &claims), &keys, &TRUST, 1001).expect("valid access");
    assert_eq!(
        verified.principal,
        Principal::new("https://identity.example", "agent-123").unwrap()
    );
    assert_eq!(verified.claims()["grant_id"], "grant-1");
    assert_ne!(
        verified.principal,
        Principal::new("https://another.example", "agent-123").unwrap()
    );
}

#[test]
fn refuses_wrong_authority_and_invalid_lifetimes() {
    let (key, keys, claims) = fixture();
    for (field, value) in [
        ("iss", json!("https://other.example")),
        ("aud", json!("openshell")),
        ("iat", json!(1002)),
        ("exp", json!(1001)),
        ("exp", json!(1061)),
        ("nbf", json!(1002)),
        ("nbf", json!("1000")),
        ("sub", json!("")),
        ("jti", json!("")),
        ("jti", Value::Null),
    ] {
        let mut bad = claims.clone();
        bad[field] = value;
        assert!(
            verify(&token(&key, &bad), &keys, &TRUST, 1001).is_err(),
            "{field}"
        );
    }
    let (other, _, _) = fixture();
    assert!(verify(&token(&other, &claims), &keys, &TRUST, 1001).is_err());
}

#[test]
fn refuses_ambiguous_or_nonverification_keys() {
    let (key, keys, claims) = fixture();
    let signed = token(&key, &claims);
    let mut duplicate = keys.clone();
    duplicate.keys.push(duplicate.keys[0].clone());
    assert!(verify(&signed, &duplicate, &TRUST, 1001).is_err());
    for (field, value) in [
        ("use", json!("enc")),
        ("key_ops", json!(["sign"])),
        ("alg", json!("ES256")),
    ] {
        let mut bad = serde_json::to_value(&keys).unwrap();
        bad["keys"][0][field] = value;
        let bad: JwkSet = serde_json::from_value(bad).unwrap();
        assert!(verify(&signed, &bad, &TRUST, 1001).is_err(), "{field}");
    }
}

#[test]
fn runtime_capabilities_are_the_out_of_turn_three() {
    assert_eq!(
        RUNTIME_CAPABILITIES,
        ["team.preview", "team.code_checkpoint", "team.suspend"]
    );
}
