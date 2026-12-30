//! Select the installation-owned credential authority; never cache provider keys.
use crate::sandbox_access::SandboxAccess;
use std::collections::HashMap;
use system_sandbox_credential_relay::{
    Config, Primary, Source, proto::openshell::v1::ProviderCredentialValue,
};
use zeroize::Zeroizing;

fn hosted() -> bool {
    studio_core::env::var("STUDIO_PROVIDER_CREDENTIALS_SOURCE").as_deref() == Ok("sandbox-access")
}

pub(super) fn available() -> bool {
    if hosted() {
        SandboxAccess::from_env().is_some()
    } else {
        studio_core::env::var_os("STUDIO_PROVIDER_CREDENTIALS_CONFIG").is_some()
    }
}

pub(super) async fn configured() -> anyhow::Result<(Box<dyn Source>, u64)> {
    if hosted() {
        let tenant = studio_core::env::var("STUDIO_SANDBOX_ACCESS_TENANT")?;
        let access = SandboxAccess::from_env()
            .ok_or_else(|| anyhow::anyhow!("credential authority is not configured"))?;
        return Ok((Box::new(Hosted { access, tenant }), 300));
    }
    // Standalone keeps its existing operator-owned relay configuration.
    let path = studio_core::env::var("STUDIO_PROVIDER_CREDENTIALS_CONFIG")?;
    let config: Config = serde_json::from_slice(&tokio::fs::read(path).await?)?;
    Ok((
        Box::new(Primary::connect(&config).await?),
        config.minimum_remaining_lifetime_seconds,
    ))
}

/// Reads one key of a saved connection within `limit`. A failure is logged as fixed codes and
/// returns its code: the step that failed and the credential authority's status, never its
/// message, the connection's name or the key. Both stay in the shapes the operator's log
/// filter keeps (`step`: lowercase words, `code`: `provider_…`).
pub(super) async fn read_key(
    source: &dyn Source,
    tenant: &str,
    connection: &str,
    key: &str,
    lifetime: u64,
    limit: std::time::Duration,
) -> Result<Zeroizing<String>, &'static str> {
    let keys = [key.to_owned()];
    let answer =
        tokio::time::timeout(limit, source.resolve(tenant, connection, &keys, lifetime)).await;
    let mut values = match answer {
        Ok(Ok(values)) => values,
        Ok(Err(status)) => return Err(unreadable("ask_key_source", status_code(status.code()))),
        Err(_) => return Err(unreadable("ask_key_source", "provider_key_timeout")),
    };
    match values.remove(key).map(|value| Zeroizing::new(value.value)) {
        Some(value) if !value.is_empty() && value.len() <= 8192 => Ok(value),
        Some(_) => Err(unreadable("check_key", "provider_key_invalid")),
        None => Err(unreadable("check_key", "provider_key_missing")),
    }
}

/// Logs why a saved key cannot be read. Pass only fixed codes.
pub(super) fn unreadable(step: &'static str, code: &'static str) -> &'static str {
    tracing::warn!(step, code, "a saved provider key cannot be read");
    code
}

fn status_code(code: tonic::Code) -> &'static str {
    use tonic::Code;
    match code {
        Code::Ok => "provider_key_ok",
        Code::Cancelled => "provider_key_cancelled",
        Code::Unknown => "provider_key_unknown",
        Code::InvalidArgument => "provider_key_invalid_argument",
        Code::DeadlineExceeded => "provider_key_deadline_exceeded",
        Code::NotFound => "provider_key_not_found",
        Code::AlreadyExists => "provider_key_already_exists",
        Code::PermissionDenied => "provider_key_permission_denied",
        Code::ResourceExhausted => "provider_key_resource_exhausted",
        Code::FailedPrecondition => "provider_key_failed_precondition",
        Code::Aborted => "provider_key_aborted",
        Code::OutOfRange => "provider_key_out_of_range",
        Code::Unimplemented => "provider_key_unimplemented",
        Code::Internal => "provider_key_internal",
        Code::Unavailable => "provider_key_unavailable",
        Code::DataLoss => "provider_key_data_loss",
        Code::Unauthenticated => "provider_key_unauthenticated",
    }
}

struct Hosted {
    access: SandboxAccess,
    tenant: String,
}

