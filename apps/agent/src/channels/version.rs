//! `GET /version`: which component this process is, from which source, in which
//! process, and which interface levels it serves. A release reads it to tell the agent it
//! started from the one it replaces; Studio reads `agent-harness` to learn what a running
//! agent understands, since a sandbox keeps the agent it started with across releases.
use adam::channel::{
    compiled_channel::Channel,
    define_channel::{ChannelDefinition, define_channel},
    http::ChannelResponse,
    routes::get,
};
use system_service_lifecycle::version::Version;

/// The `agent-harness` levels this build serves, as `contracts/interfaces.json` declares
/// them (a test keeps the two equal). Level 8 is the signed speaker: a participant's turn
/// acts as them, so Studio sends one only to an agent that reports 8.
const AGENT_HARNESS: (u64, u64) = (4, 10);

pub fn channel() -> Channel {
    define_channel(ChannelDefinition::<()>::new(vec![get(
        "/version",
        |_, _| async { Ok(ChannelResponse::ok_json(version())) },
    )]))
}

/// Resolved once: an executable replaced in place must not change this process's answer.
pub(crate) fn version() -> &'static Version {
    static VERSION: std::sync::OnceLock<Version> = std::sync::OnceLock::new();
    VERSION.get_or_init(|| {
        let mut version = Version::of("agent", option_env!("GIT_SHA"));
        let (min, max) = AGENT_HARNESS;
        version.interfaces.insert(
            "agent-harness".into(),
            serde_json::json!({"serves": {"min": min, "max": max}}),
        );
        version
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_reports_the_declared_agent_harness_levels() {
        let declared: serde_json::Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../contracts/interfaces.json"
        )))
        .unwrap();
        let reported = serde_json::to_value(version()).unwrap();
        assert_eq!(reported["component"], "agent");
        assert_eq!(
            reported["interfaces"]["agent-harness"]["serves"],
            declared["interfaces"]["agent-harness"]["serves"],
            "raise AGENT_HARNESS with the contract's agent-harness serves"
        );
    }
}
