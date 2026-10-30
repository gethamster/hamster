//! Organization-owned email transport. Reading a mailbox never grants sender authority.
use anyhow::{Context, ensure};
use lettre::{
    AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor, message::Mailbox,
    transport::smtp::authentication::Credentials,
};
use mailparse::{MailHeaderMap, ParsedMail};
use serde::{Deserialize, Serialize};

const MAX_BODY: usize = 256 * 1024;
// Match the owning broker admission limit, including whitespace-only input.
const MAX_TEXT: usize = 64000;

#[derive(Clone)]
pub struct EmailConfig {
    pub connection_id: String,
    pub imap_host: String,
    pub imap_port: u16,
    imap_starttls: bool,
    pub inbox: String,
    pub sent_mailbox: String,
    pub smtp_host: String,
    pub smtp_port: u16,
    smtp_starttls: bool,
    pub username: String,
    password: String,
    pub from: String,
    pub message_domain: String,
    pub trusted_mta: String,
}

impl EmailConfig {
    pub fn from_env() -> anyhow::Result<Option<Self>> {
        let Ok(connection_id) = std::env::var("SYSTEM_EMAIL_CONNECTION_ID") else {
            return Ok(None);
        };
        let required =
            |key| std::env::var(key).with_context(|| format!("Missing email setting {key}"));
        let tls_mode = |key| -> anyhow::Result<bool> {
            match std::env::var(key)
                .unwrap_or_else(|_| "implicit".into())
                .as_str()
            {
                "implicit" => Ok(false),
                "starttls" => Ok(true),
                _ => anyhow::bail!("Email TLS mode must be implicit or starttls"),
            }
        };
        let imap_starttls = tls_mode("SYSTEM_EMAIL_IMAP_TLS")?;
        let smtp_starttls = tls_mode("SYSTEM_EMAIL_SMTP_TLS")?;
        let config = Self {
            connection_id,
            imap_host: required("SYSTEM_EMAIL_IMAP_HOST")?,
            imap_port: std::env::var("SYSTEM_EMAIL_IMAP_PORT")
                .unwrap_or_else(|_| if imap_starttls { "143" } else { "993" }.into())
                .parse()?,
            imap_starttls,
            inbox: std::env::var("SYSTEM_EMAIL_INBOX").unwrap_or_else(|_| "INBOX".into()),
            sent_mailbox: required("SYSTEM_EMAIL_SENT_MAILBOX")?,
            smtp_host: required("SYSTEM_EMAIL_SMTP_HOST")?,
            smtp_port: std::env::var("SYSTEM_EMAIL_SMTP_PORT")
                .unwrap_or_else(|_| if smtp_starttls { "587" } else { "465" }.into())
                .parse()?,
            smtp_starttls,
            username: required("SYSTEM_EMAIL_USERNAME")?,
            password: required("SYSTEM_EMAIL_PASSWORD")?,
            from: required("SYSTEM_EMAIL_FROM")?,
            message_domain: required("SYSTEM_EMAIL_MESSAGE_DOMAIN")?,
            trusted_mta: required("SYSTEM_EMAIL_TRUSTED_MTA")?,
        };
        uuid::Uuid::parse_str(&config.connection_id)?;
        for host in [
            &config.imap_host,
            &config.smtp_host,
            &config.message_domain,
            &config.trusted_mta,
        ] {
            validate_host(host)?;
        }
        ensure!(
            config.imap_port != 0 && config.smtp_port != 0,
            "Invalid email port"
        );
        for value in [&config.inbox, &config.sent_mailbox, &config.username] {
            ensure!(
                !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control),
                "Invalid email setting"
            );
        }
        ensure!(!config.password.is_empty(), "Email credential unavailable");
        config.from.parse::<Mailbox>()?;
        Ok(Some(config))
    }
    pub fn message_id(&self, operation: &str) -> anyhow::Result<String> {
        let id = uuid::Uuid::parse_str(operation)?;
        Ok(format!("<{id}@{}>", self.message_domain))
    }
}

