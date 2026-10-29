//! Explicit compatibility for owners affected by the former host-Docker DNS rewrite.
//! Profiles remain immutable; this mapping changes transport and authenticated equivalence only.
use crate::{
    error::{AppError, AppResult},
    intelligence::runtime_affinity::{Profile, RuntimeOwner},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Alias {
    pub organization_id: Uuid,
    pub profile: Profile,
    pub canonical_owner: RuntimeOwner,
}
#[derive(Default)]
pub(crate) struct Aliases {
    entries: Vec<Alias>,
    explicit: bool,
    current: std::collections::HashMap<Uuid, Profile>,
}
impl Aliases {
    pub fn configured() -> AppResult<Self> {
        match studio_core::env::var("STUDIO_RUNTIME_OWNER_ALIASES_JSON") {
            Ok(raw) => {
                let aliases = Self::parse(&raw)?;
                if !studio_core::env::var("STUDIO_LOCAL_MODE")
                    .is_ok_and(|mode| mode == "loopback-compose")
                {
                    return Ok(aliases);
                }
                let current = match studio_core::env::var("STUDIO_ORGANIZATION_EXECUTION_JSON") {
                    Ok(raw) => raw,
                    Err(std::env::VarError::NotPresent) => "{}".into(),
                    Err(_) => {
                        return Err(AppError::Unavailable(
                            "Current runtime transport is invalid.".into(),
                        ));
                    }
                };
                aliases.with_current(&current)
            }
            Err(std::env::VarError::NotPresent) => Ok(Self::default()),
            Err(_) => Err(AppError::Unavailable(
                "Runtime owner compatibility is invalid.".into(),
            )),
        }
    }
    pub fn parse(raw: &str) -> AppResult<Self> {
        let invalid =
            || AppError::Unavailable("Runtime owner compatibility is invalid or ambiguous.".into());
        if raw.len() > 128 * 1024 {
            return Err(invalid());
        }
        let entries: Vec<Alias> = serde_json::from_str(raw).map_err(|_| invalid())?;
        if entries.len() > 128 {
            return Err(invalid());
        }
        let mut checked: Vec<Alias> = Vec::new();
        for mut entry in entries {
            entry.profile = entry.profile.validate().map_err(|_| invalid())?;
            entry.canonical_owner = entry.canonical_owner.validate().map_err(|_| invalid())?;
            let owner = entry.profile.owner()?;
            let canonical =
                url::Url::parse(&entry.canonical_owner.runtime_url).map_err(|_| invalid())?;
            if owner.runtime_url != "http://discover.system.svc.cluster.local:17510/"
                || owner.application_id != entry.canonical_owner.application_id
                || owner.application_revision != entry.canonical_owner.application_revision
                || canonical.scheme() != "http"
                || canonical.host_str() != Some("127.0.0.1")
                || canonical.port().is_none()
                || checked.iter().any(|old| {
                    old.organization_id == entry.organization_id && old.profile == entry.profile
                })
            {
                return Err(invalid());
            }
            checked.push(entry);
        }
        Ok(Self {
            entries: checked,
            explicit: true,
            current: Default::default(),
        })
    }
    fn with_current(mut self, raw: &str) -> AppResult<Self> {
        let invalid =
            || AppError::Unavailable("Current runtime transport is invalid or ambiguous.".into());
        if raw.len() > 128 * 1024 {
            return Err(invalid());
        }
        let routes: CurrentRoutes = serde_json::from_str(raw).map_err(|_| invalid())?;
        if routes.0.len() > 128 {
            return Err(invalid());
        }
        for (org, route) in routes.0 {
            let profile = Profile {
                runtime_url: route.runtime_url,
                application_id: route.application_id,
                application_revision: route.revision,
                tenant_id: route.tenant_id,
                project_id: route.project_id,
            }
            .validate()
            .map_err(|_| invalid())?;
            let url = url::Url::parse(&profile.runtime_url).map_err(|_| invalid())?;
            if url.scheme() != "http" || url.host_str() != Some("127.0.0.1") || url.port().is_none()
            {
                return Err(invalid());
            }
            self.current.insert(org, profile);
        }
        Ok(self)
    }
    fn find(&self, org: Uuid, profile: &Profile) -> AppResult<Option<&Alias>> {
        let owner = profile.owner()?;
        Ok(self.entries.iter().find(|entry| {
            entry.organization_id == org
                && entry.profile.tenant_id == profile.tenant_id
                && entry.profile.project_id == profile.project_id
                && (entry.profile.owner().ok().as_ref() == Some(&owner)
                    || entry.canonical_owner == owner)
        }))
    }
    pub fn canonical(&self, org: Uuid, profile: &Profile) -> AppResult<RuntimeOwner> {
        Ok(match self.find(org, profile)? {
            Some(entry) => entry.canonical_owner.clone(),
            None => profile.owner()?,
        })
    }
    pub fn matches(&self, org: Uuid, profile: &Profile, caller: &RuntimeOwner) -> AppResult<bool> {
        let expected = self.canonical(org, profile)?;
        Ok(caller == &expected
            || self
                .find(org, profile)?
                .is_some_and(|entry| entry.profile.owner().ok().as_ref() == Some(caller)))
    }
    pub fn transport(&self, org: Uuid, profile: &Profile) -> AppResult<Option<url::Url>> {
        if self.explicit
            && let Some(current) = self.current.get(&org)
            && current.tenant_id == profile.tenant_id
            && current.project_id == profile.project_id
            && current.owner()? == self.canonical(org, profile)?
        {
            return Ok(Some(
                url::Url::parse("http://discover.system.svc.cluster.local:17510/")
                    .map_err(|_| AppError::Forbidden)?,
            ));
        }
        let found = self.find(org, profile)?;
        if found.is_none()
            && self.explicit
            && profile.owner()?.runtime_url == "http://discover.system.svc.cluster.local:17510/"
        {
            return Err(AppError::Forbidden);
        }
        found
            .map(|entry| {
                let mut target = url::Url::parse(&entry.canonical_owner.runtime_url)
                    .map_err(|_| AppError::Forbidden)?;
                target
                    .set_host(Some("host.docker.internal"))
                    .map_err(|_| AppError::Forbidden)?;
                Ok(target)
            })
            .transpose()
    }
    pub fn json(&self) -> serde_json::Value {
        serde_json::json!(self.entries)
    }
}

// Reject duplicate normalized organization keys instead of silently replacing a current owner.
struct CurrentRoutes(std::collections::HashMap<Uuid, super::clients::OrganizationExecution>);
impl<'de> Deserialize<'de> for CurrentRoutes {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = CurrentRoutes;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("unique organization execution routes")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut values = std::collections::HashMap::new();
                while let Some((org, route)) =
                    map.next_entry::<Uuid, super::clients::OrganizationExecution>()?
                {
                    if values.insert(org, route).is_some() {
                        return Err(serde::de::Error::custom("duplicate current runtime owner"));
                    }
                }
                Ok(CurrentRoutes(values))
            }
        }
        deserializer.deserialize_map(Visitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn profile() -> Profile {
        Profile {
            runtime_url: "http://discover.system.svc.cluster.local:17510/".into(),
            application_id: "system-agent".into(),
            application_revision: "source:old".into(),
            tenant_id: "tenant".into(),
            project_id: "project".into(),
        }
    }
    fn entry(org: Uuid) -> serde_json::Value {
        json!({"organizationId":org,"profile":profile(),"canonicalOwner":{"runtimeUrl":"http://127.0.0.1:17317/","applicationId":"system-agent","applicationRevision":"source:old"}})
    }
    #[test]
    fn compatibility_binds_both_identity_and_transport_to_the_full_saved_owner() {
        let org = Uuid::new_v4();
        let aliases = Aliases::parse(&json!([entry(org)]).to_string()).unwrap();
        let saved = profile();
        let canonical = aliases.canonical(org, &saved).unwrap();
        assert_eq!(canonical.runtime_url, "http://127.0.0.1:17317/");
        assert!(aliases.matches(org, &saved, &canonical).unwrap());
        let public = Profile {
            runtime_url: canonical.runtime_url.clone(),
            ..saved.clone()
        };
        assert!(
            aliases
                .matches(org, &public, &saved.owner().unwrap())
                .unwrap()
        );
        assert_eq!(
            aliases.transport(org, &saved).unwrap(),
            aliases.transport(org, &public).unwrap()
        );
        assert_eq!(
            aliases.transport(org, &saved).unwrap().unwrap().as_str(),
            "http://host.docker.internal:17317/"
        );
        assert_eq!(
            saved.runtime_url,
            "http://discover.system.svc.cluster.local:17510/"
        );
        for changed in [
            Profile {
                application_revision: "source:new".into(),
                ..saved.clone()
            },
            Profile {
                tenant_id: "foreign".into(),
                ..saved.clone()
            },
            Profile {
                project_id: "foreign".into(),
                ..saved.clone()
            },
        ] {
            assert!(!aliases.matches(org, &changed, &canonical).unwrap());
            assert!(aliases.transport(org, &changed).is_err());
        }
        assert!(!aliases.matches(Uuid::new_v4(), &saved, &canonical).unwrap());
        assert!(aliases.transport(Uuid::new_v4(), &saved).is_err());
    }
    #[test]
    fn current_owner_transport_is_exact_and_moves_with_the_actual_current_owner() {
        let org = Uuid::new_v4();
        let mut aliases = Aliases::parse(&json!([entry(org)]).to_string()).unwrap();
        let saved = profile();
        let public = Profile {
            runtime_url: "http://127.0.0.1:17317/".into(),
            ..saved.clone()
        };
        aliases.current.insert(org, public.clone());
        for owned in [&saved, &public] {
            assert_eq!(
                aliases.transport(org, owned).unwrap().unwrap().as_str(),
                "http://discover.system.svc.cluster.local:17510/",
                "the exact current owner must use its private container route"
            );
        }
        for other in [
            Profile {
                runtime_url: "http://127.0.0.1:17318/".into(),
                ..public.clone()
            },
            Profile {
                application_revision: "source:new".into(),
                ..public.clone()
            },
            Profile {
                tenant_id: "other".into(),
                ..public.clone()
            },
            Profile {
                project_id: "other".into(),
                ..public.clone()
            },
        ] {
            aliases.current.insert(org, other);
            assert_eq!(
                aliases.transport(org, &saved).unwrap().unwrap().as_str(),
                "http://host.docker.internal:17317/",
                "a retained owner must continue to reach its own original listener"
            );
        }
        let new = Profile {
            runtime_url: "http://127.0.0.1:17318/".into(),
            application_revision: "source:new".into(),
            ..public
        };
        aliases.current.insert(org, new.clone());
        assert_eq!(
            aliases.transport(org, &new).unwrap().unwrap().as_str(),
            "http://discover.system.svc.cluster.local:17510/"
        );
        let mut fresh = Aliases::parse("[]").unwrap();
        fresh.current.insert(org, new.clone());
        assert_eq!(
            fresh.transport(org, &new).unwrap().unwrap().as_str(),
            "http://discover.system.svc.cluster.local:17510/",
            "a fresh current owner needs no historical alias or host gateway"
        );
    }
    #[test]
    fn configured_current_transport_requires_unique_canonical_scoped_routes() {
        let org = Uuid::new_v4();
        let route = json!({"runtimeUrl":"http://127.0.0.1:17317/","applicationId":"system-agent","revision":"source:old","tenantId":"tenant","projectId":"project"});
        let configured = Aliases::parse("[]")
            .unwrap()
            .with_current(&json!({org.to_string():route}).to_string())
            .unwrap();
        let public = Profile {
            runtime_url: "http://127.0.0.1:17317/".into(),
            ..profile()
        };
        assert_eq!(
            configured
                .transport(org, &public)
                .unwrap()
                .unwrap()
                .as_str(),
            "http://discover.system.svc.cluster.local:17510/"
        );
        assert!(
            configured
                .transport(Uuid::new_v4(), &public)
                .unwrap()
                .is_none()
        );
        let duplicate = format!(
            "{{\"{}\":{},\"{}\":{}}}",
            org,
            route,
            org.to_string().to_uppercase(),
            route
        );
        assert!(
            Aliases::parse("[]")
                .unwrap()
                .with_current(&duplicate)
                .is_err()
        );
        for (key, value) in [
            (
                "runtimeUrl",
                "http://discover.system.svc.cluster.local:17510/",
            ),
            ("runtimeUrl", "http://example.com/"),
            ("runtimeUrl", "http://127.0.0.1:17317/session"),
            ("runtimeUrl", "https://127.0.0.1:17317/"),
            ("tenantId", ""),
            ("projectId", ""),
            ("revision", ""),
            ("applicationId", "branch-agent"),
        ] {
            let mut bad = route.clone();
            bad[key] = json!(value);
            assert!(
                Aliases::parse("[]")
                    .unwrap()
                    .with_current(&json!({org.to_string():bad}).to_string())
                    .is_err()
            );
        }
        assert!(
            Aliases::parse("[]")
                .unwrap()
                .with_current(&" ".repeat(131073))
                .is_err()
        );
    }
    #[test]
    fn invalid_and_ambiguous_compatibility_cannot_select_a_runtime() {
        let org = Uuid::new_v4();
        let valid = entry(org);
        assert!(Aliases::parse(&json!([valid.clone(), valid.clone()]).to_string()).is_err());
        let mut conflicting = valid.clone();
        conflicting["canonicalOwner"]["runtimeUrl"] = json!("http://127.0.0.1:17318/");
        assert!(Aliases::parse(&json!([valid.clone(), conflicting]).to_string()).is_err());
        for (field, value) in [
            ("runtimeUrl", "http://example.com/"),
            ("runtimeUrl", "https://127.0.0.1:17317/"),
            ("runtimeUrl", "http://user@127.0.0.1:17317/"),
            ("runtimeUrl", "http://127.0.0.1:17317/?secret=x"),
            ("applicationRevision", "source:new"),
            ("applicationId", "foreign"),
        ] {
            let mut bad = valid.clone();
            bad["canonicalOwner"][field] = json!(value);
            assert!(Aliases::parse(&json!([bad]).to_string()).is_err());
        }
        let mut normalized = valid.clone();
        normalized["canonicalOwner"]["runtimeUrl"] = json!("http://127.0.0.1:17317");
        assert!(Aliases::parse(&json!([valid, normalized]).to_string()).is_err());
        assert!(
            Aliases::parse("[]")
                .unwrap()
                .transport(org, &profile())
                .is_err(),
            "An explicit empty host-Docker compatibility set must not fall through to shared DNS"
        );
        assert!(
            Aliases::default()
                .transport(org, &profile())
                .unwrap()
                .is_none(),
            "Unconfigured native cluster DNS retains its existing transport"
        );
        assert!(Aliases::parse("{}").is_err());
        assert!(Aliases::parse(&" ".repeat(131073)).is_err());
    }
}
