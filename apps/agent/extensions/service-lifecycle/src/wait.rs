//! One bounded wait for a callee that is being restarted or replaced.
//!
//! A call that never reached its callee did nothing, so it is sent again for any method.
//! A call whose outcome is unknown is sent again only when it carries an operation ID
//! that the callee deduplicates on. Anything the callee answered is final.
//!
//! Exactly one layer on a call path owns the wait. A layer above or below it that also
//! waits multiplies the delay: a relay that waits makes each of its caller's attempts
//! slow, and a caller that retries a status its transport already waited out starts the
//! wait again. A layer that does not own the wait reports [`Reach::Unreached`] to the one
//! that does (see [`UNREACHED_CODE`]).
use std::{future::Future, time::Duration};

/// How long a caller waits for an absent callee, and how often it asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wait {
    /// The pause before the second attempt. Each later pause doubles, up to `cap`.
    pub first: Duration,
    pub cap: Duration,
    /// No attempt starts after this much time has passed since the first one.
    pub budget: Duration,
}

impl Wait {
    /// The wait of the caller that started the work. A singleton (the thread owner, a
    /// gateway, the identity service) restarts well inside it.
    pub const CALLER: Self = Self {
        first: Duration::from_millis(250),
        cap: Duration::from_secs(2),
        budget: Duration::from_secs(45),
    };

    /// The wait of a relay inside a request that its own caller is timing. It stays
    /// under that caller's 30-second request timeout, so the caller receives the relay's
    /// answer and never has to guess whether the call was sent.
    pub const RELAY: Self = Self {
        first: Duration::from_millis(250),
        cap: Duration::from_secs(2),
        budget: Duration::from_secs(20),
    };
}

/// How far a failed call got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// The callee never received the call: no connection was made, or a relay in front
    /// of it said so.
    Unreached,
    /// The call may have been received: it was sent and no complete answer came back.
    Unknown,
    /// The callee answered. Waiting would not change its answer.
    Answered,
}

/// Whether the callee can recognise a call it has already received.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Call {
    /// No operation ID: a second send could repeat the effect.
    Plain,
    /// Carries an operation ID the callee deduplicates on, or only reads.
    Identified,
}

impl Call {
    /// Whether a call that failed with `reach` is sent again.
    pub fn resends(self, reach: Reach) -> bool {
        match reach {
            Reach::Unreached => true,
            Reach::Unknown => self == Self::Identified,
            Reach::Answered => false,
        }
    }
}

/// The `code` a relay puts in the JSON body of a 503 when it did not hand the call to
/// the callee. A caller reads it with [`unreached_reply`] and may send any call again.
pub const UNREACHED_CODE: &str = "callee_unreached";

/// Whether a relay's reply says it never handed the call to the callee.
pub fn unreached_reply(status: u16, body: Option<&serde_json::Value>) -> bool {
    status == 503 && body.is_some_and(|body| body["code"] == UNREACHED_CODE)
}

/// Whether a status comes from a proxy that had no callee to give the call to. Use it
/// only where the callee itself never answers with these statuses.
pub fn proxy_unreached(status: u16) -> bool {
    matches!(status, 502..=504)
}

/// How far a request got when the HTTP client failed without a response.
pub fn reach_of(error: &reqwest::Error) -> Reach {
    if error.is_connect() {
        Reach::Unreached
    } else {
        Reach::Unknown
    }
}

