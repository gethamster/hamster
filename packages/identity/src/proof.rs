//! Short-lived session context signed by a delegated, issuer-scoped principal.
//! A receiver pins both the public key and principal independently of the token.
use crate::{Error, Principal};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::{
    hkdf,
    rand::{SecureRandom, SystemRandom},
    signature::{Ed25519KeyPair, KeyPair},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

const TYPE: &str = "system-session+jwt";
const LIFETIME: u64 = 60;
/// Signer and verifier run on different clocks (Studio on the host, the agent in a
/// sandbox guest). A guest that has just booted sets its clock from a whole-second RTC
/// and can briefly trail the host; a proof issued "in the future" by that much is
/// still accepted.
const CLOCK_SKEW: u64 = 5;

/// Directional key material. Never send a session-signing key to its receiver.
pub struct SigningKey {
    seed: [u8; 32],
    pair: Ed25519KeyPair,
}

struct SeedLength;
impl hkdf::KeyType for SeedLength {
    fn len(&self) -> usize {
        32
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
    /// Derive one direction's key from private installation or generation material.
    ///
    /// # Errors
    /// Rejects short private material or an empty direction.
    pub fn derive(secret: &str, direction: &str) -> Result<Self, Error> {
        if secret.len() < 32 || direction.is_empty() || direction.len() > 128 {
            return Err(Error::InvalidTrust);
        }
        let salt = hkdf::Salt::new(hkdf::HKDF_SHA256, b"system-session-proof:v1");
        let prk = salt.extract(secret.as_bytes());
        let info = [direction.as_bytes()];
        let mut seed = [0; 32];
        prk.expand(&info, SeedLength)
            .map_err(|_| Error::InvalidTrust)?
            .fill(&mut seed)
            .map_err(|_| Error::InvalidTrust)?;
        Self::from_bytes(seed)
    }

    fn from_bytes(seed: [u8; 32]) -> Result<Self, Error> {
        let pair = Ed25519KeyPair::from_seed_unchecked(&seed).map_err(|_| Error::InvalidTrust)?;
        Ok(Self { seed, pair })
    }

    /// Read a scoped signing seed provided over the authenticated provisioning path.
    ///
    /// # Errors
    /// Rejects malformed or incorrectly sized keys.
    pub fn from_encoded(encoded: &str) -> Result<Self, Error> {
        let seed: [u8; 32] = URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|_| Error::InvalidTrust)?
            .try_into()
            .map_err(|_| Error::InvalidTrust)?;
        Self::from_bytes(seed)
    }

    /// Export only to the principal that signs in this direction.
    pub fn encoded_seed(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.seed)
    }

    /// Public verification key safe to distribute to this direction's receiver.
    pub fn public_key(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.pair.public_key().as_ref())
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
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"EdDSA","typ":"system-session+jwt"}"#);
        let payload =
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).map_err(|_| Error::InvalidToken)?);
        let message = format!("{header}.{payload}");
        let signature = URL_SAFE_NO_PAD.encode(self.pair.sign(message.as_bytes()).as_ref());
        Ok(format!("{message}.{signature}"))
    }
}

/// Verify a session proof against pinned public material and a canonical signer.
/// The resource owner must still enforce the context's current grant and generation.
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
    if header.alg != jsonwebtoken::Algorithm::EdDSA || header.typ.as_deref() != Some(TYPE) {
        return Err(Error::InvalidToken);
    }
    let public: [u8; 32] = URL_SAFE_NO_PAD
        .decode(public_key)
        .map_err(|_| Error::InvalidTrust)?
        .try_into()
        .map_err(|_| Error::InvalidTrust)?;
    let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::EdDSA);
    validation.set_issuer(&[principal.issuer()]);
    validation.set_audience(&[audience]);
    validation.sub = Some(principal.subject().into());
    validation.set_required_spec_claims(&["iss", "sub", "aud", "iat", "exp", "jti"]);
    validation.validate_exp = false;
    validation.validate_nbf = false;
    validation.leeway = 0;
    let claims = jsonwebtoken::decode::<Claims<T>>(
        token,
        &jsonwebtoken::DecodingKey::from_ed_der(&public),
        &validation,
    )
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn directional_proofs_pin_principals_audiences_and_lifetime() {
        let principal = Principal::new("https://identity.example", "agent-1").unwrap();
        let signer = SigningKey::derive(&"a".repeat(64), "agent-to-system").unwrap();
        let other = SigningKey::derive(&"a".repeat(64), "system-to-agent").unwrap();
        assert_eq!(
            signer.encoded_seed(),
            "HsdYH01bxIw5q9Rau3RjCWUtQLT-v-UZEb7B3AW0xRs"
        );
        assert_eq!(
            other.public_key(),
            "uuem2cjfiViMXPMTWz0htskC5C6kFdr2KiNM1c9KL0k"
        );
        let token = signer.sign(&principal, "callback", "context", 100).unwrap();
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
}
