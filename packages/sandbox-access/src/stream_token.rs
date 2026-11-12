//! The token an open `ForwardTcp` stream's authorization rechecks present, and the frame
//! by which its caller replaces that token before it expires.
//!
//! A caller's token lives 300 seconds at most. A stream that could only present the token
//! that opened it would end at the first recheck after that token expired. A caller that
//! read [`HEADER`] in the response sends a renewal frame instead: a `TcpForwardFrame`
//! whose only field is [`system_identity::STREAM_RENEWAL_FIELD`], holding a newer token.
//! Sandbox access consumes the frame and never sends it to the gateway.
use crate::{
    App,
    identity::{ContextClaims, IdentityContext},
    policy::Operation,
    recheck::{Answer, ask},
    store::Binding,
};
use std::{
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};
use tokio::time::Instant;

pub(crate) use system_identity::{
    STREAM_RENEWAL_HEADER as HEADER, STREAM_RENEWAL_VERSION as VERSION,
};

/// A stream takes at most one newer token in this time. A conforming caller renews a
/// token after a third of its lifetime and no sooner than two seconds, so this only
/// bounds the Studio authorization requests one stream can cause.
const SPACING: Duration = Duration::from_secs(1);

/// The frame's only field. OpenShell's `init` (1) and `data` (2) are skipped as unknown.
#[derive(Clone, PartialEq, prost::Message)]
struct Frame {
    #[prost(string, optional, tag = "50001")]
    token: Option<String>,
}

/// The newer token of a renewal frame, or `None` for every other message.
pub(crate) fn offered(message: &[u8]) -> Option<String> {
    <Frame as prost::Message>::decode(message).ok()?.token
}

/// A caller's verified token and the moment it expires.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Held {
    pub(crate) token: String,
    pub(crate) expires: Instant,
}

/// The token a stream's rechecks present now.
#[derive(Clone)]
pub(crate) struct Current {
    held: Arc<Mutex<Held>>,
    renewals: Arc<AtomicU32>,
}

impl Current {
    pub(crate) fn new(token: String, expires: Instant) -> Self {
        Self {
            held: Arc::new(Mutex::new(Held { token, expires })),
            renewals: Arc::default(),
        }
    }

    pub(crate) fn get(&self) -> Held {
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// How many newer tokens the stream took since it opened.
    pub(crate) fn renewals(&self) -> u32 {
        self.renewals.load(Ordering::Relaxed)
    }

    pub(crate) fn replace(&self, held: Held) {
        *self.held.lock().unwrap_or_else(PoisonError::into_inner) = held;
        self.renewals.fetch_add(1, Ordering::Relaxed);
    }
}

/// Why a stream did not take an offered token.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Declined {
    /// The offer is dropped. The stream keeps the token it has and ends when that one
    /// expires.
    Dropped(String),
    /// Studio refused the caller. That is a revocation for the stream too: it ends.
    Refused(String),
}

/// Decides whether one open stream takes a newer token.
pub(crate) struct Renewal {
    pub(crate) app: App,
    pub(crate) binding: Binding,
    pub(crate) context: ContextClaims,
    pub(crate) operation: Operation,
    /// The caller that opened the stream. Only its own tokens renew it.
    pub(crate) principal: system_identity::Principal,
    pub(crate) current: Current,
    pub(crate) attempted: Option<Instant>,
}

impl Renewal {
    /// Takes `offered` as the stream's token when it is the same caller's valid token
    /// and Studio authorizes the stream's operation with it now. A token that is not
    /// the caller's own valid one is dropped, and so is one Studio no longer accepts
    /// (401) or gave no decision on: the stream keeps the token it has and ends when
    /// that one expires.
    ///
    /// Returns false when Studio refused the caller. The stream must then end: Studio
    /// decided, and the stream does not wait for its next recheck to hear it again.
    #[must_use]
    pub(crate) async fn offer(&mut self, offered: String) -> bool {
        let outcome = self.accept(&offered).await;
        let (tenant, sandbox) = (&self.binding.tenant_id, &self.operation.sandbox_ref);
        match outcome {
            Ok(expires) => {
                self.current.replace(Held {
                    token: offered,
                    expires,
                });
                tracing::debug!(%tenant, %sandbox, renewals = self.current.renewals(), "open stream took a newer token");
                true
            }
            Err(Declined::Dropped(_)) => true,
            Err(Declined::Refused(_)) => false,
        }
    }