fn validate_host(host: &str) -> anyhow::Result<()> {
    ensure!(
        !host.is_empty()
            && host.len() <= 253
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')),
        "Invalid email hostname"
    );
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InboundEmail {
    pub uid_validity: u32,
    pub uid: u32,
    pub message_id: String,
    pub in_reply_to: Option<String>,
    pub from: String,
    pub subject: String,
    pub body: String,
    pub authenticated_sender: bool,
}

#[derive(Debug)]
pub enum PolledEmail {
    Message(InboundEmail),
    Rejected {
        uid_validity: u32,
        uid: u32,
        reason: &'static str,
    },
}

fn parsed_outcome(bytes: &[u8], validity: u32, uid: u32, trusted_mta: &str) -> PolledEmail {
    match parse(bytes, validity, uid, trusted_mta) {
        Ok(mail) if mail.authenticated_sender => PolledEmail::Message(mail),
        Ok(_) => PolledEmail::Rejected {
            uid_validity: validity,
            uid,
            reason: "sender-authentication",
        },
        Err(_) => PolledEmail::Rejected {
            uid_validity: validity,
            uid,
            reason: "invalid-message",
        },
    }
}

type ImapSession = imap::Session<native_tls::TlsStream<std::net::TcpStream>>;
fn connect(config: &EmailConfig) -> anyhow::Result<ImapSession> {
    use std::net::{TcpStream, ToSocketAddrs};
    let tls = native_tls::TlsConnector::builder().build()?;
    let addresses = (config.imap_host.as_str(), config.imap_port).to_socket_addrs()?;
    let stream = addresses
        .take(4)
        .find_map(|address| {
            TcpStream::connect_timeout(&address, std::time::Duration::from_secs(5)).ok()
        })
        .context("Email IMAP connection failed")?;
    stream.set_read_timeout(Some(std::time::Duration::from_secs(15)))?;
    stream.set_write_timeout(Some(std::time::Duration::from_secs(15)))?;
    let client = if config.imap_starttls {
        let mut client = imap::Client::new(stream);
        client.read_greeting()?;
        client
            .secure(&config.imap_host, &tls)
            .map_err(|_| anyhow::anyhow!("Email IMAP STARTTLS validation failed"))?
    } else {
        let secure = tls
            .connect(&config.imap_host, stream)
            .map_err(|_| anyhow::anyhow!("Email IMAP TLS validation failed"))?;
        let mut client = imap::Client::new(secure);
        client.read_greeting()?;
        client
    };
    client
        .login(&config.username, &config.password)
        .map_err(|_| anyhow::anyhow!("Email IMAP authentication failed"))
}

/// UID cursor belongs in Foundry. Never mark messages read or delete provider data.
pub async fn poll(
    config: EmailConfig,
    previous_validity: Option<u32>,
    after_uid: u32,
) -> anyhow::Result<Vec<PolledEmail>> {
    tokio::task::spawn_blocking(move || {
        let mut session = connect(&config)?;
        let mailbox = session.examine(&config.inbox)?;
        let validity = mailbox
            .uid_validity
            .context("IMAP mailbox has no UIDVALIDITY")?;
        ensure!(
            previous_validity.is_none_or(|v| v == validity),
            "IMAP UIDVALIDITY changed; reconcile the persisted cursor before polling"
        );
        let mut uids: Vec<_> = session
            .uid_search(format!("UID {}:*", after_uid.saturating_add(1)))?
            .into_iter()
            .filter(|uid| *uid > after_uid)
            .collect();
        uids.sort_unstable();
        let mut messages = Vec::new();
        for uid in uids.into_iter().take(50) {
            let size = session
                .uid_fetch(uid.to_string(), "RFC822.SIZE")?
                .iter()
                .next()
                .and_then(|f| f.size)
                .context("Missing email size")?;
            if size as usize > MAX_BODY {
                messages.push(PolledEmail::Rejected {
                    uid_validity: validity,
                    uid,
                    reason: "message-too-large",
                });
                continue;
            }
            let fetches = session.uid_fetch(uid.to_string(), "BODY.PEEK[]")?;
            let bytes = fetches
                .iter()
                .next()
                .and_then(|f| f.body())
                .context("Missing email body")?;
            messages.push(parsed_outcome(bytes, validity, uid, &config.trusted_mta));
        }
        session.logout()?;
        Ok(messages)
    })
    .await?
}

fn parse(
    bytes: &[u8],
    uid_validity: u32,
    uid: u32,
    trusted_mta: &str,
) -> anyhow::Result<InboundEmail> {
    ensure!(bytes.len() <= MAX_BODY, "Email exceeds inbound bound");
    let mail = mailparse::parse_mail(bytes)?;
    let from_headers = mail.headers.get_all_headers("From");
    ensure!(
        from_headers.len() == 1,
        "Email must have exactly one sender"
    );
    let addresses = mailparse::addrparse_header(from_headers[0])?;
    let from = match addresses.as_slice() {
        [mailparse::MailAddr::Single(address)] => address.addr.to_ascii_lowercase(),
        _ => anyhow::bail!("Email sender must be one mailbox"),
    };
    ensure!(
        from.len() <= 300 && !from.chars().any(char::is_control),
        "Invalid email sender"
    );
    let domain = from.rsplit_once('@').context("Invalid email sender")?.1;
    validate_host(domain)?;
    let results = mail.headers.get_all_values("Authentication-Results");
    let trusted: Vec<_> = results
        .iter()
        .filter(|v| {
            v.split(';')
                .next()
                .is_some_and(|id| id.trim().eq_ignore_ascii_case(trusted_mta))
        })
        .collect();
    // The configured receiving MTA MUST strip forged Authentication-Results for its own ID.
    // Ambiguous evidence fails closed. The authority still comes from Foundry's member mapping.
    let authenticated_sender = trusted.len() == 1
        && trusted[0].split(';').any(|clause| {
            let parts: Vec<_> = clause.split_whitespace().collect();
            parts
                .first()
                .is_some_and(|p| p.eq_ignore_ascii_case("dmarc=pass"))
                && parts.iter().any(|p| {
                    p.strip_prefix("header.from=")
                        .is_some_and(|d| d.trim_matches('"').eq_ignore_ascii_case(domain))
                })
        });
    let message_id = mail
        .headers
        .get_first_value("Message-ID")
        .context("Email Message-ID required")?;
    validate_message_id(&message_id)?;
    let in_reply_to = mail.headers.get_first_value("In-Reply-To");
    if let Some(id) = &in_reply_to {
        validate_message_id(id)?;
    }
    let subject = mail.headers.get_first_value("Subject").unwrap_or_default();
    ensure!(
        subject.len() <= 1024 && !subject.chars().any(char::is_control),
        "Invalid email subject"
    );
    let body = plain_text(&mail, 0)?.context("Plain text email required")?;
    ensure!(
        !body.trim().is_empty() && body.len() <= MAX_TEXT,
        "Email text exceeds admission bounds"
    );
    // JSON escaping must also fit the broker's 128KB immutable event envelope.
    ensure!(
        serde_json::to_vec(&body)?.len() <= 120000,
        "Encoded email exceeds admission bounds"
    );
    Ok(InboundEmail {
        uid_validity,
        uid,
        message_id,
        in_reply_to,
        from,
        subject,
        body,
        authenticated_sender,
    })
}

fn plain_text(mail: &ParsedMail<'_>, depth: usize) -> anyhow::Result<Option<String>> {
    ensure!(depth <= 5, "Email nesting exceeds bound");
    if mail.ctype.mimetype == "text/plain" {
        let body = mail.get_body()?;
        ensure!(body.len() <= MAX_BODY, "Decoded email exceeds bound");
        return Ok(Some(body));
    }
    for child in &mail.subparts {
        if let Some(body) = plain_text(child, depth + 1)? {
            return Ok(Some(body));
        }
    }
    Ok(None)
}

fn validate_message_id(id: &str) -> anyhow::Result<()> {
    ensure!(
        id.starts_with('<')
            && id.ends_with('>')
            && id.len() <= 256
            && id.bytes().all(|b| b.is_ascii_graphic())
            && id[1..id.len() - 1].contains('@'),
        "Invalid email correlation identity"
    );
    Ok(())
}

pub async fn send(
    config: &EmailConfig,
    recipient: &str,
    subject: &str,
    body: &str,
    operation: &str,
    reply_to: Option<&str>,
) -> anyhow::Result<String> {
    ensure!(
        body.len() <= MAX_BODY && subject.len() <= 1024 && !subject.chars().any(char::is_control),
        "Email exceeds outbound bounds"
    );
    let message_id = config.message_id(operation)?;
    let mut builder = Message::builder()
        .from(config.from.parse()?)
        .to(recipient.parse()?)
        .subject(subject)
        .message_id(Some(message_id.clone()));
    if let Some(id) = reply_to {
        validate_message_id(id)?;
        builder = builder.in_reply_to(id.into()).references(id.into());
    }
    let message = builder.body(body.to_string())?;
    // TLS wrapper is mandatory; no plaintext or certificate validation bypass fallback.
    let smtp = if config.smtp_starttls {
        AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&config.smtp_host)?
    } else {
        AsyncSmtpTransport::<Tokio1Executor>::relay(&config.smtp_host)?
    }
    .port(config.smtp_port)
    .credentials(Credentials::new(
        config.username.clone(),
        config.password.clone(),
    ))
    .timeout(Some(std::time::Duration::from_secs(30)))
    .build();
    smtp.send(message).await.map_err(|_| {
        anyhow::anyhow!("SMTP outcome unknown; reconcile the same operation, do not resend")
    })?;
    Ok(message_id)
}

