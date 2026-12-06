use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::{
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair},
};
use serde_json::json;

#[path = "fixtures/rsa_tokens.rs"]
mod rsa_tokens;

pub(super) fn fixture() -> (jsonwebtoken::EncodingKey, JwkSet, Value) {
    let (key, keys) = ec_fixture(Algorithm::ES384);
    (
        key,
        keys,
        json!({"iss":"https://identity.example", "sub":"agent-123", "aud":"system",
        "iat":1000, "exp":1060, "jti":"operation-1", "grant_id":"grant-1"}),
    )
}

pub(super) fn token(key: &jsonwebtoken::EncodingKey, claims: &Value) -> String {
    let mut header = jsonwebtoken::Header::new(Algorithm::ES384);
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
fn verifies_stronger_rsa_tokens_and_rejects_small_moduli() {
    // Only public keys and synthetic, permanently expired tokens are stored.
    let fixtures: Vec<Value> = serde_json::from_str(rsa_tokens::RSA_TOKENS).unwrap();
    for fixture in fixtures {
        let keys: JwkSet = serde_json::from_value(json!({"keys": [fixture["key"]]})).unwrap();
        let token = fixture["token"].as_str().unwrap();
        let result = verify(token, &keys, &TRUST, 1001);
        if fixture["bits"].as_u64().unwrap() < 3072 {
            assert!(result.is_err());
        } else {
            assert_eq!(result.unwrap().claims()["grant_id"], "grant-1");
            assert!(verify(token, &keys, &TRUST, 1060).is_err());
            let wrong_audience = Trust {
                audience: "another-service",
                ..TRUST
            };
            assert!(verify(token, &keys, &wrong_audience, 1001).is_err());
        }
    }
}

fn ec_fixture(algorithm: Algorithm) -> (jsonwebtoken::EncodingKey, JwkSet) {
    let curve = match algorithm {
        Algorithm::ES384 => &rcgen::PKCS_ECDSA_P384_SHA384,
        Algorithm::ES256 => &rcgen::PKCS_ECDSA_P256_SHA256,
        _ => unreachable!(),
    };
    let key = rcgen::KeyPair::generate_for(curve).unwrap();
    let point = key.public_key_raw();
    let coordinate_size = (point.len() - 1) / 2;
    let keys = serde_json::from_value(json!({"keys": [{
        "kty": "EC", "crv": if algorithm == Algorithm::ES384 { "P-384" } else { "P-256" },
        "alg": algorithm, "use": "sig", "kid": "test",
        "x": URL_SAFE_NO_PAD.encode(&point[1..1 + coordinate_size]),
        "y": URL_SAFE_NO_PAD.encode(&point[1 + coordinate_size..])
    }]}))
    .unwrap();
    (
        jsonwebtoken::EncodingKey::from_ec_der(&key.serialize_der()),
        keys,
    )
}

#[test]
fn verifies_p384_and_rejects_retired_ed25519_keys() {
    let (_, _, claims) = fixture();
    let der = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
    let pair = Ed25519KeyPair::from_pkcs8(der.as_ref()).unwrap();
    let old_key = jsonwebtoken::EncodingKey::from_ed_der(der.as_ref());
    let old_keys: JwkSet = serde_json::from_value(json!({"keys":[{
        "kty":"OKP","crv":"Ed25519","alg":"EdDSA","use":"sig","kid":"test",
        "x":URL_SAFE_NO_PAD.encode(pair.public_key().as_ref())
    }]}))
    .unwrap();
    let mut old_header = jsonwebtoken::Header::new(Algorithm::EdDSA);
    old_header.kid = Some("test".into());
    let old_token = jsonwebtoken::encode(&old_header, &claims, &old_key).unwrap();
    let (new_key, new_keys) = ec_fixture(Algorithm::ES384);
    let mut header = jsonwebtoken::Header::new(Algorithm::ES384);
    header.kid = Some("new-key".into());
    let new_token = jsonwebtoken::encode(&header, &claims, &new_key).unwrap();
    let keys = JwkSet {
        keys: vec![
            old_keys.keys[0].clone(),
            jsonwebtoken::jwk::Jwk {
                common: jsonwebtoken::jwk::CommonParameters {
                    key_id: Some("new-key".into()),
                    ..new_keys.keys[0].common.clone()
                },
                ..new_keys.keys[0].clone()
            },
        ],
    };
    assert!(verify(&old_token, &keys, &TRUST, 1001).is_err());
    assert!(verification_key(&old_keys, "test", Algorithm::EdDSA).is_ok());
    assert!(verify(&new_token, &keys, &TRUST, 1001).is_ok());
    assert!(verify(&new_token, &old_keys, &TRUST, 1001).is_err());
}

#[test]
fn rejects_p256_and_key_algorithm_confusion() {
    let (_, _, claims) = fixture();
    let (key, keys) = ec_fixture(Algorithm::ES256);
    let mut header = jsonwebtoken::Header::new(Algorithm::ES256);
    header.kid = Some("test".into());
    let token = jsonwebtoken::encode(&header, &claims, &key).unwrap();
    assert!(verify(&token, &keys, &TRUST, 1001).is_err());

    let (key, keys) = ec_fixture(Algorithm::ES384);
    header.alg = Algorithm::ES384;
    let token = jsonwebtoken::encode(&header, &claims, &key).unwrap();
    for (field, value) in [
        ("alg", json!("RS384")),
        ("crv", json!("P-256")),
        ("use", json!("enc")),
        ("key_ops", json!(["sign"])),
    ] {
        let mut wrong_key = serde_json::to_value(&keys).unwrap();
        wrong_key["keys"][0][field] = value;
        let wrong_key = serde_json::from_value(wrong_key).unwrap();
        assert!(verify(&token, &wrong_key, &TRUST, 1001).is_err(), "{field}");
    }
    let mut symmetric_header = jsonwebtoken::Header::new(Algorithm::HS384);
    symmetric_header.kid = Some("test".into());
    let symmetric = jsonwebtoken::encode(
        &symmetric_header,
        &claims,
        &jsonwebtoken::EncodingKey::from_secret(b"public-key-confusion"),
    )
    .unwrap();
    assert!(verify(&symmetric, &keys, &TRUST, 1001).is_err());
}
