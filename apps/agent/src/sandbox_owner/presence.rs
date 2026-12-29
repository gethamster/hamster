//! Provider presence for a recorded environment (ADR 0010). Only a provider
//! answer that the exact recorded sandbox no longer exists counts as loss.
//! Gateway, credential, transport and startup states are retried, never
//! reported as loss, so a restarting provider cannot trigger replacement.
use super::placement::{Phase, Sandbox, Trouble};

/// What the provider says about one recorded sandbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Presence {
    /// The exact recorded sandbox is running.
    Ready,
    /// The exact recorded sandbox is stopped; a recorded wake restarts it.
    Stopped,
    /// The sandbox exists but is still starting or in a provider-specific phase.
    Starting(String),
    /// The sandbox exists but waits for a node to take it, as while its node pool
    /// scales up.
    Unschedulable,
    /// The controller waits for storage quota on this same sandbox.
    Quota,
    /// The provider put its start to sleep, as after five minutes without a node. It
    /// refuses to stop it, and takes another start of the same sandbox.
    Asleep,
    /// The sandbox cannot be placed: the volume behind its disk no longer exists.
    DiskLost,
    /// The exact recorded sandbox reached the provider's Error phase. Whether it can
    /// serve again depends on the cause.
    Failed(Failure),
    /// The exact recorded sandbox is being deleted, but still exists.
    Deleting,
    /// The provider confirmed the recorded sandbox is gone.
    Missing(&'static str),
    /// The provider could not be asked or did not answer conclusively.
    Unknown(String),
}

/// Why the provider reports a sandbox failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// It did not start before the provider's deadline. Its disk is untouched.
    StartTimedOut,
    /// The cluster no longer has it.
    Gone,
    /// Anything else, for example its container exited.
    Other,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::StartTimedOut => "Failed (its start timed out)",
            Self::Gone => "Failed (the cluster no longer has it)",
            Self::Other => "Failed",
        })
    }
}

