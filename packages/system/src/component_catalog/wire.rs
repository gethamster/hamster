//! Registration-only strict JSON and typed wire validation.
use anyhow::{Result, bail};
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{self, MapAccess, SeqAccess, Visitor},
};
use serde_json::Value;
use std::{collections::HashSet, fmt};
use uuid::Uuid;

// Preserve duplicate information until the operation kind is known. Other kinds
// retain serde_json::Value's existing last-key-wins behavior and content hashes.
pub(crate) struct CapturedValue {
    pub value: Value,
    pub duplicate: bool,
}
impl<'de> Deserialize<'de> for CapturedValue {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Capture;
        impl<'de> Visitor<'de> for Capture {
            type Value = CapturedValue;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("JSON value")
            }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
                Ok(CapturedValue::new(v.into()))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(CapturedValue::new(v.into()))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(CapturedValue::new(v.into()))
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
                Ok(CapturedValue::new(Value::from(v)))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(CapturedValue::new(v.into()))
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(CapturedValue::new(v.into()))
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(CapturedValue::new(Value::Null))
            }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                self.visit_unit()
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Self::Value, A::Error> {
                let mut values = Vec::new();
                let mut duplicate = false;
                while let Some(v) = a.next_element::<CapturedValue>()? {
                    duplicate |= v.duplicate;
                    values.push(v.value);
                }
                Ok(CapturedValue {
                    value: Value::Array(values),
                    duplicate,
                })
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Self::Value, A::Error> {
                let mut values = serde_json::Map::new();
                let mut duplicate = false;
                while let Some((k, v)) = a.next_entry::<String, CapturedValue>()? {
                    duplicate |= v.duplicate;
                    duplicate |= values.insert(k, v.value).is_some();
                }
                Ok(CapturedValue {
                    value: Value::Object(values),
                    duplicate,
                })
            }
        }
        d.deserialize_any(Capture)
    }
}
impl CapturedValue {
    fn new(value: Value) -> Self {
        Self {
            value,
            duplicate: false,
        }
    }
}
pub(crate) fn strict_json(bytes: &[u8]) -> Result<Value> {
    let captured: CapturedValue =
        serde_json::from_slice(bytes).map_err(|_| anyhow::anyhow!("invalid strict JSON"))?;
    if captured.duplicate {
        bail!("duplicate JSON field");
    }
    Ok(captured.value)
}
pub fn canonical_uuid(s: &str) -> bool {
    Uuid::parse_str(s).is_ok_and(|id| id.to_string() == s)
}
pub fn slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        && Uuid::parse_str(s).is_err()
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub tenant_id: String,
    pub concurrency: u32,
    pub isolation: String,
    pub repository_slug: String,
    pub runtime: String,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Registration {
    pub schema_version: u32,
    pub scope: String,
    pub projects: Vec<Project>,
}
impl Registration {
    pub fn from_value(value: Value) -> Result<Self> {
        let result: Self = serde_json::from_value(value)
            .map_err(|_| anyhow::anyhow!("invalid registration payload"))?;
        result.validate()?;
        Ok(result)
    }
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != 1
            || self.scope != "standalone"
            || !(1..=100).contains(&self.projects.len())
        {
            bail!("invalid registration boundary");
        }
        let (mut ids, mut slugs, mut repos) = (HashSet::new(), HashSet::new(), HashSet::new());
        for p in &self.projects {
            if !canonical_uuid(&p.id)
                || !slug(&p.slug)
                || !slug(&p.repository_slug)
                || p.name.trim().is_empty()
                || p.name.len() > 256
                || p.name.chars().any(char::is_control)
                || p.tenant_id != "standalone"
                || p.runtime != "local"
                || !(1..=64).contains(&p.concurrency)
                || !["native", "vm"].contains(&p.isolation.as_str())
                || !ids.insert(&p.id)
                || !slugs.insert(&p.slug)
                || !repos.insert(&p.repository_slug)
            {
                bail!("invalid registration project");
            }
        }
        Ok(())
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Repository {
    id: String,
    slug: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegisteredProject {
    id: String,
    slug: String,
    name: String,
    tenant_id: String,
    concurrency: u32,
    isolation: String,
    repository: Repository,
    runtime: String,
    disposition: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistrationResult {
    schema_version: u32,
    scope: String,
    projects: Vec<RegisteredProject>,
}
pub(crate) fn verify_result(payload: &Value, result: Value) -> Result<Vec<(String, String)>> {
    let expected = Registration::from_value(payload.clone())?;
    let result: RegistrationResult = serde_json::from_value(result)
        .map_err(|_| anyhow::anyhow!("invalid registration result"))?;
    if result.schema_version != 1
        || result.scope != expected.scope
        || result.projects.len() != expected.projects.len()
    {
        bail!("registration result mismatch");
    }
    let mut repositories = HashSet::new();
    let mut bindings = Vec::new();
    for (a, b) in expected.projects.iter().zip(result.projects) {
        if a.id != b.id
            || a.slug != b.slug
            || a.name != b.name
            || a.tenant_id != b.tenant_id
            || a.concurrency != b.concurrency
            || a.isolation != b.isolation
            || a.runtime != b.runtime
            || a.repository_slug != b.repository.slug
            || !canonical_uuid(&b.repository.id)
            || !repositories.insert(b.repository.id.clone())
            || !["created", "reconciled"].contains(&b.disposition.as_str())
        {
            bail!("registration result mismatch");
        }
        bindings.push((b.id, b.repository.id));
    }
    Ok(bindings)
}
