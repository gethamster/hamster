//! The wording of the email that invites an existing identity account.
//!
//! The identity service sends no email of its own kind for an account that can already sign in:
//! its invite code refuses such an account, and its email verification message would add a
//! meaningless code and a "verify" subject, and is also the message signup uses. The one
//! message Studio never uses for anything else is the passkey registration link. Studio asks
//! for that link with its own join URL, and writes this text for that message type, so the
//! mail reads as an invitation. The registration code the identity service attaches is never
//! used. Message text is per message type and language, not per send, so it cannot name the
//! workspace or the inviter; the join page shows them.
use super::identity::ZitadelClient;
use super::*;
use reqwest::Method as HttpMethod;
use std::{collections::HashSet, sync::Mutex};

/// The identity service's name for the passkey registration message type.
const MESSAGE_TYPE: &str = "passwordless_registration";
/// Instances whose text this process has already written.
static WRITTEN: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// The text fields of the invitation, for an instance that calls itself `name`.
pub(super) fn invitation_text(name: &str) -> Value {
    json!({
        "title": format!("Join your team in {name}"),
        "preHeader": "Select Join to accept your invitation.",
        "subject": format!("You are invited to join a workspace in {name}"),
        "greeting": "Hello {{.DisplayName}},",
        "text": format!(
            "A member of your team invited you to join a workspace in {name}. \
             Select Join to accept. The link works for 7 days and for one person only. \
             If you did not expect this invitation, ignore this email."
        ),
        "buttonText": "Join",
    })
}

/// Make the passkey registration message read as the invitation, once per process and
/// instance. Fields the identity service keeps beside these (the footer) stay as they are.
pub(super) async fn ensure_text(z: &ZitadelClient, name: &str) -> AppResult<()> {
    let key = format!("{}|{name}", z.config.issuer);
    if WRITTEN
        .lock()
        .map_err(|_| AppError::Unavailable("Invitation text is unavailable.".into()))?
        .get_or_insert_default()
        .contains(&key)
    {
        return Ok(());
    }
    let languages = z
        .request(HttpMethod::GET, "/admin/v1/languages", None)
        .await?;
    let languages = languages["languages"]
        .as_array()
        .ok_or_else(|| AppError::Unavailable("Invitation text is unavailable.".into()))?;
    for language in languages.iter().filter_map(Value::as_str) {
        write_language(z, name, language).await?;
    }
    WRITTEN
        .lock()
        .map_err(|_| AppError::Unavailable("Invitation text is unavailable.".into()))?
        .get_or_insert_default()
        .insert(key);
    Ok(())
}

async fn write_language(z: &ZitadelClient, name: &str, language: &str) -> AppResult<()> {
    if language.is_empty()
        || language.len() > 32
        || !language
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return Err(AppError::Unavailable(
            "Invitation text is unavailable.".into(),
        ));
    }
    let path = format!("/admin/v1/text/message/{MESSAGE_TYPE}/{language}");
    let current = z.request(HttpMethod::GET, &path, None).await?;
    let mut fields = current["customText"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let wanted = invitation_text(name);
    let changed =
        wanted
            .as_object()
            .into_iter()
            .flatten()
            .fold(false, |changed, (field, value)| {
                let differs = fields.get(field) != Some(value);
                fields.insert(field.clone(), value.clone());
                changed || differs
            });
    if changed {
        z.request(HttpMethod::PUT, &path, Some(Value::Object(fields)))
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::invitation_text;

    #[test]
    fn invitation_reads_as_an_invitation_without_a_code() {
        let text = invitation_text("Studio").to_string();
        assert!(text.contains("invited to join a workspace in Studio"));
        assert!(text.contains("\"buttonText\":\"Join\""));
        assert!(text.contains("7 days"));
        for forbidden in ["{{.Code}}", "erify", "code"] {
            assert!(!text.contains(forbidden), "{forbidden}");
        }
    }
}
