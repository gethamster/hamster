//! Short-lived session context signed by a delegated, issuer-scoped principal.
//! A receiver pins both the public key and principal independently of the token.
use crate::{Error, Principal};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use p384::ecdsa::signature::Signer;
use ring::{
    hkdf,
    rand::{SecureRandom, SystemRandom},
    signature::{Ed25519KeyPair, KeyPair},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

const TYPE: &str = "system-session+jwt";
const LIFETIME: u64 = 60;
const P384_KEY_PREFIX: &str = "p384:";
/// Signer and verifier run on different clocks (Studio on the host, the agent in a
/// sandbox guest). A guest that has just booted sets its clock from a whole-second RTC
/// and can briefly trail the host; a proof issued "in the future" by that much is
/// still accepted.
const CLOCK_SKEW: u64 = 5;

/// Directional key material. Never send a session-signing key to its receiver.
pub struct SigningKey {
    encoded: String,
    pair: SigningPair,
}

enum SigningPair {
    P384(p384::ecdsa::SigningKey),
    Legacy(Ed25519KeyPair),
}

struct SeedLength;
impl hkdf::KeyType for SeedLength {
    fn len(&self) -> usize {
        48
    }
}

#[derive(Serialize, Deserialize)]
struct Claims<T> {
    iss: String,
    sub: String,
    aud: String,
    iat: u64,
    exp: u64,
    jti: String,
    context: T,
}

impl SigningKey {
    /// Derive a P-384 proof key without changing the retained symmetric root.
    ///
    /// The tag selects only this derivation domain. Callers keep the original
    /// root for encryption and other independently derived credentials.
    ///
    /// # Errors
    /// Rejects short private material, an invalid direction or invalid scalars.
    pub fn derive_p384(secret: &str, direction: &str) -> Result<Self, Error> {
        if secret.starts_with(P384_KEY_PREFIX) {
            Self::derive(secret, direction)
        } else {
            Self::derive(&format!("{P384_KEY_PREFIX}{secret}"), direction)
        }
    }

    /// Derive one direction's key from private installation or generation material.
    /// A `p384:` root selects P-384; unversioned roots retain their existing Ed25519 keys
    /// until the provisioner rotates that generation.
    ///
    /// # Errors
    /// Rejects short private material or an empty direction.
    pub fn derive(secret: &str, direction: &str) -> Result<Self, Error> {
        if secret.len() < 32 || direction.is_empty() || direction.len() > 128 {
            return Err(Error::InvalidTrust);
        }
        let Some(secret) = secret.strip_prefix(P384_KEY_PREFIX) else {
            let salt = hkdf::Salt::new(hkdf::HKDF_SHA256, b"system-session-proof:v1");
            let prk = salt.extract(secret.as_bytes());
            let info = [direction.as_bytes()];
            struct LegacySeedLength;
            impl hkdf::KeyType for LegacySeedLength {
                fn len(&self) -> usize {
                    32
                }
            }
            let mut seed = [0; 32];
            prk.expand(&info, LegacySeedLength)
                .map_err(|_| Error::InvalidTrust)?
                .fill(&mut seed)
                .map_err(|_| Error::InvalidTrust)?;
            return Self::from_encoded(&URL_SAFE_NO_PAD.encode(seed));
        };
        if secret.len() < 32 {
            return Err(Error::InvalidTrust);
        }
        let salt = hkdf::Salt::new(hkdf::HKDF_SHA384, b"system-session-proof:p384:v2");
        let prk = salt.extract(secret.as_bytes());
        let info = [direction.as_bytes()];
        let mut seed = [0; 48];
        prk.expand(&info, SeedLength)
            .map_err(|_| Error::InvalidTrust)?
            .fill(&mut seed)
            .map_err(|_| Error::InvalidTrust)?;
        Self::from_p384_bytes(&seed)
    }

    fn from_p384_bytes(seed: &[u8]) -> Result<Self, Error> {
        let pair = p384::ecdsa::SigningKey::from_slice(seed).map_err(|_| Error::InvalidTrust)?;
        Ok(Self {
            encoded: format!("{P384_KEY_PREFIX}{}", URL_SAFE_NO_PAD.encode(seed)),
            pair: SigningPair::P384(pair),
        })
    }

    /// Read a scoped signing key provided over the authenticated provisioning path.
    /// New keys use a tagged P-384 scalar; legacy seeds remain readable during rotation.
    ///
    /// # Errors
    /// Rejects malformed or incorrectly sized keys.
    pub fn from_encoded(encoded: &str) -> Result<Self, Error> {
        if let Some(seed) = encoded.strip_prefix(P384_KEY_PREFIX) {
            if seed.len() != 64 {
                return Err(Error::InvalidTrust);
            }
            return Self::from_p384_bytes(
                &URL_SAFE_NO_PAD
                    .decode(seed)
                    .map_err(|_| Error::InvalidTrust)?,
            );
        }
        if encoded.len() != 43 {
            return Err(Error::InvalidTrust);
        }
        let seed: [u8; 32] = URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|_| Error::InvalidTrust)?
            .try_into()
            .map_err(|_| Error::InvalidTrust)?;
        let pair = Ed25519KeyPair::from_seed_unchecked(&seed).map_err(|_| Error::InvalidTrust)?;
        Ok(Self {
            encoded: encoded.into(),
            pair: SigningPair::Legacy(pair),
        })
    }

    /// Export only to the principal that signs in this direction.
    pub fn encoded_seed(&self) -> String {
        self.encoded.clone()
    }

    /// Public verification key safe to distribute to this direction's receiver.
    pub fn public_key(&self) -> String {
        match &self.pair {
            SigningPair::P384(pair) => format!(
                "{P384_KEY_PREFIX}{}",
                URL_SAFE_NO_PAD.encode(pair.verifying_key().to_encoded_point(false).as_bytes())
            ),
            SigningPair::Legacy(pair) => URL_SAFE_NO_PAD.encode(pair.public_key().as_ref()),
        }
    }

    /// Sign session context with a canonical principal and an exact audience.
    ///
    /// # Errors
    /// Rejects invalid audiences, clocks, unavailable entropy or unserializable context.
    pub fn sign<T: Serialize>(
        &self,
        principal: &Principal,
        audience: &str,
        context: T,
        now: u64,
    ) -> Result<String, Error> {
        if !crate::identifier(audience) {
            return Err(Error::InvalidTrust);
        }
        let exp = now.checked_add(LIFETIME).ok_or(Error::InvalidTrust)?;
        let mut nonce = [0; 16];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| Error::Unavailable)?;
        let claims = Claims {
            iss: principal.issuer().into(),
            sub: principal.subject().into(),
            aud: audience.into(),
            iat: now,
            exp,
            jti: URL_SAFE_NO_PAD.encode(nonce),
            context,
        };
        let header = URL_SAFE_NO_PAD.encode(match self.pair {
            SigningPair::P384(_) => br#"{"alg":"ES384","typ":"system-session+jwt"}"#.as_slice(),
            SigningPair::Legacy(_) => br#"{"alg":"EdDSA","typ":"system-session+jwt"}"#.as_slice(),
        });
        let payload =
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).map_err(|_| Error::InvalidToken)?);
        let message = format!("{header}.{payload}");
        let signature = match &self.pair {
            SigningPair::P384(pair) => {
                let signature: p384::ecdsa::Signature = pair.sign(message.as_bytes());
                URL_SAFE_NO_PAD.encode(signature.to_bytes())
            }
            SigningPair::Legacy(pair) => {
                URL_SAFE_NO_PAD.encode(pair.sign(message.as_bytes()).as_ref())
            }
        };
        Ok(format!("{message}.{signature}"))
    }
}

