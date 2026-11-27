//! A delivery sandbox's named size (decision "Delivery sandboxes have a size and a
//! Docker setting"). Sandbox access admits a size an operator declared as the template
//! `<template>-<size>`; the base template is the Standard size.
//!
//! A thread sandbox that ran out of memory steps up one size: the owner moves it with
//! the journaled transfer it uses for the move to Docker, never above its project's
//! largest size (Settings > Delivery, [`Delivery`]); [`STEP_UP_CEILING`] where Studio
//! names none.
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

    pub fn name(self) -> &'static str {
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

    /// The next size up, never above `largest`.
    pub fn step_up_to(self, largest: Self) -> Option<Self> {
        let next = match self {
            Self::Small => Self::Standard,
            Self::Standard => Self::Large,
            Self::Large => Self::ExtraLarge,
            Self::ExtraLarge => return None,
        };
        (next <= largest).then_some(next)
    }

    /// `small,standard,…`, as an operator lists the sizes a host may place.
    pub fn parse_list(value: &str) -> anyhow::Result<Vec<Self>> {
        let mut sizes = Vec::new();
        for name in value
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            let size: Self = serde_json::from_value(serde_json::Value::String(name.into()))
                .map_err(|_| {
                    anyhow::anyhow!(
                        "--thread-sizes names small, standard, large or extra-large, not {name}"
                    )
                })?;
            if !sizes.contains(&size) {
                sizes.push(size);
            }
        }
        sizes.sort();
        Ok(sizes)
    }
}

/// A project's Docker setting (Settings > Delivery). People read "with Docker" for the
/// Docker runtime and "without Docker" for the standard one.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DockerMode {
    /// The sandbox moves to Docker the first time its work runs docker.
    #[default]
    Automatic,
    /// Every new sandbox starts on the Docker runtime.
    Always,
    /// The docker command says Docker is off; the sandbox never moves to Docker.
    Off,
}

/// What a thread's project set in Settings > Delivery, as Studio hands it over with the
/// thread's work (`delivery`). Studio sends only sizes this host offers. Work without it
/// (an older Studio) keeps the earlier behaviour: Standard, Automatic, up to Large.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Delivery {
    #[serde(default)]
    pub docker: DockerMode,
    #[serde(default)]
    pub size: Size,
    #[serde(default = "ceiling")]
    pub largest_size: Size,
}

fn ceiling() -> Size {
    STEP_UP_CEILING
}

impl Default for Delivery {
    fn default() -> Self {
        Self {
            docker: DockerMode::Automatic,
            size: Size::Standard,
            largest_size: STEP_UP_CEILING,
        }
    }
}

impl Delivery {
    /// The settings in a thread's work, or the defaults when it carries none or a shape
    /// this owner does not know.
    pub fn of(work: &serde_json::Value) -> Self {
        work.get("delivery")
            .and_then(|delivery| serde_json::from_value(delivery.clone()).ok())
            .unwrap_or_default()
    }
}

/// What the thread image's docker gate does (`/sandbox/.system-minion/docker`): `off`
/// prints that Docker is off, `request` asks to move to Docker, `on` runs Docker here.
pub fn docker_gate(mode: DockerMode, on_docker_runtime: bool) -> &'static str {
    match (mode, on_docker_runtime) {
        (DockerMode::Off, _) => "off",
        (_, true) => "on",
        (_, false) => "request",
    }
}

#[cfg(test)]
mod tests {
    use super::{Delivery, DockerMode, Size, docker_gate};

    #[test]
    fn a_project_sets_the_start_size_the_ceiling_and_docker() {
        let work = serde_json::json!({"delivery":{"docker":"off","size":"small","largestSize":"extra-large"}});
        let delivery = Delivery::of(&work);
        assert_eq!(
            (delivery.docker, delivery.size, delivery.largest_size),
            (DockerMode::Off, Size::Small, Size::ExtraLarge)
        );
        assert_eq!(
            Size::Large.step_up_to(delivery.largest_size),
            Some(Size::ExtraLarge)
        );
        assert_eq!(Size::Standard.step_up_to(Size::Standard), None);
        // An older Studio sends nothing: Standard, Automatic, up to Large.
        assert_eq!(Delivery::of(&serde_json::json!({})), Delivery::default());
        assert_eq!(Delivery::default().largest_size, Size::Large);
        assert_eq!(
            Delivery::of(&serde_json::json!({"delivery":{"docker":"sometimes"}})),
            Delivery::default()
        );
    }

    #[test]
    fn the_docker_gate_follows_the_setting_and_the_runtime() {
        assert_eq!(docker_gate(DockerMode::Off, true), "off");
        assert_eq!(docker_gate(DockerMode::Automatic, false), "request");
        assert_eq!(docker_gate(DockerMode::Always, true), "on");
        assert_eq!(
            Size::parse_list("large, standard,small,large").unwrap(),
            [Size::Small, Size::Standard, Size::Large]
        );
        assert!(Size::parse_list("huge").is_err());
    }

    #[test]
    fn a_sandbox_steps_up_one_size_and_stops_at_large() {
        assert_eq!(Size::default(), Size::Standard);
        let up = |size: Size| size.step_up_to(super::STEP_UP_CEILING);
        assert_eq!(up(Size::Small), Some(Size::Standard));
        assert_eq!(up(Size::Standard), Some(Size::Large));
        assert_eq!(up(Size::Large), None);
        assert_eq!(up(Size::ExtraLarge), None);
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
