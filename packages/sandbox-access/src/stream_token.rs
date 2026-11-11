//! The token an open `ForwardTcp` stream's authorization rechecks present, and the frame
//! by which its caller replaces that token before it expires.
//!
//! A caller's token lives 300 seconds at most. A stream that could only present the token
//! that opened it would end at the first recheck after that token expired. A caller that
//! read [`HEADER`] in the response sends a renewal frame instead: a `TcpForwardFrame`
//! whose only field is [`system_identity::STREAM_RENEWAL_FIELD`], holding a newer token.
//! Sandbox access consumes the frame and never sends it to the gateway.
use crate::{App, identity::ContextClaims, policy::Operation, proxy::authorize, store::Binding};
use std::{
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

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

/// The token a stream's rechecks present now.
#[derive(Clone)]
pub(crate) struct Current {
    token: Arc<Mutex<String>>,
    renewals: Arc<AtomicU32>,
}

impl Current {
    pub(crate) fn new(token: String) -> Self {
        Self {
            token: Arc::new(Mutex::new(token)),
            renewals: Arc::default(),
        }
    }

    pub(crate) fn get(&self) -> String {
        self.token
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// How many newer tokens the stream took since it opened.
    pub(crate) fn renewals(&self) -> u32 {
        self.renewals.load(Ordering::Relaxed)
    }

    fn replace(&self, token: String) {
        *self.token.lock().unwrap_or_else(PoisonError::into_inner) = token;
        self.renewals.fetch_add(1, Ordering::Relaxed);
    }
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
    /// and Studio authorizes the stream's operation with it now. Any other token is
    /// dropped: the stream keeps the token it has and ends when that one expires.
    pub(crate) async fn offer(&mut self, offered: String) {
        let outcome = self.accept(&offered).await;
        let (tenant, sandbox) = (&self.binding.tenant_id, &self.operation.sandbox_ref);
        match outcome {
            Ok(()) => {
                self.current.replace(offered);
                tracing::debug!(%tenant, %sandbox, renewals = self.current.renewals(), "open stream took a newer token");
            }
            Err(reason) => {
                tracing::warn!(%tenant, %sandbox, renewals = self.current.renewals(), %reason, "open stream kept its token: the newer one was not accepted");
            }
        }
    }

    async fn accept(&mut self, offered: &str) -> Result<(), String> {
        if self
            .attempted
            .replace(Instant::now())
            .is_some_and(|last| last.elapsed() < SPACING)
        {
            return Err("it came less than a second after the one before".into());
        }
        let principal = self
            .app
            .identity
            .authenticate_token(&self.app.store, offered)
            .await
            .map_err(|error| format!("it did not verify ({})", error.1))?;
        if principal != self.principal {
            return Err("it belongs to another caller".into());
        }
        let authorized = authorize(
            &self.app,
            &self.binding,
            &self.context,
            &self.operation,
            offered,
        );
        match tokio::time::timeout(Duration::from_secs(5), authorized).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(format!("{error:#}")),
            Err(_) => Err("Studio did not answer in 5 seconds".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost::Message;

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
            current: Current::new("opening".into()),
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
        assert_eq!(stream(&f).accept(&own).await, Ok(()));
        assert_eq!(
            stream(&f)
                .accept(&mint(&f.state, "tenant:tenant-a:studio"))
                .await,
            Err("it belongs to another caller".into())
        );
        assert_eq!(
            stream(&f).accept("not-a-token").await,
            Err("it did not verify (invalid_identity)".into())
        );
        f.state
            .allowed
            .store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(
            stream(&f).accept(&own).await,
            Err("authorization denied".into())
        );
    }

    #[tokio::test]
    async fn a_stream_takes_one_newer_token_a_second() {
        use crate::test_fixture::{fixture, mint};
        let f = fixture().await;
        let mut stream = stream(&f);
        stream.offer(mint(&f.state, "tenant:tenant-a")).await;
        let second = mint(&f.state, "tenant:tenant-a");
        stream.offer(second.clone()).await;
        assert_eq!(stream.current.renewals(), 1, "the second came too soon");
        assert_ne!(stream.current.get(), second);
        tokio::time::sleep(SPACING).await;
        stream.offer(second.clone()).await;
        assert_eq!(
            (stream.current.get(), stream.current.renewals()),
            (second, 2)
        );
    }

    #[test]
    fn the_stream_presents_the_newest_token_it_took() {
        let current = Current::new("opening".into());
        let watchdog = current.clone();
        assert_eq!(
            (watchdog.get().as_str(), watchdog.renewals()),
            ("opening", 0)
        );
        current.replace("newer".into());
        assert_eq!((watchdog.get().as_str(), watchdog.renewals()), ("newer", 1));
    }
}