/// Verify a session proof against pinned public material and a canonical signer.
/// The resource owner must still enforce the context's current grant and generation.
/// Raw base64url 32-byte keys select EdDSA. A `p384:` prefix followed by a
/// base64url uncompressed SEC1 public point selects ES384; signature verification
/// validates that the point lies on P-384. Neither format permits other algorithms.
///
/// # Errors
/// Rejects wrong keys, principals, audiences, token types, clocks or lifetimes.
pub fn verify<T: DeserializeOwned>(
    token: &str,
    public_key: &str,
    principal: &Principal,
    audience: &str,
    now: u64,
) -> Result<T, Error> {
    if token.len() > 16 * 1024 {
        return Err(Error::InvalidToken);
    }
    let header = jsonwebtoken::decode_header(token).map_err(|_| Error::InvalidToken)?;
    let algorithm = if public_key.starts_with(P384_KEY_PREFIX) {
        jsonwebtoken::Algorithm::ES384
    } else {
        jsonwebtoken::Algorithm::EdDSA
    };
    if header.alg != algorithm || header.typ.as_deref() != Some(TYPE) {
        return Err(Error::InvalidToken);
    }
    let key = verification_key(public_key)?;
    let mut validation = jsonwebtoken::Validation::new(algorithm);
    validation.set_issuer(&[principal.issuer()]);
    validation.set_audience(&[audience]);
    validation.sub = Some(principal.subject().into());
    validation.set_required_spec_claims(&["iss", "sub", "aud", "iat", "exp", "jti"]);
    validation.validate_exp = false;
    validation.validate_nbf = false;
    validation.leeway = 0;
    let claims = jsonwebtoken::decode::<Claims<T>>(token, &key, &validation)
        .map_err(|_| Error::InvalidToken)?
        .claims;
    if claims.iat > now.saturating_add(CLOCK_SKEW)
        || claims.exp <= now
        || claims.exp <= claims.iat
        || claims.exp - claims.iat > LIFETIME
        || claims.jti.len() != 22
    {
        return Err(Error::InvalidToken);
    }
    Ok(claims.context)
}

