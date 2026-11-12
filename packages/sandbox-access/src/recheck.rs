//! The authorization watchdog of one open call.
//!
//! While a call is open, Studio is asked again whether its caller may still hold it. A
//! recheck has three outcomes, and only a refusal ends the call at once:
//!
//! - Studio authorizes the call. It stays open.
//! - Studio refuses the caller (a 401, another 4xx status, or an answer that does not
//!   say `authorized`), or the tenant's enrollment changed. The call ends now.
//! - Studio gives no decision: it is not reached, it does not answer in five seconds,
//!   or it fails with a 5xx status, as it does while it restarts. Nothing new is known
//!   about the caller, so the call stays open on the authorization it already has: the
//!   token it holds, which Studio accepted. Studio is asked again after 2, 4, 8 and 16
//!   seconds and then at the normal interval, and the call ends when that token
//!   expires.
//!
//! A call takes a newer token only with Studio's answer (`stream_token`), so a Studio
//! that gives no decision never moves that bound: a caller's token lives 300 seconds at
//! most.
use crate::{
    App,
    identity::ContextClaims,
    policy::Operation,
    proxy::{Denied, Unavailable, authorize},
    store::Binding,
    stream_token::Current,
};
use std::time::Duration;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// Studio answers one authorization request in this time, or it gave no decision.
const ANSWER: Duration = Duration::from_secs(5);

/// The first wait before Studio is asked again after it gave no decision.
const RETRY: Duration = Duration::from_secs(2);

/// The wait before ask number `asked` (from 0) of one stretch without a decision: 2, 4,
/// 8 and 16 seconds, then the normal recheck interval `every`. Each wait is shortened
/// at random by up to half, so the open calls of a tenant do not all ask a returning
/// Studio in the same instant. The bound on a call does not depend on these waits.
fn retry_after(asked: u32, every: Duration) -> Duration {
    let full = RETRY.saturating_mul(2u32.saturating_pow(asked)).min(every);
    full.mul_f64(rand::random_range(0.5..=1.0))
}

/// A stretch in which Studio gave an open call no decision.
#[derive(Clone, Copy)]
struct Stretch {
    since: Instant,
    /// When Studio is asked again.
    again: Instant,
    /// How many asks got no decision so far.
    asked: u32,
}

/// What one recheck says about an open call.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    Authorized,
    /// The caller may no longer hold the call. `expired` is Studio's 401, which is how
    /// a token past its expiry reads.
    Refused {
        reason: String,
        expired: bool,
        upstream_status: Option<u16>,
    },
    /// Studio gave no decision.
    Undecided {
        reason: String,
        upstream_status: Option<u16>,
    },
}

/// Asks Studio once whether `token` still authorizes the operation.
pub(crate) async fn ask(
    app: &App,
    binding: &Binding,
    context: &ContextClaims,
    operation: &Operation,
    token: &str,
) -> Answer {
    let asked = authorize(app, binding, context, operation, token);
    match tokio::time::timeout(ANSWER, asked).await {
        Ok(Ok(())) => Answer::Authorized,
        Ok(Err(error)) if error.is::<Unavailable>() => Answer::Undecided {
            reason: format!("{error:#}"),
            upstream_status: error
                .downcast_ref::<Denied>()
                .map(|denied| denied.0.as_u16()),
        },
        Ok(Err(error)) => Answer::Refused {
            expired: error
                .downcast_ref::<Denied>()
                .is_some_and(|denied| denied.0 == reqwest::StatusCode::UNAUTHORIZED),
            reason: format!("{error:#}"),
            upstream_status: error
                .downcast_ref::<Denied>()
                .map(|denied| denied.0.as_u16()),
        },
        Err(_) => Answer::Undecided {
            reason: format!("Studio did not answer in {} seconds", ANSWER.as_secs()),
            upstream_status: None,
        },
    }
}

fn watchdog_refusal(answer: &Answer) -> Option<(&'static str, tracing::Level)> {
    match answer {
        Answer::Authorized => None,
        Answer::Refused { expired: true, .. } => {
            Some(("studio_unauthorized", tracing::Level::DEBUG))
        }
        Answer::Refused { .. } => Some(("studio_refused", tracing::Level::WARN)),
        Answer::Undecided { .. } => Some(("studio_undecided", tracing::Level::WARN)),
    }
}