/// Classifies a provider lookup against the sandbox ID the owner recorded.
/// `Ok(None)` is the provider's NotFound answer; any error is transient.
pub fn classify(recorded: Option<&str>, lookup: Result<Option<Sandbox>, String>) -> Presence {
    match lookup {
        Ok(Some(sandbox)) if recorded.is_some_and(|id| id != sandbox.id) => {
            // Names are unique: another sandbox under this name means ours is gone.
            Presence::Missing("recorded sandbox replaced under its name")
        }
        Ok(Some(sandbox)) => match sandbox.phase {
            Phase::Deleting => Presence::Deleting,
            Phase::Ready => Presence::Ready,
            Phase::Stopped => Presence::Stopped,
            Phase::Failed => Presence::Failed(match sandbox.trouble {
                Some(Trouble::StartTimedOut) => Failure::StartTimedOut,
                Some(Trouble::Gone) => Failure::Gone,
                Some(Trouble::Quota) => return Presence::Quota,
                Some(Trouble::DiskLost) => return Presence::DiskLost,
                None => Failure::Other,
            }),
            _ if sandbox.trouble == Some(Trouble::Quota) => Presence::Quota,
            _ if sandbox.trouble == Some(Trouble::DiskLost) => Presence::DiskLost,
            _ if sandbox.asleep => Presence::Asleep,
            _ if sandbox.unschedulable => Presence::Unschedulable,
            other => Presence::Starting(format!("{other:?}")),
        },
        Ok(None) => Presence::Missing("provider confirmed the sandbox is missing"),
        Err(error) => Presence::Unknown(error.chars().take(200).collect()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sandbox(id: &str, phase: Phase) -> Result<Option<Sandbox>, String> {
        Ok(Some(Sandbox {
            id: id.into(),
            phase,
            unschedulable: false,
            asleep: false,
            coming_up: false,
            trouble: None,
        }))
    }

    #[test]
    fn only_a_provider_not_found_answer_is_loss() {
        assert_eq!(
            classify(Some("a"), sandbox("a", Phase::Deleting)),
            Presence::Deleting
        );
        assert_eq!(
            classify(Some("a"), Ok(None)),
            Presence::Missing("provider confirmed the sandbox is missing")
        );
        for transient in [
            "OpenShell access unavailable",
            "OpenShell lookup returned PermissionDenied",
            "OpenShell request timed out",
        ] {
            assert!(
                matches!(
                    classify(Some("a"), Err(transient.into())),
                    Presence::Unknown(_)
                ),
                "{transient}"
            );
        }
    }

    #[test]
    fn phases_and_identity_are_distinguished() {
        assert_eq!(
            classify(Some("a"), sandbox("a", Phase::Ready)),
            Presence::Ready
        );
        assert_eq!(
            classify(Some("a"), sandbox("a", Phase::Stopped)),
            Presence::Stopped
        );
        assert_eq!(
            classify(Some("a"), sandbox("a", Phase::Provisioning)),
            Presence::Starting("Provisioning".into())
        );
        assert!(matches!(
            classify(Some("a"), sandbox("b", Phase::Ready)),
            Presence::Missing(_)
        ));
    }

    #[test]
    fn a_terminal_error_phase_is_failure_not_startup() {
        assert_eq!(
            classify(Some("a"), sandbox("a", Phase::Failed)),
            Presence::Failed(Failure::Other)
        );
        assert_eq!(
            classify(None, sandbox("a", Phase::Failed)),
            Presence::Failed(Failure::Other)
        );
    }

    #[test]
    fn a_failure_keeps_the_cause_the_provider_names() {
        let with = |phase, trouble| {
            let found = Sandbox {
                id: "a".into(),
                phase,
                unschedulable: true,
                asleep: false,
                coming_up: false,
                trouble: Some(trouble),
            };
            classify(Some("a"), Ok(Some(found)))
        };
        assert_eq!(
            with(Phase::Failed, Trouble::StartTimedOut),
            Presence::Failed(Failure::StartTimedOut)
        );
        assert_eq!(
            with(Phase::Failed, Trouble::Gone),
            Presence::Failed(Failure::Gone)
        );
        for phase in [Phase::Starting, Phase::Failed] {
            assert_eq!(with(phase, Trouble::DiskLost), Presence::DiskLost);
        }
        // A stopped or running sandbox is started or used, whatever an earlier start said.
        assert_eq!(with(Phase::Stopped, Trouble::DiskLost), Presence::Stopped);
        assert_eq!(with(Phase::Ready, Trouble::StartTimedOut), Presence::Ready);
    }

    #[test]
    fn a_sandbox_without_a_node_waits_for_one() {
        let unplaced = |phase| {
            classify(
                Some("a"),
                Ok(Some(Sandbox {
                    id: "a".into(),
                    phase,
                    unschedulable: true,
                    asleep: false,
                    coming_up: false,
                    trouble: None,
                })),
            )
        };
        assert_eq!(unplaced(Phase::Provisioning), Presence::Unschedulable);
        assert_eq!(unplaced(Phase::Starting), Presence::Unschedulable);
        assert_eq!(unplaced(Phase::Ready), Presence::Ready);
        assert_eq!(unplaced(Phase::Failed), Presence::Failed(Failure::Other));
    }

    #[test]
    fn a_start_put_to_sleep_is_told_from_one_that_asks_for_a_node() {
        let asleep = |trouble| {
            classify(
                Some("a"),
                Ok(Some(Sandbox {
                    id: "a".into(),
                    phase: Phase::Starting,
                    // What the scheduler last said of the pod that is gone.
                    unschedulable: true,
                    asleep: true,
                    coming_up: false,
                    trouble,
                })),
            )
        };
        assert_eq!(asleep(None), Presence::Asleep);
        assert_eq!(asleep(Some(Trouble::DiskLost)), Presence::DiskLost);
    }
}