/// Absence in Sent is not proof of non-delivery. Callers retain unknown state when false.
pub async fn reconcile(config: EmailConfig, operation: String) -> anyhow::Result<Option<String>> {
    tokio::task::spawn_blocking(move || {
        let id = config.message_id(&operation)?;
        let mut session = connect(&config)?;
        session.examine(&config.sent_mailbox)?;
        let found = !session
            .uid_search(format!("HEADER Message-ID \"{id}\""))?
            .is_empty();
        session.logout()?;
        Ok(found.then_some(id))
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejected_messages_remain_individual_terminal_poll_outcomes() {
        let valid = b"From: owner@example.com\r\nMessage-ID: <a@example.com>\r\nAuthentication-Results: mx.example.com; dmarc=pass header.from=example.com\r\nContent-Type: text/plain\r\n\r\nHello";
        let html = std::str::from_utf8(valid)
            .unwrap()
            .replace("text/plain", "text/html");
        let untrusted = std::str::from_utf8(valid)
            .unwrap()
            .replace("mx.example.com", "untrusted.example.com");
        let outcomes = [
            parsed_outcome(&vec![b'x'; MAX_BODY + 1], 42, 1, "mx.example.com"),
            parsed_outcome(html.as_bytes(), 42, 2, "mx.example.com"),
            parsed_outcome(untrusted.as_bytes(), 42, 3, "mx.example.com"),
            parsed_outcome(valid, 42, 4, "mx.example.com"),
        ];
        for (index, outcome) in outcomes[..3].iter().enumerate() {
            assert!(
                matches!(outcome, PolledEmail::Rejected { uid_validity:42, uid, .. } if *uid==index as u32+1)
            );
        }
        assert!(
            matches!(&outcomes[3], PolledEmail::Message(mail) if mail.uid==4 && mail.body=="Hello")
        );
    }

    #[test]
    fn broker_rejected_text_shapes_are_terminal_before_admission() {
        let headers = "From: owner@example.com\r\nMessage-ID: <a@example.com>\r\nAuthentication-Results: mx.example.com; dmarc=pass header.from=example.com\r\nContent-Type: text/plain\r\n\r\n";
        for body in [
            "x".repeat(MAX_TEXT + 1),
            " ".repeat(10),
            "\\".repeat(MAX_TEXT),
        ] {
            assert!(matches!(
                parsed_outcome(
                    format!("{headers}{body}").as_bytes(),
                    42,
                    9,
                    "mx.example.com"
                ),
                PolledEmail::Rejected {
                    reason: "invalid-message",
                    ..
                }
            ));
        }
    }

    #[test]
    fn mail_identity_needs_trusted_receiving_mta_evidence_and_preserves_reply_identity() {
        let message = b"From: Owner <owner@example.com>\r\nMessage-ID: <a@example.com>\r\nIn-Reply-To: <thread@example.com>\r\nSubject: Review\r\nAuthentication-Results: mx.example.com; dmarc=pass header.from=example.com\r\nContent-Type: text/plain\r\n\r\nPlease review.";
        let parsed = parse(message, 42, 7, "mx.example.com").unwrap();
        assert!(parsed.authenticated_sender);
        assert_eq!(parsed.in_reply_to.as_deref(), Some("<thread@example.com>"));
        assert_eq!(parsed.body, "Please review.");
        assert!(
            !parse(message, 42, 7, "different.example.com")
                .unwrap()
                .authenticated_sender
        );
        let ambiguous=std::str::from_utf8(message).unwrap().replace("Content-Type:","Authentication-Results: mx.example.com; dmarc=pass header.from=example.com\r\nContent-Type:");
        assert!(
            !parse(ambiguous.as_bytes(), 42, 7, "mx.example.com")
                .unwrap()
                .authenticated_sender
        );
        assert!(validate_message_id("<id@example.com>\r\nBcc: leaked@example.com").is_err());
    }
}