/// Whether `error` is a connection that was never made: its cause is an I/O error that
/// can only happen before a request is written (refused, no route, a connect that timed
/// out). For clients that do not say so themselves, such as a gRPC channel.
pub fn connect_failed(error: &(dyn std::error::Error + 'static)) -> bool {
    use std::io::ErrorKind;
    let mut cause = Some(error);
    while let Some(error) = cause {
        if let Some(io) = error.downcast_ref::<std::io::Error>() {
            return matches!(
                io.kind(),
                ErrorKind::ConnectionRefused
                    | ErrorKind::HostUnreachable
                    | ErrorKind::NetworkUnreachable
                    | ErrorKind::AddrNotAvailable
                    | ErrorKind::TimedOut
            );
        }
        cause = error.source();
    }
    false
}

/// The pauses of one wait. The layer that owns a wait asks it before each new attempt.
#[derive(Debug)]
pub struct Backoff {
    wait: Wait,
    started: tokio::time::Instant,
    delay: Duration,
}

impl Backoff {
    pub fn start(wait: Wait) -> Self {
        Self {
            wait,
            started: tokio::time::Instant::now(),
            delay: wait.first,
        }
    }

    /// The pause before the next attempt, or `None` when the budget is used up.
    pub fn next_delay(&mut self) -> Option<Duration> {
        let delay = self.delay;
        if self.started.elapsed() + delay > self.wait.budget {
            return None;
        }
        self.delay = (delay * 2).min(self.wait.cap);
        Some(delay)
    }

    /// Sleeps for the next pause. `false` means the budget is used up and the caller
    /// reports the failure it has.
    pub async fn pause(&mut self) -> bool {
        match self.next_delay() {
            Some(delay) => {
                tokio::time::sleep(delay).await;
                true
            }
            None => false,
        }
    }
}

/// A failed attempt and how far it got.
#[derive(Debug)]
pub struct Failed<E> {
    pub reach: Reach,
    pub error: E,
}

impl<E> Failed<E> {
    pub fn unreached(error: E) -> Self {
        Self {
            reach: Reach::Unreached,
            error,
        }
    }

    pub fn unknown(error: E) -> Self {
        Self {
            reach: Reach::Unknown,
            error,
        }
    }

    pub fn answered(error: E) -> Self {
        Self {
            reach: Reach::Answered,
            error,
        }
    }
}

/// Runs `attempt` until it succeeds, fails with an outcome `call` does not send again,
/// or `wait` is used up. The error is the last attempt's.
pub async fn ride_through<T, E, F, Fut>(wait: Wait, call: Call, mut attempt: F) -> Result<T, E>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, Failed<E>>>,
{
    let mut backoff = Backoff::start(wait);
    loop {
        let failed = match attempt().await {
            Ok(value) => return Ok(value),
            Err(failed) => failed,
        };
        if !call.resends(failed.reach) || !backoff.pause().await {
            return Err(failed.error);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    async fn run(call: Call, reach: Reach, succeed_on: u32) -> (Result<u32, &'static str>, u32) {
        let attempts = AtomicU32::new(0);
        let result = ride_through(Wait::CALLER, call, || async {
            let attempt = attempts.fetch_add(1, Ordering::SeqCst) + 1;
            if attempt >= succeed_on {
                Ok(attempt)
            } else {
                Err(Failed {
                    reach,
                    error: "down",
                })
            }
        })
        .await;
        (result, attempts.load(Ordering::SeqCst))
    }

    #[tokio::test(start_paused = true)]
    async fn an_unreached_call_is_sent_again_for_any_method_until_the_callee_returns() {
        assert_eq!(run(Call::Plain, Reach::Unreached, 4).await, (Ok(4), 4));
    }

    #[tokio::test(start_paused = true)]
    async fn an_unknown_outcome_is_sent_again_only_with_an_operation_id() {
        assert_eq!(run(Call::Plain, Reach::Unknown, 2).await, (Err("down"), 1));
        assert_eq!(run(Call::Identified, Reach::Unknown, 2).await, (Ok(2), 2));
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_is_final() {
        assert_eq!(
            run(Call::Identified, Reach::Answered, 2).await,
            (Err("down"), 1)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_wait_ends_inside_its_budget() {
        let started = tokio::time::Instant::now();
        let (result, attempts) = run(Call::Plain, Reach::Unreached, u32::MAX).await;
        assert_eq!(result, Err("down"));
        assert!(started.elapsed() <= Wait::CALLER.budget);
        assert!(started.elapsed() >= Wait::CALLER.budget - Wait::CALLER.cap);
        // 250 ms, 500 ms, 1 s, then 2 s pauses.
        assert!((20..=26).contains(&attempts), "{attempts} attempts");
    }

    #[test]
    fn only_a_connection_that_was_never_made_counts_as_a_failed_connect() {
        use std::io::{Error, ErrorKind};
        #[derive(Debug)]
        struct Wrapped(Error);
        impl std::fmt::Display for Wrapped {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("transport error")
            }
        }
        impl std::error::Error for Wrapped {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                Some(&self.0)
            }
        }
        assert!(connect_failed(&Wrapped(Error::from(
            ErrorKind::ConnectionRefused
        ))));
        // A reset can follow a request the callee already read; bad TLS is not an outage.
        assert!(!connect_failed(&Wrapped(Error::from(
            ErrorKind::ConnectionReset
        ))));
        assert!(!connect_failed(&Wrapped(Error::from(
            ErrorKind::InvalidData
        ))));
    }

    #[test]
    fn only_a_marked_503_says_the_relay_did_not_hand_the_call_on() {
        let marked = serde_json::json!({"error":"x","code":UNREACHED_CODE});
        assert!(unreached_reply(503, Some(&marked)));
        assert!(!unreached_reply(504, Some(&marked)));
        assert!(!unreached_reply(
            503,
            Some(&serde_json::json!({"error":"x"}))
        ));
        assert!(!unreached_reply(503, None));
    }
}
