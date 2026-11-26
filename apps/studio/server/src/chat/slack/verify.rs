//! Slack request signing, delegated to `adam-channel-slack`
//! (`chat_adapter_slack/webhook.rs`). See
//! <https://docs.slack.dev/authentication/verifying-requests-from-slack>.

/// Slack's own replay window: a request older or newer than this is refused.
pub const MAX_SKEW_SECONDS: i64 = 60 * 5;

/// Why a request was refused. None of these carries the secret or the expected signature.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    MissingHeaders,
    BadTimestamp,
    Stale,
    BadSignature,
}

/// Slack's `v0=<hex>` signature of `body` sent at `timestamp`. `None` when the secret or the
/// body is not UTF-8: adam signs text, and signing a replacement (such as an empty key)
/// would accept a request nobody holding the real secret signed.
pub fn sign(secret: &[u8], timestamp: &str, body: &[u8]) -> Option<String> {
    let secret = std::str::from_utf8(secret).ok().filter(|s| !s.is_empty())?;
    let body = std::str::from_utf8(body).ok()?;
    Some(
        adam_channel_slack::chat_adapter_slack::webhook::sign_slack_request(
            secret, timestamp, body,
        ),
    )
}

/// Accepts a request only when its timestamp is within [`MAX_SKEW_SECONDS`] of `now` and its
/// signature matches `secret`, compared in constant time.
pub fn check(
    secret: &[u8],
    timestamp: Option<&str>,
    signature: Option<&str>,
    body: &[u8],
    now: i64,
) -> Result<(), Refused> {
    let (Some(timestamp), Some(signature)) = (timestamp, signature) else {
        return Err(Refused::MissingHeaders);
    };
    let sent: i64 = timestamp.parse().map_err(|_| Refused::BadTimestamp)?;
    // abs_diff: a hostile timestamp near i64::MIN cannot overflow.
    if now.abs_diff(sent) > MAX_SKEW_SECONDS.unsigned_abs() {
        return Err(Refused::Stale);
    }
    let Some(expected) = sign(secret, timestamp, body) else {
        return Err(Refused::BadSignature);
    };
    if bool::from(expected.as_bytes().ct_eq(signature.as_bytes())) {
        Ok(())
    } else {
        Err(Refused::BadSignature)
    }
}

use subtle::ConstantTimeEq;

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &[u8] = b"8f742231b10e8888abcd99yyyzzz85a5";
    const NOW: i64 = 1_531_420_618;
    const BODY: &[u8] = b"token=xyzz0WbapA4vBCDEFasx0q6G&team_id=T1DC2JH3J&team_domain=testteamnow&channel_id=G8PSS9T3V&channel_name=foobar&user_id=U2CERLKJA&user_name=roadrunner&command=%2Fwebhook-collect&text=&response_url=https%3A%2F%2Fhooks.slack.com%2Fcommands%2FT1DC2JH3J%2F397700885554%2F96rGlfmibIGlgcZRskXaIFfN&trigger_id=398738663015.47445629121.803a0bc887a14d10d2c447fce8b6703c";

    #[test]
    fn matches_slacks_documented_example() {
        assert_eq!(
            sign(SECRET, "1531420618", BODY).as_deref(),
            Some("v0=a2114d57b48eac39b9ad189dd8316235a7b4a8d21a10bd27519666489c69b503")
        );
        assert_eq!(
            check(
                SECRET,
                Some("1531420618"),
                sign(SECRET, "1531420618", BODY).as_deref(),
                BODY,
                NOW
            ),
            Ok(())
        );
    }

    #[test]
    fn refuses_wrong_missing_stale_and_garbled() {
        let good = sign(SECRET, "1531420618", BODY).unwrap();
        assert_eq!(
            check(b"other", Some("1531420618"), Some(&good), BODY, NOW),
            Err(Refused::BadSignature)
        );
        assert_eq!(
            check(SECRET, Some("1531420618"), Some(&good), b"tampered", NOW),
            Err(Refused::BadSignature)
        );
        assert_eq!(
            check(SECRET, None, Some(&good), BODY, NOW),
            Err(Refused::MissingHeaders)
        );
        assert_eq!(
            check(SECRET, Some("1531420618"), None, BODY, NOW),
            Err(Refused::MissingHeaders)
        );
        assert_eq!(
            check(SECRET, Some("soon"), Some(&good), BODY, NOW),
            Err(Refused::BadTimestamp)
        );
        assert_eq!(
            check(
                SECRET,
                Some("1531420618"),
                Some(&good),
                BODY,
                NOW + MAX_SKEW_SECONDS + 1
            ),
            Err(Refused::Stale)
        );
        assert_eq!(
            check(
                SECRET,
                Some("1531420618"),
                Some(&good),
                BODY,
                NOW + MAX_SKEW_SECONDS
            ),
            Ok(())
        );
    }

    #[test]
    fn refuses_a_secret_or_body_that_is_not_text() {
        // Signed with an empty key, which a non-UTF-8 secret must never stand in for.
        let empty_key = {
            use hmac::{Hmac, Mac};
            let mut mac = Hmac::<sha2::Sha256>::new_from_slice(b"").unwrap();
            mac.update(b"v0:1531420618:");
            mac.update(BODY);
            format!("v0={}", hex::encode(mac.finalize().into_bytes()))
        };
        assert_eq!(sign(b"\xff\xfe", "1531420618", BODY), None);
        assert_eq!(sign(b"", "1531420618", BODY), None);
        assert_eq!(
            check(b"\xff\xfe", Some("1531420618"), Some(&empty_key), BODY, NOW),
            Err(Refused::BadSignature)
        );
        assert_eq!(sign(SECRET, "1531420618", b"\xff"), None);
    }
}
