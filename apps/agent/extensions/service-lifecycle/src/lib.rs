//! What a service needs to be replaced without its callers noticing.
//!
//! A release replaces every service. Where two copies can run, the next one starts beside
//! the serving one ([`listener`]) and the old one drains when asked, after a handover
//! time where the platform still sends it connections ([`shutdown`]). Where
//! only one can run, its callers wait out the gap ([`wait`]). [`version`] says which
//! process answered, so an updater can tell the next instance from the one it replaces.
pub mod listener;
pub mod shutdown;
pub mod version;
pub mod wait;
