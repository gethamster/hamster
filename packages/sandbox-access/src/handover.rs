//! The handover of a release that starts the next instance of this service beside
//! the instance it replaces.
//!
//! A platform that does this asks the old instance to stop at about the time it
//! starts the new one. An instance that was told a handover time ([`VARIABLE`])
//! answers a stop request in two steps. First it serves exactly as before, hosted
//! model calls included, for that time, so that the next instance can start and the
//! platform can send new connections to it. Then it stops as every instance does
//! ([`crate::drain`]).
//!
//! Without the variable there is no first step. A platform that stops one instance
//! before it starts the next (systemd, a Recreate rollout) must not set it: the time
//! would only delay the restart.
use std::time::Duration;

/// The environment variable with the time, in seconds, that this instance serves
/// after a stop request before its stop begins.
pub const VARIABLE: &str = "SANDBOX_ACCESS_HANDOVER_SECONDS";

/// The longest handover time. With [`crate::drain::BOUND`] it stays below the two
/// minutes that the platforms give a stop.
pub const LONGEST: Duration = Duration::from_secs(60);

/// The time that [`VARIABLE`] asks for. No value is no handover time.
pub fn time(configured: Option<&str>) -> anyhow::Result<Duration> {
    let Some(value) = configured.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(Duration::ZERO);
    };
    let time = value
        .parse()
        .map(Duration::from_secs)
        .map_err(|_| anyhow::anyhow!("{VARIABLE} must be a whole number of seconds"))?;
    anyhow::ensure!(
        time <= LONGEST,
        "{VARIABLE} must be at most {} seconds",
        LONGEST.as_secs()
    );
    Ok(time)
}

/// After a stop request: returns when the handover time has passed. The caller
/// serves while this is pending.
pub async fn hand_over(time: Duration) {
    if time.is_zero() {
        return;
    }
    tracing::warn!(
        handover_seconds = time.as_secs(),
        "stop requested: serving for the handover time before the stop begins"
    );
    tokio::time::sleep(time).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_variable_is_a_bounded_number_of_seconds_and_no_value_is_no_time() {
        assert_eq!(time(None).expect("unset"), Duration::ZERO);
        assert_eq!(time(Some(" ")).expect("empty"), Duration::ZERO);
        assert_eq!(time(Some("20")).expect("seconds"), Duration::from_secs(20));
        assert_eq!(time(Some("60")).expect("the longest"), LONGEST);
        assert!(time(Some("61")).is_err());
        assert!(time(Some("20s")).is_err());
        assert!(time(Some("-1")).is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn a_stop_begins_after_the_handover_time() {
        let started = tokio::time::Instant::now();
        hand_over(Duration::ZERO).await;
        assert_eq!(started.elapsed(), Duration::ZERO);
        hand_over(Duration::from_secs(20)).await;
        assert_eq!(started.elapsed(), Duration::from_secs(20));
    }
}
