//! Provider presence for a recorded environment (ADR 0010). Only a provider
//! answer that the exact recorded sandbox no longer exists counts as loss.
//! Gateway, credential, transport and startup states are retried, never
//! reported as loss, so a restarting provider cannot trigger replacement.
use super::openshell::Sandbox;

/// What the provider says about one recorded sandbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Presence {
    /// The exact recorded sandbox is running.
    Ready,
    /// The exact recorded sandbox is stopped; a recorded wake restarts it.
    Stopped,
    /// The sandbox exists but is still starting or in a provider-specific phase.
    Starting(String),
    /// The provider confirmed the recorded sandbox is gone.
    Missing(&'static str),
    /// The provider could not be asked or did not answer conclusively.
    Unknown(String),
}

/// OpenShell reports gRPC NotFound for a sandbox name it does not hold. Any other
/// failure (unknown gateway, expired credential, connection refused) is transient.
pub fn confirms_missing(error: &str) -> bool {
    error.contains("sandbox not found") || error.contains("Some requested entity was not found")
}

/// Classifies a provider lookup against the sandbox ID the owner recorded.
pub fn classify(recorded: Option<&str>, lookup: Result<Sandbox, String>) -> Presence {
    match lookup {
        Ok(sandbox) if recorded.is_some_and(|id| id != sandbox.id) => {
            // Names are unique: another sandbox under this name means ours is gone.
            Presence::Missing("recorded sandbox replaced under its name")
        }
        Ok(sandbox) => match sandbox.phase.as_str() {
            "Ready" => Presence::Ready,
            "Stopped" => Presence::Stopped,
            other => Presence::Starting(other.to_owned()),
        },
        Err(error) if confirms_missing(&error) => {
            Presence::Missing("provider confirmed the sandbox is missing")
        }
        Err(error) => Presence::Unknown(error.chars().take(200).collect()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sandbox(id: &str, phase: &str) -> Result<Sandbox, String> {
        Ok(Sandbox {
            id: id.into(),
            phase: phase.into(),
        })
    }

    #[test]
    fn only_a_provider_not_found_answer_is_loss() {
        // Observed from openshell 0.1.6-system.1 for a missing sandbox name.
        let not_found = "openshell sandbox get failed (exit status: 1): Error:   × code: 'Some requested entity was not found', message: \"sandbox not found\"";
        assert_eq!(
            classify(Some("a"), Err(not_found.into())),
            Presence::Missing("provider confirmed the sandbox is missing")
        );
        for transient in [
            "openshell sandbox get failed (exit status: 1): Error:   × Unknown gateway 'g'.",
            "openshell sandbox get timed out",
            "openshell sandbox get failed: transport error: connection refused",
            "gateway identity token expired",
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
        assert_eq!(classify(Some("a"), sandbox("a", "Ready")), Presence::Ready);
        assert_eq!(
            classify(Some("a"), sandbox("a", "Stopped")),
            Presence::Stopped
        );
        assert_eq!(
            classify(Some("a"), sandbox("a", "Provisioning")),
            Presence::Starting("Provisioning".into())
        );
        assert!(matches!(
            classify(Some("a"), sandbox("b", "Ready")),
            Presence::Missing(_)
        ));
    }
}