    /// When the offered token expires, if the stream may take it.
    async fn accept(&mut self, offered: &str) -> Result<Instant, Declined> {
        let dropped = |reason: String| {
            tracing::warn!(
                tenant = %self.binding.tenant_id,
                sandbox = %self.operation.sandbox_ref,
                renewals = self.current.renewals(),
                %reason,
                "open stream kept its token: the newer one was not accepted"
            );
            Declined::Dropped(reason)
        };
        if self
            .attempted
            .replace(Instant::now())
            .is_some_and(|last| last.elapsed() < SPACING)
        {
            return Err(dropped(
                "it came less than a second after the one before".to_owned(),
            ));
        }
        let presented = self
            .app
            .identity
            .authenticate_token(&self.app.store, offered)
            .await
            .map_err(|refusal| {
                if let Some((site, reason)) = refusal.diagnostic(IdentityContext::Renewal) {
                    tracing::warn!(
                        site,
                        reason,
                        tenant = %self.binding.tenant_id,
                        sandbox = %self.operation.sandbox_ref,
                        operation_id = %self.context.operation_id,
                        "sandbox_identity_refused"
                    );
                }
                Declined::Dropped(format!("it did not verify ({})", refusal.error.1))
            })?;
        if presented.principal != self.principal {
            tracing::warn!(
                site = "stream_renewal",
                reason = "renewal_principal_mismatch",
                tenant = %self.binding.tenant_id,
                sandbox = %self.operation.sandbox_ref,
                operation_id = %self.context.operation_id,
                "sandbox_identity_refused"
            );
            return Err(Declined::Dropped("it belongs to another caller".to_owned()));
        }
        let answer = ask(
            &self.app,
            &self.binding,
            &self.context,
            &self.operation,
            offered,
        )
        .await;
        if let Some(reason) = renewal_reason(&answer) {
            tracing::warn!(
                site = "stream_renewal",
                reason,
                tenant = %self.binding.tenant_id,
                sandbox = %self.operation.sandbox_ref,
                operation_id = %self.context.operation_id,
                upstream_status = match &answer {
                    Answer::Refused { upstream_status, .. }
                    | Answer::Undecided { upstream_status, .. } => *upstream_status,
                    Answer::Authorized => None,
                },
                "sandbox_identity_refused"
            );
        }
        match answer {
            Answer::Authorized => Ok(presented.expires),
            // A 401 is about the offered token alone, and no decision is about nothing.
            Answer::Refused {
                reason,
                expired: true,
                ..
            }
            | Answer::Undecided { reason, .. } => Err(Declined::Dropped(reason)),
            Answer::Refused {
                reason,
                expired: false,
                ..
            } => Err(Declined::Refused(reason)),
        }
    }
}

