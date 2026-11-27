//! Named delivery sandbox sizes (decision "Delivery sandboxes have a size and a Docker
//! setting"). An operator declares, per owner placement, which sizes besides its base
//! one the lifecycle owner may place. Each declared size is its own operator-pinned
//! template, named `<template>-<size>`, with the base placement's image and policy and
//! the size's CPU and memory. Callers still cannot choose free-form resources.
use serde::Deserialize;

/// One named size. People see the label; templates and configuration use the name.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxSize {
    /// 2 vCPU, 4 GiB.
    Small,
    /// 4 vCPU, 8 GiB: every owner placement's base size today.
    Standard,
    /// 8 vCPU, 16 GiB.
    Large,
    /// 8 vCPU, 32 GiB: the hosted ceiling with Docker (one `n2-standard-8` worker).
    ExtraLarge,
}

impl SandboxSize {
    pub const ALL: [Self; 4] = [Self::Small, Self::Standard, Self::Large, Self::ExtraLarge];

    /// The name in configuration and in a sized template's name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Standard => "standard",
            Self::Large => "large",
            Self::ExtraLarge => "extra-large",
        }
    }

    /// The operator capacity profile with this size's CPU and memory.
    pub fn profile(self) -> crate::config::SandboxResourceProfile {
        use crate::config::SandboxResourceProfile as Profile;
        match self {
            Self::Small => Profile::Owner2Cpu4Gib,
            Self::Standard => Profile::Owner4Cpu8Gib,
            Self::Large => Profile::Owner8Cpu16Gib,
            Self::ExtraLarge => Profile::Owner8Cpu32Gib,
        }
    }

    /// `<template>-<size>`: the template an owner names to place this size.
    pub fn template(self, base: &str) -> String {
        format!("{base}-{}", self.name())
    }

    /// The base template and size a sized template name stands for, if it is one.
    pub fn split(template: &str) -> Option<(&str, Self)> {
        // Longest names first: `extra-large` also ends in `large`.
        Self::ALL.into_iter().rev().find_map(|size| {
            template
                .strip_suffix(size.name())
                .and_then(|base| base.strip_suffix('-'))
                .filter(|base| !base.is_empty())
                .map(|base| (base, size))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::SandboxSize;

    #[test]
    fn sized_templates_name_their_base_and_size() {
        for size in SandboxSize::ALL {
            let name = size.template("thread-minion");
            assert_eq!(SandboxSize::split(&name), Some(("thread-minion", size)));
        }
        assert_eq!(SandboxSize::split("thread-minion"), None);
        assert_eq!(SandboxSize::split("-large"), None);
        assert_eq!(
            SandboxSize::split("thread-minion-extra-large"),
            Some(("thread-minion", SandboxSize::ExtraLarge))
        );
        assert!(serde_json::from_str::<SandboxSize>("\"huge\"").is_err());
    }

    #[test]
    fn sizes_have_the_decided_cpu_and_memory() {
        let shapes: Vec<_> = SandboxSize::ALL
            .into_iter()
            .map(|size| {
                let resources = size.profile().resources();
                (resources.cpu, resources.memory)
            })
            .collect();
        assert_eq!(
            shapes,
            [("2", "4Gi"), ("4", "8Gi"), ("8", "16Gi"), ("8", "32Gi")]
                .map(|(cpu, memory)| (cpu.to_owned(), memory.to_owned()))
        );
    }
}
