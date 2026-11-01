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

/// Authenticate the exact payload before choosing its release protocol.
pub(crate) fn verify_payload(bytes: &[u8], public_key_pem: &str) -> Result<Vec<u8>> {
    use anyhow::{Context, ensure};
    use base64::{Engine, engine::general_purpose::STANDARD};
    use p256::{
        ecdsa::{Signature, VerifyingKey, signature::Verifier},
        pkcs8::DecodePublicKey,
    };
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
        envelope.payload.len() <= MAX_MANIFEST_BYTES && envelope.signature.len() <= 128,
        "invalid signed release size"
    );
    let payload = STANDARD
        .decode(envelope.payload)
        .context("invalid release payload encoding")?;
    let signature = Signature::from_der(
        &STANDARD
            .decode(envelope.signature)
            .context("invalid signature encoding")?,
    )
    .context("invalid release signature")?;
    let key = VerifyingKey::from_public_key_pem(public_key_pem)
        .context("invalid baked release trust key")?;
    key.verify(&payload, &signature)
        .context("release signature verification failed")?;
    Ok(payload)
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
}
