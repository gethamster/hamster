//! Reconcile only the installer-owned producer grant; preserve operator policy.
use super::{env_value, merge_env};
use anyhow::{Result, bail};
use serde_json::Value;
use std::collections::BTreeMap;

pub(super) fn reconcile_env(original: &str, expected: &str) -> Result<String> {
    let wanted: Vec<Value> = serde_json::from_str(&env_value(expected, "SERVICE_GRANTS_JSON")?)
        .map_err(|_| anyhow::anyhow!("invalid installation observation grant"))?;
    let managed = wanted
        .first()
        .filter(|_| wanted.len() == 1)
        .ok_or_else(|| anyhow::anyhow!("invalid installation observation grant"))?;
    let present = original
        .lines()
        .filter(|line| line.starts_with("SERVICE_GRANTS_JSON="))
        .count();
    let grants: Vec<Value> = if present == 0 {
        Vec::new()
    } else {
        serde_json::from_str(&env_value(original, "SERVICE_GRANTS_JSON")?)
            .map_err(|_| anyhow::anyhow!("invalid existing observation grants"))?
    };
    let existing: Vec<&Value> = grants
        .iter()
        .filter(|grant| grant["caller_id"] == managed["caller_id"])
        .collect();
    if existing.len() > 1 || existing.first().is_some_and(|grant| *grant != managed) {
        bail!("existing delivery observation grant conflicts with installation boundary");
    }
    let configured = if existing.is_empty() {
        grants
            .into_iter()
            .chain([managed.clone()])
            .collect::<Vec<_>>()
    } else {
        grants
    };
    let mut values = BTreeMap::from([(
        "SERVICE_GRANTS_JSON".into(),
        serde_json::to_string(&configured)?,
    )]);
    if original
        .lines()
        .any(|line| line.starts_with("EXPRESS_SESSION_SECRET="))
    {
        if env_value(original, "EXPRESS_SESSION_SECRET")?.len() < 32 {
            bail!("existing ClickStack session credential is too short");
        }
    } else {
        values.insert(
            "EXPRESS_SESSION_SECRET".into(),
            env_value(expected, "EXPRESS_SESSION_SECRET")?,
        );
    }
    merge_env(original, &values, &[])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn expected() -> String {
        format!(
            "SERVICE_GRANTS_JSON='{}'\nEXPRESS_SESSION_SECRET='{}'\n",
            json!([{
                "caller_id":"deliver-controller", "tenant_id":"standalone",
                "project_id":"system-operations", "token_sha256":"a".repeat(64),
                "allowed_operations":["observations:create"]
            }]),
            "c".repeat(96)
        )
    }

    #[test]
    fn adds_only_managed_grant_and_preserves_policy_and_custom_settings() {
        let original =
            "POLICY_JSON='{\"allowed_actions\":{\"tenant/project\":[\"brief\"]}}'\nCUSTOM='keep'\n";
        let once = reconcile_env(original, &expected()).unwrap();
        assert!(once.contains(original));
        assert_eq!(reconcile_env(&once, &expected()).unwrap(), once);
        assert_eq!(
            env_value(&once, "EXPRESS_SESSION_SECRET").unwrap(),
            "c".repeat(96)
        );
        let custom = format!("{original}EXPRESS_SESSION_SECRET='{}'\n", "d".repeat(64));
        assert_eq!(
            env_value(
                &reconcile_env(&custom, &expected()).unwrap(),
                "EXPRESS_SESSION_SECRET"
            )
            .unwrap(),
            "d".repeat(64)
        );
        let other = json!([{"caller_id":"other","tenant_id":"standalone","project_id":"other","token_sha256":"b".repeat(64),"allowed_operations":["findings:create"]}]);
        let with_other = format!("SERVICE_GRANTS_JSON='{other}'\nCUSTOM='keep'\n");
        let merged = reconcile_env(&with_other, &expected()).unwrap();
        let grants: Vec<Value> =
            serde_json::from_str(&env_value(&merged, "SERVICE_GRANTS_JSON").unwrap()).unwrap();
        assert_eq!(grants.len(), 2);
        assert_eq!(grants[0], other[0]);
    }

    #[test]
    fn conflicting_or_ambiguous_managed_grants_fail_without_echoing_content() {
        let short = "EXPRESS_SESSION_SECRET='short'\n";
        assert!(reconcile_env(short, &expected()).is_err());
        assert!(
            reconcile_env(
                &(expected() + "EXPRESS_SESSION_SECRET='duplicate'\n"),
                &expected()
            )
            .is_err()
        );
        let secret = "private-invalid-value";
        let malformed = format!("SERVICE_GRANTS_JSON='{secret}'\n");
        assert!(
            !reconcile_env(&malformed, &expected())
                .unwrap_err()
                .to_string()
                .contains(secret)
        );
        assert!(reconcile_env(&(expected() + &expected()), &expected()).is_err());
        let conflict = expected().replace("system-operations", "another-project");
        assert!(reconcile_env(&conflict, &expected()).is_err());
        assert!(reconcile_env("", "SERVICE_GRANTS_JSON='[]'\n").is_err());
    }
}
