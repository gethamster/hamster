//! Explicit, resumable acceptance. Receipts are evidence, never authorizations.
pub mod browser;
mod browser_v2;
mod core;
pub mod examples;
mod flow;
mod gates;
pub mod git;
mod probe_support;
mod publication;
mod review;
mod revision;
pub(crate) mod source;
mod suite;

pub use flow::run;
