//! Provider presence for a recorded environment (ADR 0010). Only a provider
//! answer that the exact recorded sandbox no longer exists counts as loss.
//! Gateway, credential, transport and startup states are retried, never
//! reported as loss, so a restarting provider cannot trigger replacement.
use super::placement::{Phase, Sandbox};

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
    /// The exact recorded sandbox reached the provider's terminal Error phase
    /// (for example, the runtime stopped it); it never serves again.
    Failed(String),
    /// The exact recorded sandbox is being deleted, but still exists.
    Deleting,
    /// The provider confirmed the recorded sandbox is gone.
    Missing(&'static str),
    /// The provider could not be asked or did not answer conclusively.
    Unknown(String),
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
            Phase::Failed => Presence::Failed(format!("{:?}", Phase::Failed)),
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
            Presence::Failed("Failed".into())
        );
        assert_eq!(
            classify(None, sandbox("a", Phase::Failed)),
            Presence::Failed("Failed".into())
        );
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
                })),
            )
        };
        assert_eq!(unplaced(Phase::Provisioning), Presence::Unschedulable);
        assert_eq!(unplaced(Phase::Starting), Presence::Unschedulable);
        assert_eq!(unplaced(Phase::Ready), Presence::Ready);
        assert_eq!(unplaced(Phase::Failed), Presence::Failed("Failed".into()));
    }
}
