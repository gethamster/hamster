use super::model::{MAX_MANIFEST_BYTES, ReleaseManifest};
use anyhow::Result;

/// Verify signed release bytes before interpreting any selected artifact.
pub fn verify_envelope(bytes: &[u8], public_key_pem: &str) -> Result<ReleaseManifest> {
    let payload = verify_payload(bytes, public_key_pem)?;
    let release: ReleaseManifest =
        serde_json::from_slice(&payload).context("invalid verified release payload")?;
    release.validate()?;
    Ok(release)
}

use anyhow::Context;

const MAX_TRUST_KEYS: usize = 4;
const MAX_SIGNATURE_BASE64: usize = 140;

#[derive(PartialEq, Eq)]
enum TrustedKey {
    P256(p256::ecdsa::VerifyingKey),
    P384(p384::ecdsa::VerifyingKey),
}

pub(super) fn trusted_subset(current: &str, authority: &str) -> Result<bool> {
    let current = trusted_keys(current)?;
    let authority = trusted_keys(authority)?;
    Ok(current.iter().all(|key| authority.contains(key)))
}

/// The first key of a trust bundle, exactly as written, with its line ending.
///
/// Releases before key rotation compiled a single-key file; the rotation bundle starts
/// with that same text, so this is the anchor their bootstrap CLIs compare byte for byte.
pub(super) fn first_trust_key(pem: &str) -> Result<&str> {
    use anyhow::{Context, ensure};
    const END: &str = "-----END PUBLIC KEY-----";
    let end = pem.find(END).context("release trust key bundle is empty")? + END.len();
    let end = end + usize::from(pem[end..].starts_with('\n'));
    let first = &pem[..end];
    ensure!(
        trusted_keys(first)?.len() == 1,
        "invalid release trust key bundle"
    );
    Ok(first)
}

fn trusted_keys(pem: &str) -> Result<Vec<TrustedKey>> {
    use anyhow::{Context, ensure};
    use p256::pkcs8::DecodePublicKey as _;
    use p384::pkcs8::DecodePublicKey as _;
    const END: &str = "-----END PUBLIC KEY-----";
    let mut keys = Vec::new();
    for block in pem
        .split_inclusive(END)
        .filter(|part| !part.trim().is_empty())
    {
        let block = block.trim();
        ensure!(
            keys.len() < MAX_TRUST_KEYS
                && block.starts_with("-----BEGIN PUBLIC KEY-----")
                && block.ends_with(END),
            "invalid release trust key bundle"
        );
        let key = match p256::ecdsa::VerifyingKey::from_public_key_pem(block) {
            Ok(key) => TrustedKey::P256(key),
            Err(_) => TrustedKey::P384(
                p384::ecdsa::VerifyingKey::from_public_key_pem(block)
                    .context("release trust key must use P256 or P384")?,
            ),
        };
        keys.push(key);
    }
    ensure!(!keys.is_empty(), "release trust key bundle is empty");
    Ok(keys)
}

impl TrustedKey {
    fn verifies(&self, payload: &[u8], signature: &[u8]) -> bool {
        use p256::ecdsa::signature::Verifier as _;
        use p384::ecdsa::signature::Verifier as _;
        match self {
            Self::P256(key) => p256::ecdsa::Signature::from_der(signature)
                .is_ok_and(|signature| key.verify(payload, &signature).is_ok()),
            Self::P384(key) => p384::ecdsa::Signature::from_der(signature)
                .is_ok_and(|signature| key.verify(payload, &signature).is_ok()),
        }
    }
}

/// Authenticate the exact payload before choosing its release protocol.
pub(crate) fn verify_payload(bytes: &[u8], public_key_pem: &str) -> Result<Vec<u8>> {
    use anyhow::{Context, ensure};
    use base64::{Engine, engine::general_purpose::STANDARD};
    ensure!(
        bytes.len() <= MAX_MANIFEST_BYTES,
        "release envelope is too large"
    );
    ensure!(
        public_key_pem.len() <= 16384,
        "release trust key is too large"
    );
    let envelope: super::model::SignedEnvelope =
        serde_json::from_slice(bytes).context("invalid release envelope")?;
    ensure!(
        envelope.schema_version == 1 && super::model::identifier(&envelope.key_id),
        "unsupported release envelope"
    );
    ensure!(
        envelope.payload.len() <= MAX_MANIFEST_BYTES
            && envelope.signature.len() <= MAX_SIGNATURE_BASE64,
        "invalid signed release size"
    );
    let payload = STANDARD
        .decode(envelope.payload)
        .context("invalid release payload encoding")?;
    let signature = STANDARD
        .decode(envelope.signature)
        .context("invalid signature encoding")?;
    let keys = trusted_keys(public_key_pem)?;
    ensure!(
        keys.iter().any(|key| key.verifies(&payload, &signature)),
        "release signature verification failed"
    );
    Ok(payload)
}