fn renewal_reason(answer: &Answer) -> Option<&'static str> {
    match answer {
        Answer::Authorized => None,
        Answer::Refused { expired: true, .. } => Some("studio_unauthorized"),
        Answer::Refused { expired: false, .. } => Some("studio_refused"),
        Answer::Undecided { .. } => Some("studio_undecided"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost::Message;

    #[test]
    fn renewal_refusals_select_stable_reasons_without_studio_details() {
        for (answer, reason) in [
            (Answer::Authorized, None),
            (
                Answer::Refused {
                    reason: "private detail".into(),
                    expired: true,
                    upstream_status: Some(401),
                },
                Some("studio_unauthorized"),
            ),
            (
                Answer::Refused {
                    reason: "private detail".into(),
                    expired: false,
                    upstream_status: Some(403),
                },
                Some("studio_refused"),
            ),
            (
                Answer::Undecided {
                    reason: "private detail".into(),
                    upstream_status: Some(503),
                },
                Some("studio_undecided"),
            ),
        ] {
            assert_eq!(renewal_reason(&answer), reason);
        }
    }

    /// The frame as a caller encodes it: one string field with the shared number.
    fn renewal(token: &str) -> Vec<u8> {
        let mut bytes = Vec::new();
        prost::encoding::string::encode(
            system_identity::STREAM_RENEWAL_FIELD,
            &token.to_owned(),
            &mut bytes,
        );
        bytes
    }

    #[test]
    fn only_a_renewal_frame_offers_a_token() {
        use crate::proto::openshell::v1::{
            TcpForwardFrame, TcpForwardInit, tcp_forward_frame::Payload,
        };
        assert_eq!(offered(&renewal("newer")), Some("newer".into()));
        let data = TcpForwardFrame {
            payload: Some(Payload::Data(b"GET / HTTP/1.1\r\n\r\n".to_vec())),
        };
        assert_eq!(offered(&data.encode_to_vec()), None);
        let init = TcpForwardFrame {
            payload: Some(Payload::Init(TcpForwardInit {
                sandbox: "tw-0123456789ab".into(),
                authorization_token: "an SSH session token is not a renewal".into(),
                ..Default::default()
            })),
        };
        assert_eq!(offered(&init.encode_to_vec()), None);
        assert_eq!(offered(&[]), None);
        assert_eq!(offered(&[0xff, 0xff]), None);
    }

    /// An older sandbox access has no such check: its policy refuses the frame ("stream
    /// retargeting denied") and the stream ends. Hence the response header.
    #[test]
    fn an_older_sandbox_access_refuses_the_frame() {
        use crate::proto::openshell::v1::{
            TcpForwardFrame, TcpForwardInit, TcpRelayTarget, tcp_forward_frame::Payload,
            tcp_forward_init::Target,
        };
        let mut policy = crate::policy::Policy::new("ForwardTcp", "mine").expect("policy");
        let init = TcpForwardFrame {
            payload: Some(Payload::Init(TcpForwardInit {
                sandbox: "tw-0123456789ab".into(),
                workspace: "mine".into(),
                target: Some(Target::Tcp(TcpRelayTarget {
                    host: "127.0.0.1".into(),
                    port: 3000,
                })),
                ..Default::default()
            })),
        };
        policy.accept(&init.encode_to_vec()).expect("stream opens");
        assert!(policy.accept(&renewal("newer")).is_err());
    }

    /// One stream's renewal as `proxy::forward` builds it, opened by the tenant runtime.
    fn stream(f: &crate::test_fixture::Fixture) -> Renewal {
        let principal = system_identity::Principal::new(&f.app.config.issuer, "tenant:tenant-a")
            .expect("principal");
        let (binding, _) = f
            .app
            .store
            .caller(&principal)
            .expect("store")
            .expect("enrolled");
        let id = uuid::Uuid::new_v4;
        Renewal {
            app: f.app.clone(),
            binding,
            context: ContextClaims {
                actor_id: id(),
                organization_id: id(),
                conversation_id: id(),
                operation_id: id(),
                project_id: None,
                external_grant_id: None,
            },
            operation: Operation {
                action: "execute",
                sandbox_ref: "job".into(),
                method: "ForwardTcp".into(),
                request_id: None,
                update_profile: None,
                our_git_profile_config: None,
                providers: Vec::new(),
                workload_template: None,
                forward_port: Some(3000),
            },
            principal,
            current: Current::new("opening".into(), Instant::now()),
            attempted: None,
        }
    }

    #[tokio::test]
    async fn a_stream_takes_only_its_own_callers_token_that_studio_authorizes() {
        use crate::test_fixture::{fixture, mint};
        let f = fixture().await;
        // The tenant's Studio is a second registered caller with its own valid tokens.
        let mut registration = f
            .app
            .store
            .registration("tenant-a")
            .expect("store")
            .expect("registration");
        registration.studio_subject = Some("tenant:tenant-a:studio".into());
        f.app
            .store
            .register_identity("tenant-a", &registration)
            .expect("register Studio");
        let own = mint(&f.state, "tenant:tenant-a");
        assert_eq!(stream(&f).accept(&own).await.map(|_| ()), Ok(()));
        assert_eq!(
            stream(&f)
                .accept(&mint(&f.state, "tenant:tenant-a:studio"))
                .await,
            Err(Declined::Dropped("it belongs to another caller".into()))
        );
    }

    #[tokio::test]
    async fn invalid_renewals_select_the_actual_identity_reason_and_keep_the_stream_token() {
        use crate::test_fixture::{fixture, mint};
        let f = fixture().await;
        for (token, reason) in [
            ("not-a-token".into(), "token_payload_missing"),
            (mint(&f.state, "unregistered"), "registration_missing"),
            (
                format!("{}.invalid", mint(&f.state, "tenant:tenant-a")),
                "invalid_token",
            ),
        ] {
            let refusal = match f
                .app
                .identity
                .authenticate_token(&f.app.store, &token)
                .await
            {
                Err(refusal) => refusal,
                Ok(_) => panic!("renewal token must be refused"),
            };
            assert_eq!(refusal.diagnostic(IdentityContext::Validator), None);
            assert_eq!(
                refusal.diagnostic(IdentityContext::Renewal),
                Some(("stream_renewal", reason)),
            );
            let mut stream = stream(&f);
            assert_eq!(
                stream.accept(&token).await,
                Err(Declined::Dropped(
                    "it did not verify (invalid_identity)".into()
                )),
            );
            stream.attempted = None;
            assert!(
                stream.offer(token).await,
                "invalid renewal keeps the stream open"
            );
            assert_eq!(stream.current.get().token, "opening");
            assert_eq!(stream.current.renewals(), 0);
        }
    }

    /// Studio's refusal of the caller ends the stream. Its 401 is about the offered
    /// token alone, and a Studio that gives no decision says nothing: both leave the
    /// stream on the token it has.
    #[tokio::test]
    async fn only_studios_refusal_of_a_newer_token_ends_the_stream() {
        use crate::test_fixture::{fixture, mint};
        use axum::http::StatusCode;
        let f = fixture().await;
        let own = mint(&f.state, "tenant:tenant-a");
        let forced = |status| *f.state.studio_status.lock().expect("status") = status;
        for status in [StatusCode::UNAUTHORIZED, StatusCode::SERVICE_UNAVAILABLE] {
            forced(Some(status));
            let mut stream = stream(&f);
            assert!(
                matches!(stream.accept(&own).await, Err(Declined::Dropped(_))),
                "{status}"
            );
            stream.attempted = None;
            assert!(stream.offer(own.clone()).await, "{status}: it stays open");
            assert_eq!(stream.current.renewals(), 0);
        }
        forced(Some(StatusCode::FORBIDDEN));
        assert_eq!(
            stream(&f).accept(&own).await,
            Err(Declined::Refused(
                "authorization denied (403 Forbidden)".into()
            ))
        );
        forced(None);
        f.state
            .allowed
            .store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(
            stream(&f).accept(&own).await,
            Err(Declined::Refused("authorization denied".into()))
        );
        assert!(!stream(&f).offer(own).await, "the stream ends");
    }

    #[tokio::test]
    async fn a_stream_takes_one_newer_token_a_second() {
        use crate::test_fixture::{fixture, mint};
        let f = fixture().await;
        let mut stream = stream(&f);
        assert!(stream.offer(mint(&f.state, "tenant:tenant-a")).await);
        let second = mint(&f.state, "tenant:tenant-a");
        assert!(stream.offer(second.clone()).await);
        assert_eq!(stream.current.renewals(), 1, "the second came too soon");
        assert_ne!(stream.current.get().token, second);
        tokio::time::sleep(SPACING).await;
        assert!(stream.offer(second.clone()).await);
        assert_eq!(
            (stream.current.get().token, stream.current.renewals()),
            (second, 2)
        );
    }

    #[test]
    fn the_stream_presents_the_newest_token_it_took() {
        let opened = Instant::now();
        let current = Current::new("opening".into(), opened);
        let watchdog = current.clone();
        assert_eq!(
            (watchdog.get().token.as_str(), watchdog.renewals()),
            ("opening", 0)
        );
        let newer = Held {
            token: "newer".into(),
            expires: opened + Duration::from_secs(300),
        };
        current.replace(newer.clone());
        assert_eq!((watchdog.get(), watchdog.renewals()), (newer, 1));
    }
}
