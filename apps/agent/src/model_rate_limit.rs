//! How a hosted model call waits out a rate limit.
//!
//! The model broker answers 429 when the provider rate limited the call (its 429, or a 503
//! with `Retry-After`), when the team's own share of the broker is full, and when calls that
//! still run hold the rest of the team's credit. Nothing ran, so a new call may be sent after
//! a wait. The wait follows the provider's guidance
//! (https://openrouter.ai/docs/api-reference/errors,
//! https://openrouter.ai/docs/api-reference/limits): honour `Retry-After` when it is
//! given (the broker passes on `Retry-After`, or the reset of a used-up `X-RateLimit-*`
//! limit), and back off exponentially when it is not. Without a hint each wait is drawn
//! from the upper half of an exponentially growing ceiling ("equal jitter"), so calls
//! that were limited together do not come back together, and no wait is so short that it
//! spends the provider's limit faster. Full jitter drew the first waits from zero: on
//! Foundry, 17 December 2026, they were 0.5, 1.1 and 1.5 seconds.
//!
//! This is the one layer that waits. Before it, a rate-limited call came back to Adam's
//! harness as a retryable error, whose short retries (0.5 s and 1 s) sent it again every
//! 1.5 s or so with no regard to the provider's hint. When the wait is used up the call
//! fails for the person (`exhausted`), and the harness neither retries nor reissues it,
//! so it does not start another round of waits on top of this one.
use adam::model::ModelError;
use std::time::Duration;

/// The ceiling of the first wait without a hint, which is drawn between half of it and all
/// of it. Each later ceiling is twice the one before.
pub(crate) const BASE: Duration = Duration::from_secs(4);
/// The largest ceiling of one wait without a hint.
pub(crate) const CAP: Duration = Duration::from_secs(45);
/// The longest one call waits for a rate limit, in total.
pub(crate) const BUDGET: Duration = Duration::from_secs(120);
/// The most waits for one call.
pub(crate) const MAX_WAITS: u32 = 8;

/// Who limited the call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Limiter {
    /// The model provider (the broker's 429 typed `model_provider_rate_limited`).
    Provider,
    /// The team's share of the model broker: 50 calls at once, 1,000 a minute.
    Broker,
    /// The team's credit: calls that still run hold the rest of it (the broker's 429 of class
    /// `credit_held`).
    Credit,
}

/// The waits of one call so far.
#[derive(Debug, Default)]
pub(crate) struct RateLimitWait {
    waited: Duration,
    waits: u32,
}

impl RateLimitWait {
    /// The wait before the next attempt, or `None` when the budget is used up. `asked` is
    /// the provider's `Retry-After`; `unit` is a random number in `[0, 1)`.
    pub(crate) fn next(&mut self, asked: Option<Duration>, unit: f64) -> Option<Duration> {
        if self.waits >= MAX_WAITS {
            return None;
        }
        let wait = match asked.filter(|asked| !asked.is_zero()) {
            Some(asked) => asked,
            None => {
                let ceiling = BASE.saturating_mul(1 << self.waits.min(16)).min(CAP);
                ceiling.mul_f64(0.5 + 0.5 * unit.clamp(0.0, 1.0))
            }
        };
        if self.waited.saturating_add(wait) > BUDGET {
            return None;
        }
        self.waited += wait;
        self.waits += 1;
        Some(wait)
    }
}

/// A random number in `[0, 1)` from the 53 low random bits of a version 4 UUID.
pub(crate) fn unit() -> f64 {
    let bits = uuid::Uuid::new_v4().as_u128() & ((1u128 << 53) - 1);
    bits as f64 / (1u64 << 53) as f64
}

/// The person-facing reason of a call the team's share of the model broker still turns away
/// when the wait is used up (Studio's `ModelRefusal::TeamModelCallsFull`).
pub(crate) const TEAM_MODEL_CALLS_FULL_REASON: &str = "team_model_calls_full";
/// The same, for credit that running calls still hold (`ModelRefusal::InstallationCreditHeld`).
pub(crate) const INSTALLATION_CREDIT_HELD_REASON: &str = "installation_credit_held";

