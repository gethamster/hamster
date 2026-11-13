//! `GET /version`: which component this process is, from which source, in which
//! process. A release reads it to tell the agent it started from the one it replaces.
use adam::channel::{
    compiled_channel::Channel,
    define_channel::{ChannelDefinition, define_channel},
    http::ChannelResponse,
    routes::get,
};
use system_service_lifecycle::version::Version;

pub fn channel() -> Channel {
    define_channel(ChannelDefinition::<()>::new(vec![get(
        "/version",
        |_, _| async { Ok(ChannelResponse::ok_json(version())) },
    )]))
}

/// Resolved once: an executable replaced in place must not change this process's answer.
pub(crate) fn version() -> &'static Version {
    static VERSION: std::sync::OnceLock<Version> = std::sync::OnceLock::new();
    VERSION.get_or_init(|| Version::of("agent", option_env!("GIT_SHA")))
}