#[async_trait::async_trait]
impl Source for Hosted {
    async fn resolve(
        &self,
        workspace: &str,
        provider: &str,
        keys: &[String],
        lifetime: u64,
    ) -> Result<HashMap<String, ProviderCredentialValue>, tonic::Status> {
        if workspace != self.tenant || keys.len() != 1 || lifetime > 300 {
            return Err(tonic::Status::permission_denied(
                "credential request outside this Studio",
            ));
        }
        let value = self
            .access
            .model_credential(provider, &keys[0])
            .await
            .map_err(|error| {
                use crate::sandbox_access::Error;
                let code = match error {
                    Error::NotConfigured => tonic::Code::FailedPrecondition,
                    Error::Decode => tonic::Code::DataLoss,
                    Error::Http { status: 400, .. } => tonic::Code::InvalidArgument,
                    Error::Http { status: 401, .. } => tonic::Code::Unauthenticated,
                    Error::Http { status: 403, .. } => tonic::Code::PermissionDenied,
                    Error::Http { status: 404, .. } => tonic::Code::NotFound,
                    _ => tonic::Code::Unavailable,
                };
                tonic::Status::new(code, "credential authority refused resolution")
            })?;
        Ok(HashMap::from([(
            keys[0].clone(),
            ProviderCredentialValue {
                value,
                expiration_time: None,
            },
        )]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tracing_subscriber::layer::SubscriberExt as _;

    const PRIVATE: &str = "private-gateway-message";

    enum Answer {
        Refuses(tonic::Code),
        Holds(Option<&'static str>),
        Hangs,
    }
    #[async_trait::async_trait]
    impl Source for Answer {
        async fn resolve(
            &self,
            _: &str,
            _: &str,
            keys: &[String],
            _: u64,
        ) -> Result<HashMap<String, ProviderCredentialValue>, tonic::Status> {
            match self {
                Self::Refuses(code) => Err(tonic::Status::new(*code, PRIVATE)),
                Self::Holds(value) => Ok(value
                    .map(|value| {
                        let value = ProviderCredentialValue {
                            value: value.into(),
                            expiration_time: None,
                        };
                        (keys[0].clone(), value)
                    })
                    .into_iter()
                    .collect()),
                Self::Hangs => std::future::pending().await,
            }
        }
    }

    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Log {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// The failure's code, and the one line it logged.
    async fn failure(answer: Answer) -> (&'static str, serde_json::Value) {
        crate::logging::keep_log_lines_for_captures();
        let log = Log::default();
        let writer = log.clone();
        let _capture = tracing::subscriber::set_default(tracing_subscriber::registry().with(
            crate::logging::CloudLoggingJsonLayer::with_writer(move || writer.clone()),
        ));
        let limit = std::time::Duration::from_millis(50);
        let code = read_key(&answer, "tenant", "private-connection", "KEY", 300, limit)
            .await
            .expect_err("the key cannot be read");
        let line = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
        assert!(!line.contains("private-"), "{line}");
        (code, serde_json::from_str(&line).expect("one log line"))
    }

    #[tokio::test]
    async fn an_unreadable_key_logs_its_step_and_status_as_codes_only() {
        use tonic::Code;
        let oversized: &'static str = "x".repeat(8193).leak();
        for (answer, step, code) in [
            (
                Answer::Refuses(Code::Unavailable),
                "ask_key_source",
                "provider_key_unavailable",
            ),
            (
                Answer::Refuses(Code::NotFound),
                "ask_key_source",
                "provider_key_not_found",
            ),
            (Answer::Hangs, "ask_key_source", "provider_key_timeout"),
            (Answer::Holds(None), "check_key", "provider_key_missing"),
            (Answer::Holds(Some("")), "check_key", "provider_key_invalid"),
            (
                Answer::Holds(Some(oversized)),
                "check_key",
                "provider_key_invalid",
            ),
        ] {
            let (returned, line) = failure(answer).await;
            assert_eq!(returned, code);
            assert_eq!((&line["step"], &line["code"]), (&step.into(), &code.into()));
        }
    }

    /// The operator's log filter keeps a `code` of this shape only; another one is hidden.
    #[test]
    fn every_gateway_status_has_a_code_the_log_filter_keeps() {
        let kept = regex::Regex::new("^provider_[a-z_]{1,32}$").unwrap();
        let codes: std::collections::HashSet<_> = (0..=16)
            .map(|n| status_code(tonic::Code::from_i32(n)))
            .collect();
        assert_eq!(codes.len(), 17);
        assert!(codes.iter().all(|code| kept.is_match(code)), "{codes:?}");
    }
}