/// The call that is still rate limited when the wait is used up. It did not run, and the
/// harness does not send it again: this layer already waited.
///
/// It is a typed reason for the person, as decision "a failed Chief turn carries one typed
/// failure" asks: the failed turn's `personFacingReason` names who limited the call. Studio
/// marks each of them retryable for the reader (a later message can succeed without anyone
/// changing anything). For the harness it is not retryable: Adam's inner retries and the
/// turn's reissues would each wait out the limit again, up to 120 seconds a time. A typed
/// refusal goes to the person instead, as Studio's own admission refusals do. Before, it was
/// an untyped call that did not start, which every reader showed as "Hamster could not start
/// the model call … ask the people who run this installation", not retryable.
/// The message stays in the agent's log only.
pub(crate) fn exhausted(limiter: Limiter, asked: Option<Duration>) -> ModelError {
    let (reason, message) = match (limiter, asked) {
        (Limiter::Provider, Some(asked)) if asked > BUDGET => (
            "team_model_busy",
            format!(
                "The model is busy right now. Try again after {} seconds.",
                asked.as_secs()
            ),
        ),
        (Limiter::Provider, _) => (
            "team_model_busy",
            "The model is busy right now. Try again in a few minutes.".to_owned(),
        ),
        (Limiter::Broker, _) => (
            TEAM_MODEL_CALLS_FULL_REASON,
            "Too many model calls are running for this team, so the model call did not run. Try again in a minute.".to_owned(),
        ),
        (Limiter::Credit, _) => (
            INSTALLATION_CREDIT_HELD_REASON,
            "The model calls already running hold the rest of the credit, so the model call did not run. Try again in a few minutes.".to_owned(),
        ),
    };
    // A task run has no person to tell, and Adam's session runtime hands a typed refusal in
    // a task run back to its durable step, which runs the turn again up to three times: each
    // round would wait out the limit again (four rounds of up to 120 seconds). So a task run
    // fails at once, as before, with the call that did not run.
    if matches!(
        adam::context::get_context(&adam::context::keys::MODE_KEY),
        Ok(Some(adam_protocol::RunMode::Task))
    ) {
        return ModelError::call_failed(message, adam_protocol::FailureEffect::None, false, None);
    }
    ModelError::AdmissionRefused {
        reason: reason.to_owned(),
        message,
        retryable: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waits(asked: &[Option<u64>], unit: f64) -> Vec<Option<u64>> {
        let mut wait = RateLimitWait::default();
        asked
            .iter()
            .map(|asked| {
                wait.next(asked.map(Duration::from_secs), unit)
                    .map(|d| d.as_millis() as u64)
            })
            .collect()
    }

    #[test]
    fn without_a_hint_each_wait_is_drawn_from_the_upper_half_of_a_doubling_capped_ceiling() {
        // At the top of each draw: 4, 8, 16, 32, then 45 s. The sixth no longer fits.
        assert_eq!(
            waits(&[None; 7], 0.999_999),
            [
                Some(3_999),
                Some(7_999),
                Some(15_999),
                Some(31_999),
                Some(44_999),
                None,
                None
            ]
        );
        assert_eq!(
            waits(&[None; 3], 0.5),
            [Some(3_000), Some(6_000), Some(12_000)]
        );
        // The shortest draw is half the ceiling: the first wait is never under 2 s.
        assert_eq!(waits(&[None; 2], 0.0), [Some(2_000), Some(4_000)]);
        // Never more than eight waits.
        assert_eq!(waits(&[None; 9], 0.0).iter().flatten().count(), 8);
    }

    #[test]
    fn a_hint_is_honoured_as_given_until_it_no_longer_fits() {
        assert_eq!(
            waits(&[Some(3), None, Some(60), Some(60)], 0.5),
            [Some(3_000), Some(6_000), Some(60_000), None]
        );
        // A zero hint is no hint.
        assert_eq!(waits(&[Some(0)], 0.5), [Some(3_000)]);
        // A hint longer than the whole budget fails at once.
        assert_eq!(waits(&[Some(121)], 0.5), [None]);
    }

    /// Every way the wait is used up reads as a typed reason for the person, never
    /// as a call that did not start, which readers show as "Hamster could not start the model
    /// call … ask the people who run this installation".
    #[test]
    fn a_used_up_wait_is_a_typed_reason_for_the_person() {
        use adam_harness::HarnessError;
        use adam_harness::model_call_error::{
            ModelCallErrorClass, ModelCallRecovery, classify_model_call_error,
            describe_model_call_failure, extract_model_call_error_details,
        };
        use adam_protocol::FailureCode;
        for (limiter, asked, reason) in [
            (Limiter::Provider, None, "team_model_busy"),
            (
                Limiter::Provider,
                Some(Duration::from_secs(3)),
                "team_model_busy",
            ),
            (
                Limiter::Provider,
                Some(Duration::from_secs(600)),
                "team_model_busy",
            ),
            (Limiter::Broker, None, TEAM_MODEL_CALLS_FULL_REASON),
            (Limiter::Credit, None, INSTALLATION_CREDIT_HELD_REASON),
        ] {
            let error = HarnessError::from(exhausted(limiter, asked));
            let failure = describe_model_call_failure(&error);
            assert_ne!(
                failure.code,
                FailureCode::ModelCallNotStarted,
                "{limiter:?}"
            );
            // Neither retried nor reissued by the harness: it goes to the person, whom
            // Studio tells to try again (`ModelRefusal::retryable`).
            assert!(!failure.retryable, "{limiter:?}");
            assert_eq!(failure.recovery, ModelCallRecovery::Person, "{limiter:?}");
            assert_ne!(
                classify_model_call_error(&error),
                ModelCallErrorClass::Retry,
                "{limiter:?}"
            );
            let details = extract_model_call_error_details(&error);
            assert_eq!(details["personFacingReason"], reason, "{limiter:?}");
        }
    }

    #[test]
    fn units_are_in_range() {
        for _ in 0..1000 {
            let u = unit();
            assert!((0.0..1.0).contains(&u), "{u}");
        }
    }
}
