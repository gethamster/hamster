//! A delivery sandbox's named size (decision "Delivery sandboxes have a size and a
//! Docker setting"). Sandbox access admits a size an operator declared as the template
//! `<template>-<size>`; the base template is the Standard size.
//!
//! A thread sandbox that ran out of memory steps up one size: the owner moves it with
//! the journaled transfer it uses for the move to Docker. Phase 1 stops at Large; a
//! project's largest size replaces [`STEP_UP_CEILING`] with Settings > Delivery.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
pub enum Size {
    Small,
    /// Every placement's base template.
    #[default]
    Standard,
    Large,
    ExtraLarge,
}

/// The largest size a sandbox steps up to by itself, for now.
pub const STEP_UP_CEILING: Size = Size::Large;

impl Size {
    pub fn is_standard(&self) -> bool {
        *self == Self::Standard
    }

    /// The name people see, as in "Moved this sandbox up to Large".
    pub fn label(self) -> &'static str {
        match self {
            Self::Small => "Small",
            Self::Standard => "Standard",
            Self::Large => "Large",
            Self::ExtraLarge => "Extra large",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Standard => "standard",
            Self::Large => "large",
            Self::ExtraLarge => "extra-large",
        }
    }

    /// The operator template that places `base` at this size.
    pub fn template(self, base: &str) -> String {
        match self {
            Self::Standard => base.to_owned(),
            size => format!("{base}-{}", size.name()),
        }
    }

    /// The next size up, within the step-up ceiling.
    pub fn step_up(self) -> Option<Self> {
        let next = match self {
            Self::Small => Self::Standard,
            Self::Standard => Self::Large,
            Self::Large => Self::ExtraLarge,
            Self::ExtraLarge => return None,
        };
        (next <= STEP_UP_CEILING).then_some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::Size;

    #[test]
    fn a_sandbox_steps_up_one_size_and_stops_at_large() {
        assert_eq!(Size::default(), Size::Standard);
        assert_eq!(Size::Small.step_up(), Some(Size::Standard));
        assert_eq!(Size::Standard.step_up(), Some(Size::Large));
        assert_eq!(Size::Large.step_up(), None);
        assert_eq!(Size::ExtraLarge.step_up(), None);
    }

    #[test]
    fn sized_templates_match_what_sandbox_access_admits() {
        assert_eq!(Size::Standard.template("thread-minion"), "thread-minion");
        assert_eq!(Size::Large.template("thread-minion"), "thread-minion-large");
        assert_eq!(
            Size::ExtraLarge.template("thread-minion"),
            "thread-minion-extra-large"
        );
        assert_eq!(
            serde_json::to_string(&Size::ExtraLarge).unwrap(),
            "\"extra-large\""
        );
    }
}
