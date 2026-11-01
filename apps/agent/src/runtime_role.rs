//! Selects one authored agent without broadening an owner-prepared sandbox role.
use anyhow::{Result, bail, ensure};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    Discovery,
    Delivery,
}

impl Role {
    pub(crate) fn select(
        requested: Option<&str>,
        binding: Option<&str>,
        runtime: bool,
    ) -> Result<Self> {
        let bound = match binding {
            Some("thread") => Some(Self::Delivery),
            Some("workspace") => Some(Self::Discovery),
            Some(_) => bail!("unsupported agent binding kind"),
            None => None,
        };
        let selected = match requested {
            None => bound.unwrap_or(Self::Discovery),
            Some("discovery") => Self::Discovery,
            Some("delivery") => Self::Delivery,
            Some(_) => bail!("SYSTEM_AGENT_ROLE must be discovery or delivery"),
        };
        ensure!(
            bound.is_none_or(|role| role == selected),
            "Agent role conflicts with its prepared binding"
        );
        ensure!(
            !runtime || selected != Self::Delivery || bound == Some(Self::Delivery),
            "Delivery runtime requires a prepared thread binding in SYSTEM_MINION_CONFIG"
        );
        Ok(selected)
    }
}

#[cfg(test)]
mod tests {
    use super::Role;

    #[test]
    fn prepared_binding_selects_its_own_agent() {
        assert_eq!(
            Role::select(None, Some("thread"), true).unwrap(),
            Role::Delivery
        );
        assert_eq!(
            Role::select(None, Some("workspace"), true).unwrap(),
            Role::Discovery
        );
        assert_eq!(Role::select(None, None, true).unwrap(), Role::Discovery);
    }

    #[test]
    fn role_override_cannot_change_a_prepared_sandbox() {
        assert!(Role::select(Some("discovery"), Some("thread"), true).is_err());
        assert!(Role::select(Some("delivery"), Some("workspace"), true).is_err());
        assert!(Role::select(Some("other"), None, true).is_err());
        assert!(Role::select(None, Some("other"), true).is_err());
    }

    #[test]
    fn delivery_can_compile_offline_but_cannot_run_without_its_binding() {
        assert_eq!(
            Role::select(Some("delivery"), None, false).unwrap(),
            Role::Delivery
        );
        assert!(Role::select(Some("delivery"), None, true).is_err());
    }
}