/// Whether the watchdog ended a call without Studio's decision: its token expired while
/// Studio gave none. A caller that still waits for the gateway's first answer is then
/// told that authorization is unavailable, not that it was revoked.
#[derive(Clone, Default)]
pub(crate) struct Ended(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Ended {
    pub(crate) fn without_decision(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// One open call and the token its rechecks present.
pub(crate) struct Watch {
    pub(crate) app: App,
    pub(crate) binding: Binding,
    pub(crate) context: ContextClaims,
    pub(crate) operation: Operation,
    pub(crate) token: Current,
    pub(crate) ended: Ended,
}

impl Watch {
    /// Rechecks the call until it closes, and cancels it when it may not stay open.
    pub(crate) async fn run(self, cancel: CancellationToken) {
        let every = Duration::from_secs(self.app.config.authorization_recheck_seconds.min(25));
        let mut interval = tokio::time::interval(every);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        interval.tick().await;
        let opened = Instant::now();
        let mut undecided: Option<Stretch> = None;
        loop {
            let again = undecided.map(|stretch| stretch.again);
            tokio::select! {
                () = cancel.cancelled() => return,
                _ = interval.tick() => {}
                () = tokio::time::sleep_until(again.unwrap_or(opened)), if again.is_some() => {}
            }
            let held = self.token.get();
            let answer = ask(
                &self.app,
                &self.binding,
                &self.context,
                &self.operation,
                &held.token,
            )
            .await;
            let tenant = &self.binding.tenant_id;
            let (method, sandbox) = (&self.operation.method, &self.operation.sandbox_ref);
            let open_seconds = opened.elapsed().as_secs();
            let renewals = self.token.renewals();
            if let Some((reason, level)) = watchdog_refusal(&answer) {
                let upstream_status = match &answer {
                    Answer::Refused {
                        upstream_status, ..
                    }
                    | Answer::Undecided {
                        upstream_status, ..
                    } => *upstream_status,
                    Answer::Authorized => None,
                };
                if level == tracing::Level::DEBUG {
                    tracing::debug!(
                        site = "authorization_watchdog",
                        reason,
                        %tenant, %method, %sandbox,
                        operation_id = %self.context.operation_id,
                        upstream_status, open_seconds, renewals,
                        "sandbox_identity_refused"
                    );
                } else {
                    tracing::warn!(
                        site = "authorization_watchdog",
                        reason,
                        %tenant, %method, %sandbox,
                        operation_id = %self.context.operation_id,
                        upstream_status, open_seconds, renewals,
                        "sandbox_identity_refused"
                    );
                }
            }
            match answer {
                Answer::Authorized => {
                    if let Some(stretch) = undecided.take() {
                        let undecided_seconds = stretch.since.elapsed().as_secs();
                        tracing::info!(%tenant, %method, %sandbox, open_seconds, renewals, undecided_seconds, "open stream kept: Studio authorizes it again");
                    }
                }
                // A caller's token lives 300 seconds at most, so a stream whose caller
                // sent no newer one ends here with Studio's 401: expected, and logged
                // at debug level. Any other refusal is a revocation.
                Answer::Refused { .. } => {
                    cancel.cancel();
                    return;
                }
                Answer::Undecided { .. } => {
                    // The call may have taken a newer token while Studio was asked, so
                    // the token it holds now decides, not the one this ask presented.
                    let left = self
                        .token
                        .get()
                        .expires
                        .saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        self.ended
                            .0
                            .store(true, std::sync::atomic::Ordering::SeqCst);
                        cancel.cancel();
                        return;
                    }
                    let (since, asked) = match undecided {
                        Some(stretch) => (stretch.since, stretch.asked),
                        None => (Instant::now(), 0),
                    };
                    undecided = Some(Stretch {
                        since,
                        again: Instant::now() + retry_after(asked, every).min(left),
                        asked: asked + 1,
                    });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_fixture::{Fixture, fixture, mint};
    use axum::http::StatusCode;

    const RUNTIME: &str = "tenant:tenant-a";

    fn call(f: &Fixture) -> (Binding, ContextClaims, Operation) {
        let principal =
            system_identity::Principal::new(&f.app.config.issuer, RUNTIME).expect("principal");
        let (binding, _) = f
            .app
            .store
            .caller(&principal)
            .expect("store")
            .expect("enrolled");
        let id = uuid::Uuid::new_v4;
        let context = ContextClaims {
            actor_id: id(),
            organization_id: id(),
            conversation_id: id(),
            operation_id: id(),
            project_id: None,
            external_grant_id: None,
        };
        let operation = Operation {
            action: "execute",
            sandbox_ref: "job".into(),
            method: "ForwardTcp".into(),
            request_id: None,
            update_profile: None,
            our_git_profile_config: None,
            providers: Vec::new(),
            workload_template: None,
            forward_port: Some(3000),
        };
        (binding, context, operation)
    }

    async fn answer(f: &Fixture, app: &App) -> Answer {
        let (binding, context, operation) = call(f);
        ask(
            app,
            &binding,
            &context,
            &operation,
            &mint(&f.state, RUNTIME),
        )
        .await
    }

    fn studio_answers(f: &Fixture, status: Option<StatusCode>) {
        *f.state.studio_status.lock().expect("status") = status;
    }

    #[test]
    fn only_expected_watchdog_expiry_is_debug() {
        for (answer, expected) in [
            (Answer::Authorized, None),
            (
                Answer::Refused {
                    reason: "private detail".into(),
                    expired: true,
                    upstream_status: Some(401),
                },
                Some(("studio_unauthorized", tracing::Level::DEBUG)),
            ),
            (
                Answer::Refused {
                    reason: "private detail".into(),
                    expired: false,
                    upstream_status: Some(403),
                },
                Some(("studio_refused", tracing::Level::WARN)),
            ),
            (
                Answer::Undecided {
                    reason: "private detail".into(),
                    upstream_status: Some(503),
                },
                Some(("studio_undecided", tracing::Level::WARN)),
            ),
        ] {
            assert_eq!(watchdog_refusal(&answer), expected);
        }
    }

    #[tokio::test]
    async fn only_studios_refusal_is_a_refusal() {
        let f = fixture().await;
        assert_eq!(answer(&f, &f.app).await, Answer::Authorized);

        // Studio answered, and its answer is no.
        f.state
            .allowed
            .store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(
            answer(&f, &f.app).await,
            Answer::Refused {
                reason: "authorization denied".into(),
                expired: false,
                upstream_status: None,
            }
        );
        for (status, expired) in [
            (StatusCode::UNAUTHORIZED, true),
            (StatusCode::FORBIDDEN, false),
            (StatusCode::NOT_FOUND, false),
            (StatusCode::TOO_MANY_REQUESTS, false),
            // The client follows no redirect: a 3xx is an answer that does not authorize.
            (StatusCode::FOUND, false),
        ] {
            studio_answers(&f, Some(status));
            assert_eq!(
                answer(&f, &f.app).await,
                Answer::Refused {
                    reason: format!("authorization denied ({status})"),
                    expired,
                    upstream_status: Some(status.as_u16()),
                }
            );
        }

        // A 200 that is not the expected JSON does not authorize either.
        studio_answers(&f, Some(StatusCode::OK));
        assert!(matches!(
            answer(&f, &f.app).await,
            Answer::Refused { expired: false, .. }
        ));

        // Studio failed: it decided nothing, whatever it would have said.
        for status in [
            StatusCode::INTERNAL_SERVER_ERROR,
            StatusCode::BAD_GATEWAY,
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::GATEWAY_TIMEOUT,
        ] {
            studio_answers(&f, Some(status));
            assert_eq!(
                answer(&f, &f.app).await,
                Answer::Undecided {
                    reason: format!("authorization unavailable: authorization denied ({status})"),
                    upstream_status: Some(status.as_u16()),
                }
            );
        }
        studio_answers(&f, None);

        // Nothing listens where Studio was: the connection is refused.
        let closed = std::net::TcpListener::bind("127.0.0.1:0").expect("port");
        let port = closed.local_addr().expect("address").port();
        drop(closed);
        let mut restarting = f.app.clone();
        let mut config = (*f.app.config).clone();
        config.studio_endpoint_template =
            format!("https://127.0.0.1:{port}/tenant/{{tenant}}/internal/sandbox/authorize");
        restarting.config = std::sync::Arc::new(config);
        let Answer::Undecided {
            reason,
            upstream_status,
        } = answer(&f, &restarting).await
        else {
            panic!("an unreachable Studio gave no decision");
        };
        assert_eq!(upstream_status, None);
        assert!(
            reason.starts_with("authorization unavailable: error sending request"),
            "{reason}"
        );
    }

    /// Studio accepts the connection and does not answer in time.
    #[tokio::test]
    async fn a_studio_that_does_not_answer_in_time_gave_no_decision() {
        let f = fixture().await;
        *f.state.studio_delay.lock().expect("delay") = Some(ANSWER + Duration::from_secs(2));
        let asked = std::time::Instant::now();
        assert!(matches!(answer(&f, &f.app).await, Answer::Undecided { .. }));
        assert!(asked.elapsed() < ANSWER + Duration::from_secs(1));
    }

    #[test]
    fn the_waits_without_a_decision_grow_to_the_normal_interval() {
        let every = Duration::from_secs(25);
        for (asked, full) in [(0, 2), (1, 4), (2, 8), (3, 16), (4, 25), (40, 25)] {
            let full = Duration::from_secs(full);
            for _ in 0..50 {
                let wait = retry_after(asked, every);
                assert!(wait >= full / 2 && wait <= full, "{asked}: {wait:?}");
            }
        }
        // A deployment that rechecks more often never waits longer than its interval.
        assert!(retry_after(3, Duration::from_secs(1)) <= Duration::from_secs(1));
    }

    fn watch(f: &Fixture, token: Current) -> Watch {
        let (binding, context, operation) = call(f);
        Watch {
            app: f.app.clone(),
            binding,
            context,
            operation,
            token,
            ended: Ended::default(),
        }
    }

    /// The call takes a newer token while a slow ask is under way. The ask ends without
    /// a decision after the token it presented expired. The call holds a valid token,
    /// so it stays open.
    #[tokio::test]
    async fn a_token_taken_during_an_ask_counts_when_the_ask_gives_no_decision() {
        use crate::stream_token::Held;
        let f = fixture().await;
        studio_answers(&f, Some(StatusCode::SERVICE_UNAVAILABLE));
        *f.state.studio_delay.lock().expect("delay") = Some(Duration::from_millis(2500));
        let opened = Instant::now();
        let token = Current::new("opening".into(), opened + Duration::from_secs(2));
        let cancel = CancellationToken::new();
        let watching = tokio::spawn(watch(&f, token.clone()).run(cancel.clone()));
        // The first ask starts after one second and presents the opening token.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(*f.state.studio_asked.lock().expect("asked"), ["opening"]);
        token.replace(Held {
            token: "newer".into(),
            expires: opened + Duration::from_secs(300),
        });
        // That ask ends at 3.5 seconds, after the opening token expired.
        tokio::time::sleep(Duration::from_millis(3000)).await;
        assert!(!cancel.is_cancelled(), "the call holds a valid token");
        assert!(
            f.state
                .studio_asked
                .lock()
                .expect("asked")
                .contains(&"newer".to_owned()),
            "the next ask presents the newer token"
        );
        cancel.cancel();
        watching.await.expect("watchdog stops");
    }

    /// The same without a newer token: the call ends when the token it holds expires.
    #[tokio::test]
    async fn a_call_ends_when_its_token_expires_without_a_decision() {
        let f = fixture().await;
        studio_answers(&f, Some(StatusCode::SERVICE_UNAVAILABLE));
        let opened = Instant::now();
        let token = Current::new("opening".into(), opened + Duration::from_millis(2500));
        let cancel = CancellationToken::new();
        let watching = tokio::spawn(watch(&f, token).run(cancel.clone()));
        tokio::time::sleep(Duration::from_millis(2000)).await;
        assert!(!cancel.is_cancelled(), "the token is still valid");
        tokio::time::timeout(Duration::from_secs(2), cancel.cancelled())
            .await
            .expect("the call ends at the token's expiry");
        assert!(opened.elapsed() >= Duration::from_millis(2500));
        watching.await.expect("watchdog stops");
    }

    /// The tenant's enrollment is this service's own record: a change needs no answer
    /// from Studio to end a call.
    #[tokio::test]
    async fn a_tenant_that_is_no_longer_enrolled_is_a_refusal() {
        let f = fixture().await;
        studio_answers(&f, Some(StatusCode::SERVICE_UNAVAILABLE));
        let (mut binding, context, operation) = call(&f);
        binding.workspace_id = "another".into();
        let token = mint(&f.state, RUNTIME);
        assert_eq!(
            ask(&f.app, &binding, &context, &operation, &token).await,
            Answer::Refused {
                reason: "tenant identity changed".into(),
                expired: false,
                upstream_status: None,
            }
        );
    }
}