fn verification_key(encoded: &str) -> Result<jsonwebtoken::DecodingKey, Error> {
    if let Some(point) = encoded.strip_prefix(P384_KEY_PREFIX) {
        if point.len() != 130 {
            return Err(Error::InvalidTrust);
        }
        let public: [u8; 97] = URL_SAFE_NO_PAD
            .decode(point)
            .map_err(|_| Error::InvalidTrust)?
            .try_into()
            .map_err(|_| Error::InvalidTrust)?;
        if public[0] != 4 {
            return Err(Error::InvalidTrust);
        }
        return Ok(jsonwebtoken::DecodingKey::from_ec_der(&public));
    }
    let public: [u8; 32] = URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(|_| Error::InvalidTrust)?
        .try_into()
        .map_err(|_| Error::InvalidTrust)?;
    Ok(jsonwebtoken::DecodingKey::from_ed_der(&public))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn p384_proofs_preserve_the_root_and_reject_legacy_signatures() {
        let root = "a".repeat(64);
        let original = root.clone();
        let current = SigningKey::derive_p384(&root, "agent-to-system").unwrap();
        let tagged = SigningKey::derive(&format!("p384:{root}"), "agent-to-system").unwrap();
        let legacy = SigningKey::derive(&root, "agent-to-system").unwrap();
        assert_eq!(root, original);
        assert_eq!(current.public_key(), tagged.public_key());
        assert_eq!(
            current.encoded_seed(),
            "p384:NQ9mMs0w2psxf34Bd9Jr9yYApOGFzxBcnARUQzK9lIRHttiXkPIFX47-U3icPbly"
        );
        let principal = Principal::new("https://identity.example", "agent-1").unwrap();
        let modern = current
            .sign(&principal, "callback", "context", 100)
            .unwrap();
        let old = legacy.sign(&principal, "callback", "context", 100).unwrap();
        assert!(
            verify::<String>(&modern, &current.public_key(), &principal, "callback", 101).is_ok()
        );
        assert!(
            verify::<String>(&old, &current.public_key(), &principal, "callback", 101).is_err()
        );
        assert!(
            verify::<String>(&modern, &legacy.public_key(), &principal, "callback", 101).is_err()
        );
        assert!(verify::<String>(&old, &legacy.public_key(), &principal, "callback", 101).is_ok());
    }

    #[test]
    fn directional_proofs_pin_principals_audiences_and_lifetime() {
        let principal = Principal::new("https://identity.example", "agent-1").unwrap();
        let signer =
            SigningKey::derive(&format!("p384:{}", "a".repeat(64)), "agent-to-system").unwrap();
        let other =
            SigningKey::derive(&format!("p384:{}", "a".repeat(64)), "system-to-agent").unwrap();
        assert!(signer.encoded_seed().starts_with(P384_KEY_PREFIX));
        assert!(other.public_key().starts_with(P384_KEY_PREFIX));
        assert_eq!(
            other.public_key(),
            "p384:BHoEP37Cbe87JIIpRm_p8ecxWIVho30HTK7RMHlr4bLbPk8bUcdGUJQEVMgOEKgmTJSINHDYIFur9-qEwYl0Zcb12qa5bfCTe4V-6ZxNYtmtxUiNKO0OuH88LG4clX6Gkw"
        );
        assert_eq!(
            SigningKey::derive(&format!("p384:{}", "a".repeat(64)), "agent-to-system")
                .unwrap()
                .encoded_seed(),
            "p384:NQ9mMs0w2psxf34Bd9Jr9yYApOGFzxBcnARUQzK9lIRHttiXkPIFX47-U3icPbly"
        );
        assert_ne!(signer.public_key(), other.public_key());
        assert_eq!(
            signer.public_key(),
            SigningKey::derive(&format!("p384:{}", "a".repeat(64)), "agent-to-system")
                .unwrap()
                .public_key()
        );
        let token = signer.sign(&principal, "callback", "context", 100).unwrap();
        assert_eq!(
            jsonwebtoken::decode_header(&token).unwrap().alg,
            jsonwebtoken::Algorithm::ES384
        );
        assert_eq!(
            verify::<String>(&token, &signer.public_key(), &principal, "callback", 101).unwrap(),
            "context"
        );
        assert!(
            verify::<String>(&token, &other.public_key(), &principal, "callback", 101).is_err()
        );
        let foreign = Principal::new("https://other.example", "agent-1").unwrap();
        assert!(verify::<String>(&token, &signer.public_key(), &foreign, "callback", 101).is_err());
        assert!(
            verify::<String>(&token, &signer.public_key(), &principal, "session", 101).is_err()
        );
        assert!(verify::<String>(&token, &signer.public_key(), &principal, "callback", 99).is_ok());
        for now in [94, 160] {
            assert!(
                verify::<String>(&token, &signer.public_key(), &principal, "callback", now)
                    .is_err()
            );
        }
        let restored = SigningKey::from_encoded(&signer.encoded_seed()).unwrap();
        assert_eq!(restored.public_key(), signer.public_key());
    }

    #[test]
    fn unrotated_roots_preserve_existing_key_identity() {
        let key = SigningKey::derive(&"a".repeat(64), "agent-to-system").unwrap();
        assert_eq!(
            key.encoded_seed(),
            "HsdYH01bxIw5q9Rau3RjCWUtQLT-v-UZEb7B3AW0xRs"
        );
        assert!(SigningKey::derive("p384:short", "agent-to-system").is_err());
    }

    #[test]
    fn private_key_format_rejects_invalid_scalars_and_lengths() {
        for key in [
            "p384:not-base64".to_owned(),
            format!("p384:{}", URL_SAFE_NO_PAD.encode([0; 48])),
            format!("p384:{}", URL_SAFE_NO_PAD.encode([255; 48])),
            format!("p384:{}", URL_SAFE_NO_PAD.encode([1; 32])),
            "unknown:key".to_owned(),
        ] {
            assert!(SigningKey::from_encoded(&key).is_err());
        }
    }

    fn p384_fixture() -> (String, jsonwebtoken::EncodingKey) {
        use ring::signature::{ECDSA_P384_SHA384_FIXED_SIGNING, EcdsaKeyPair};
        let document =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P384_SHA384_FIXED_SIGNING, &SystemRandom::new())
                .unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(
            &ECDSA_P384_SHA384_FIXED_SIGNING,
            document.as_ref(),
            &SystemRandom::new(),
        )
        .unwrap();
        (
            format!(
                "{P384_KEY_PREFIX}{}",
                URL_SAFE_NO_PAD.encode(pair.public_key().as_ref())
            ),
            jsonwebtoken::EncodingKey::from_ec_der(document.as_ref()),
        )
    }

    fn p384_claims() -> serde_json::Value {
        serde_json::json!({
            "iss": "https://identity.example", "sub": "agent-1", "aud": "callback",
            "iat": 100, "exp": 160, "jti": "abcdefghijklmnopqrstuv",
            "context": {"capability": "test", "generation": 3}
        })
    }

    fn p384_token(key: &jsonwebtoken::EncodingKey, claims: &serde_json::Value) -> String {
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::ES384);
        header.typ = Some(TYPE.into());
        jsonwebtoken::encode(&header, claims, key).unwrap()
    }

    #[test]
    fn tagged_p384_proofs_preserve_claim_and_lifetime_checks() {
        let principal = Principal::new("https://identity.example", "agent-1").unwrap();
        let (public, key) = p384_fixture();
        let claims = p384_claims();
        let token = p384_token(&key, &claims);
        assert_eq!(
            verify::<serde_json::Value>(&token, &public, &principal, "callback", 101).unwrap(),
            claims["context"]
        );
        assert!(verify::<serde_json::Value>(&token, &public, &principal, "callback", 99).is_ok());
        for now in [94, 160] {
            assert!(
                verify::<serde_json::Value>(&token, &public, &principal, "callback", now).is_err()
            );
        }
        for (field, value) in [
            ("iss", serde_json::json!("https://other.example")),
            ("sub", serde_json::json!("agent-2")),
            ("aud", serde_json::json!("another-audience")),
            ("iat", serde_json::json!(107)),
            ("exp", serde_json::json!(161)),
            ("exp", serde_json::json!(100)),
            ("jti", serde_json::json!("short")),
        ] {
            let mut invalid = claims.clone();
            invalid[field] = value;
            assert!(
                verify::<serde_json::Value>(
                    &p384_token(&key, &invalid),
                    &public,
                    &principal,
                    "callback",
                    101
                )
                .is_err(),
                "{field}"
            );
        }
        for field in ["iss", "sub", "aud", "iat", "exp", "jti", "context"] {
            let mut invalid = claims.clone();
            invalid.as_object_mut().unwrap().remove(field);
            assert!(
                verify::<serde_json::Value>(
                    &p384_token(&key, &invalid),
                    &public,
                    &principal,
                    "callback",
                    101
                )
                .is_err(),
                "missing {field}"
            );
        }
        let mut oversized = claims;
        oversized["context"] = serde_json::json!("x".repeat(16 * 1024));
        assert!(
            verify::<serde_json::Value>(
                &p384_token(&key, &oversized),
                &public,
                &principal,
                "callback",
                101
            )
            .is_err()
        );
    }

    #[test]
    fn tagged_p384_rejects_key_and_algorithm_confusion() {
        let principal = Principal::new("https://identity.example", "agent-1").unwrap();
        let (public, key) = p384_fixture();
        let claims = p384_claims();
        let token = p384_token(&key, &claims);
        let (other, _) = p384_fixture();
        let legacy =
            SigningKey::from_encoded("HsdYH01bxIw5q9Rau3RjCWUtQLT-v-UZEb7B3AW0xRs").unwrap();
        let mut off_curve = [0; 97];
        off_curve[0] = 4;
        let malformed = [
            other,
            public.trim_start_matches(P384_KEY_PREFIX).to_owned(),
            format!("{P384_KEY_PREFIX}{}", legacy.public_key()),
            format!("{P384_KEY_PREFIX}{}", URL_SAFE_NO_PAD.encode([2; 49])),
            format!("{P384_KEY_PREFIX}{}", URL_SAFE_NO_PAD.encode([2; 97])),
            format!("{P384_KEY_PREFIX}{}", URL_SAFE_NO_PAD.encode(off_curve)),
            "p384:not-base64".into(),
            "unknown:key".into(),
            legacy.public_key(),
        ];
        for key in malformed {
            assert!(
                verify::<serde_json::Value>(&token, &key, &principal, "callback", 101).is_err()
            );
        }
        let old_token = legacy
            .sign(&principal, "callback", claims["context"].clone(), 100)
            .unwrap();
        assert!(
            verify::<serde_json::Value>(&old_token, &public, &principal, "callback", 101).is_err()
        );
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS384);
        header.typ = Some(TYPE.into());
        let hmac = jsonwebtoken::encode(
            &header,
            &claims,
            &jsonwebtoken::EncodingKey::from_secret(public.as_bytes()),
        )
        .unwrap();
        assert!(verify::<serde_json::Value>(&hmac, &public, &principal, "callback", 101).is_err());
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::ES384);
        header.typ = Some("JWT".into());
        let wrong_type = jsonwebtoken::encode(&header, &claims, &key).unwrap();
        assert!(
            verify::<serde_json::Value>(&wrong_type, &public, &principal, "callback", 101).is_err()
        );
    }
}
