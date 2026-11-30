//! The standard thread image selected at sandbox creation admission.
use crate::config::{Config, THREAD_TEMPLATE};
use serde::{Deserialize, Serialize};

pub const HEADER: &str = "x-system-start-image";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "source", rename_all = "kebab-case", deny_unknown_fields)]
pub enum StartImage {
    ThreadImage { image: String, reason: Reason },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    StandardImage,
}

/// Resolve only an explicitly configured thread placement.
pub fn decide(config: &Config, template: &str) -> Option<StartImage> {
    let base = crate::sizes::SandboxSize::split(template).map_or(template, |(base, _)| base);
    if base != THREAD_TEMPLATE {
        return None;
    }
    Some(StartImage::ThreadImage {
        image: config.thread_image()?.to_owned(),
        reason: Reason::StandardImage,
    })
}

impl StartImage {
    pub fn header_value(&self) -> Option<axum::http::HeaderValue> {
        serde_json::to_string(self)
            .ok()
            .and_then(|json| axum::http::HeaderValue::from_str(&json).ok())
    }
}

#[cfg(test)]
#[path = "start_image_tests.rs"]
mod tests;