/// Verify new release input with the active P-384 authority only.
/// Legacy keys remain available solely for retained, locally authenticated history.
pub(crate) fn verify_active_payload(bytes: &[u8], public_key_pem: &str) -> Result<Vec<u8>> {
    use anyhow::ensure;
    use p384::pkcs8::{EncodePublicKey, LineEnding};
    let mut active = String::new();
    for key in trusted_keys(public_key_pem)? {
        if let TrustedKey::P384(key) = key {
            active.push_str(&key.to_public_key_pem(LineEnding::LF)?);
        }
    }
    ensure!(!active.is_empty(), "active release trust requires P384");
    verify_payload(bytes, &active)
}

pub(crate) fn verify_active_envelope(bytes: &[u8], pem: &str) -> Result<ReleaseManifest> {
    let payload = verify_active_payload(bytes, pem)?;
    let release: ReleaseManifest =
        serde_json::from_slice(&payload).context("invalid verified release payload")?;
    release.validate()?;
    Ok(release)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use p256::{
        ecdsa::{Signature, SigningKey, signature::Signer},
        pkcs8::{EncodePublicKey, LineEnding},
    };
    use serde_json::json;
    pub(super) fn signed() -> (Vec<u8>, String) {
        let key = SigningKey::from_bytes((&[7u8; 32]).into()).expect("fixture signing key");
        let pem = key
            .verifying_key()
            .to_public_key_pem(LineEnding::LF)
            .expect("fixture public key");
        let payload=serde_json::to_vec(&json!({"schema_version":1,"generation":1,"release_id":"r1","system_version":"0.1.12","platform":"linux-x86_64","catalog":{"uri":"gs://system-test-system-artifacts/r1/catalog.json","sha256":"a".repeat(64),"bytes":12},"artifacts":{"studio":{"kind":"application","version":"0.1.12","uri":"gs://system-test-system-artifacts/r1/studio.tar.gz","sha256":"b".repeat(64),"bytes":100,"source_commit":"c".repeat(40)}},"compatibility":{"host_protocol_min":1,"host_protocol_max":1,"backward_compatible":true,"store_schema_ranges":{},"authored_owner_revision":null}})).expect("payload");
        let signature: Signature = key.sign(&payload);
        let bytes=serde_json::to_vec(&json!({"schema_version":1,"key_id":"test-key","payload":STANDARD.encode(payload),"signature":STANDARD.encode(signature.to_der().as_bytes())})).expect("envelope");
        (bytes, pem)
    }
    #[test]
    fn accepts_exact_signed_bytes() {
        let (bytes, pem) = signed();
        assert_eq!(
            verify_envelope(&bytes, &pem)
                .expect("verified release")
                .release_id,
            "r1"
        );
    }
    #[test]
    fn rejects_tampering_wrong_key_and_unsigned_data() {
        let (bytes, pem) = signed();
        let mut value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        value["payload"] = STANDARD.encode(b"{}").into();
        assert!(verify_envelope(&serde_json::to_vec(&value).expect("json"), &pem).is_err());
        let other = SigningKey::from_bytes((&[8u8; 32]).into())
            .expect("fixture")
            .verifying_key()
            .to_public_key_pem(LineEnding::LF)
            .expect("pem");
        assert!(verify_envelope(&bytes, &other).is_err());
        assert!(verify_envelope(b"{}", &pem).is_err());
    }
    #[test]
    fn rejects_oversize_and_unknown_envelope_fields() {
        let (bytes, pem) = signed();
        let mut value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        value["unsignedOverride"] = true.into();
        assert!(verify_envelope(&serde_json::to_vec(&value).expect("json"), &pem).is_err());
        assert!(verify_envelope(&vec![b' '; MAX_MANIFEST_BYTES + 1], &pem).is_err());
    }

    #[test]
    fn accepts_p384_and_legacy_signatures_from_the_same_trusted_bundle() {
        use p384::ecdsa::signature::Signer as _;
        use p384::ecdsa::{Signature as P384Signature, SigningKey as P384SigningKey};
        use p384::pkcs8::EncodePublicKey as _;
        let (legacy, legacy_pem) = signed();
        let key = P384SigningKey::from_bytes((&[9u8; 48]).into()).expect("fixture key");
        let pem = key
            .verifying_key()
            .to_public_key_pem(p384::pkcs8::LineEnding::LF)
            .expect("fixture public key");
        let payload = b"exact release payload";
        let signature: P384Signature = key.sign(payload);
        let bytes = serde_json::to_vec(&json!({"schema_version":1,"key_id":"test-p384",
            "payload":STANDARD.encode(payload),"signature":STANDARD.encode(signature.to_der().as_bytes())}))
            .expect("fixture envelope");
        let bundle = format!("{legacy_pem}{pem}");
        assert_eq!(
            verify_payload(&bytes, &bundle).expect("P384 signature"),
            payload
        );
        assert!(verify_envelope(&legacy, &bundle).is_ok());
        assert!(verify_payload(&bytes, &legacy_pem).is_err());
        assert!(verify_envelope(&legacy, &pem).is_err());
        let mut tampered: serde_json::Value = serde_json::from_slice(&bytes).expect("envelope");
        tampered["payload"] = STANDARD.encode(b"changed payload").into();
        assert!(
            verify_payload(&serde_json::to_vec(&tampered).expect("envelope"), &bundle).is_err()
        );
    }

    #[test]
    fn rejects_malformed_or_oversized_trust_bundles_before_accepting_a_signature() {
        let (bytes, pem) = signed();
        for bundle in [
            String::new(),
            format!("junk{pem}"),
            format!("{pem}junk"),
            format!("{pem}-----BEGIN PUBLIC KEY-----\nbad\n-----END PUBLIC KEY-----"),
            format!(
                "{pem}-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEA11qYAYKxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo=\n-----END PUBLIC KEY-----"
            ),
            pem.repeat(MAX_TRUST_KEYS + 1),
        ] {
            assert!(
                verify_envelope(&bytes, &bundle).is_err(),
                "accepted invalid bundle"
            );
        }
        assert!(verify_envelope(&bytes, &pem.repeat(MAX_TRUST_KEYS)).is_ok());
    }

    #[test]
    fn release_authorities_remain_separate_during_rotation() {
        let general = include_str!("../../../../distribution/native/release-public-key.pem");
        let standalone =
            include_str!("../../../../distribution/native/standalone-release-public-key.pem");
        // Each authority has its own key limit. A concatenated bundle can
        // exceed that limit while each individual authority is valid.
        let standalone_keys = trusted_keys(standalone).expect("valid Standalone authority");
        for key in trusted_keys(general).expect("valid general authority") {
            assert!(!standalone_keys.contains(&key), "shared release authority");
        }
        assert_eq!(super::super::portable::PUBLIC_KEY, general);
    }

    #[test]
    fn first_trust_key_is_the_anchor_that_pre_rotation_bootstraps_compare() {
        use sha2::{Digest, Sha256};
        let general = include_str!("../../../../distribution/native/release-public-key.pem");
        let anchor = first_trust_key(general).expect("compiled trust bundle");
        // SHA-256 of release-public-key.pem as compiled before P-384 rotation began.
        assert_eq!(
            format!("{:x}", Sha256::digest(anchor)),
            "9d4665a8c4032c278c6e77871779c52e610cf32dc2f8e3b16e2519f7f19dc1d0"
        );
        assert!(trusted_subset(anchor, general).expect("anchor is in the bundle"));
        assert!(first_trust_key("").is_err());
        assert!(first_trust_key("-----END PUBLIC KEY-----\n").is_err());
    }
    #[test]
    fn active_authority_rejects_legacy_signatures_while_history_remains_verifiable() {
        use p384::ecdsa::signature::Signer as _;
        use p384::ecdsa::{Signature as P384Signature, SigningKey as P384SigningKey};
        use p384::pkcs8::EncodePublicKey as _;
        let (historical, legacy) = signed();
        let key = P384SigningKey::from_bytes((&[19u8; 48]).into()).expect("fixture key");
        let active = key
            .verifying_key()
            .to_public_key_pem(p384::pkcs8::LineEnding::LF)
            .expect("fixture public key");
        let bundle = format!("{legacy}{active}");
        let envelope: serde_json::Value = serde_json::from_slice(&historical).expect("envelope");
        let payload = STANDARD
            .decode(envelope["payload"].as_str().expect("payload"))
            .expect("base64");
        let signature: P384Signature = key.sign(&payload);
        let current = serde_json::to_vec(&json!({"schema_version":1,"key_id":"current",
            "payload":STANDARD.encode(&payload),"signature":STANDARD.encode(signature.to_der().as_bytes())}))
            .expect("current envelope");
        assert!(verify_active_envelope(&current, &bundle).is_ok());
        assert!(verify_active_envelope(&historical, &bundle).is_err());
        assert!(verify_active_payload(&historical, &legacy).is_err());
        assert!(verify_envelope(&historical, &bundle).is_ok());
    }
}
