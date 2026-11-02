//! OKF concept codec and the versioned Supabuild extension (ADR 0007).
//! Frontmatter is the only source of lifecycle state and typed relationships;
//! everything here is derived from exact published bytes and never stored apart.
use serde_yaml::{Mapping, Value as Yaml};
use uuid::Uuid;

pub const EXTENSION: &str = "supabuild";

/// Lifecycle a concept claims. Agents may only author `Proposed`; the others are
/// written by System's human acceptance command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Proposed,
    Accepted,
    Rejected,
    Superseded,
    /// An accepted record an authorized person withdrew without a replacement.
    Retired,
}

impl Status {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "proposed" => Some(Self::Proposed),
            "accepted" => Some(Self::Accepted),
            "rejected" => Some(Self::Rejected),
            "superseded" => Some(Self::Superseded),
            "retired" => Some(Self::Retired),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Proposed => "proposed",
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
            Self::Superseded => "superseded",
            Self::Retired => "retired",
        }
    }
}

/// How a reader should treat a concept: guidance, a proposal, history, or reference.
pub fn standing(status: Option<Status>) -> &'static str {
    match status {
        Some(Status::Accepted) => "accepted",
        Some(Status::Proposed) => "proposed",
        Some(Status::Rejected | Status::Superseded | Status::Retired) => "historical",
        None => "reference",
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub rel: String,
    /// Stable document ID or bundle-relative path, as written.
    pub target: String,
}

#[derive(Clone, Debug)]
pub struct Concept {
    pub kind: String,
    pub title: String,
    pub status: Option<Status>,
    pub applies_to: Vec<String>,
    pub links: Vec<Link>,
    pub rationale: Option<String>,
    /// Stable capture identity of a lesson's source correction or outcome.
    pub capture_id: Option<String>,
    /// Source event/evidence references a lesson was derived from.
    pub sources: Vec<String>,
    pub body: String,
}

/// Lessons and methods are applied to delivery by scope, not as decisions.
pub fn is_method_like(kind: &str) -> bool {
    kind.eq_ignore_ascii_case("method") || kind.eq_ignore_ascii_case("lesson")
}

/// Splits normalized content into its YAML frontmatter mapping and Markdown body.
pub fn split(content: &str) -> Result<(Mapping, String), &'static str> {
    let normalized = content.replace("\r\n", "\n");
    let rest = normalized
        .strip_prefix("---\n")
        .ok_or("OKF requires YAML frontmatter.")?;
    let (yaml, body) = rest
        .split_once("\n---\n")
        .or_else(|| rest.strip_suffix("\n---").map(|yaml| (yaml, "")))
        .ok_or("OKF frontmatter is not closed.")?;
    match serde_yaml::from_str::<Yaml>(yaml) {
        Ok(Yaml::Mapping(mapping)) => Ok((mapping, body.to_owned())),
        _ => Err("Invalid OKF YAML frontmatter."),
    }
}

fn strings(value: Option<&Yaml>) -> Vec<String> {
    match value {
        Some(Yaml::String(one)) => vec![one.trim().to_owned()],
        Some(Yaml::Sequence(many)) => many
            .iter()
            .filter_map(Yaml::as_str)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

pub fn parse(content: &str) -> Result<Concept, &'static str> {
    let (meta, body) = split(content)?;
    let kind = meta
        .get("type")
        .and_then(Yaml::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or("OKF concept frontmatter requires a nonempty type.")?
        .to_owned();
    let title = meta
        .get("title")
        .and_then(Yaml::as_str)
        .map(str::to_owned)
        .or_else(|| {
            body.lines()
                .find_map(|l| l.strip_prefix("# ").map(|t| t.trim().to_owned()))
        })
        .unwrap_or_default();
    let ext = meta.get(EXTENSION).and_then(Yaml::as_mapping);
    let field = |key: &str| ext.and_then(|e| e.get(key));
    let status = match field("status").and_then(Yaml::as_str) {
        Some(s) => Some(Status::parse(s).ok_or("Unknown supabuild.status.")?),
        None => None,
    };
    let mut links = Vec::new();
    if let Some(Yaml::Sequence(items)) = field("links") {
        for item in items {
            let rel = item.get("rel").and_then(Yaml::as_str).map(str::trim);
            let target = item.get("target").and_then(Yaml::as_str).map(str::trim);
            match (rel, target) {
                (Some(rel), Some(target))
                    if valid_rel(rel) && !target.is_empty() && target.len() <= 512 =>
                {
                    links.push(Link {
                        rel: rel.to_owned(),
                        target: target.to_owned(),
                    })
                }
                _ => return Err("Each supabuild.links entry needs a rel and a target."),
            }
        }
    }
    let supersedes = strings(field("supersedes"));
    for target in &supersedes {
        links.push(Link {
            rel: "supersedes".into(),
            target: target.clone(),
        });
    }
    for target in markdown_links(&body) {
        links.push(Link {
            rel: "references".into(),
            target,
        });
    }
    Ok(Concept {
        kind,
        title,
        status,
        applies_to: strings(field("applies_to")),
        links,
        rationale: field("rationale").and_then(Yaml::as_str).map(str::to_owned),
        capture_id: field("capture_id")
            .and_then(Yaml::as_str)
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(str::to_owned),
        sources: strings(field("source")),
        body,
    })
}

fn valid_rel(rel: &str) -> bool {
    !rel.is_empty()
        && rel.len() <= 64
        && rel
            .chars()
            .all(|c| c.is_ascii_lowercase() || c == '_' || c == '-')
}

/// Relative Markdown links to other concepts become untyped `references` edges.
fn markdown_links(body: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = body;
    while let Some(start) = rest.find("](") {
        rest = &rest[start + 2..];
        let Some(end) = rest.find(')') else { break };
        let target = rest[..end].split('#').next().unwrap_or("").trim();
        if target.ends_with(".md") && !target.contains("://") && !found.iter().any(|f| f == target)
        {
            found.push(target.to_owned());
        }
        rest = &rest[end..];
    }
    found
}

/// Resolves a written target to a path relative to the bundle root.
pub fn resolve_path(from: &str, target: &str) -> Option<String> {
    let mut parts: Vec<&str> = if target.starts_with('/') {
        Vec::new()
    } else {
        from.rsplit_once('/')
            .map(|(dir, _)| dir.split('/').collect())
            .unwrap_or_default()
    };
    for part in target.trim_start_matches('/').split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    Some(parts.join("/"))
}

pub fn target_id(target: &str) -> Option<Uuid> {
    Uuid::parse_str(target).ok()
}

/// Rewrites only System-managed lifecycle fields, preserving all other frontmatter.
pub fn with_lifecycle(
    content: &str,
    status: Status,
    fields: &[(&str, Yaml)],
) -> Result<String, &'static str> {
    let (mut meta, body) = split(content)?;
    let key = Yaml::String(EXTENSION.into());
    let mut ext = meta
        .get(&key)
        .and_then(Yaml::as_mapping)
        .cloned()
        .unwrap_or_default();
    ext.insert("status".into(), Yaml::String(status.as_str().into()));
    for (name, value) in fields {
        ext.insert(Yaml::String((*name).into()), value.clone());
    }
    meta.insert(key, Yaml::Mapping(ext));
    compose(&meta, &body)
}

/// Encodes a frontmatter mapping and Markdown body as one OKF concept document.
pub fn compose(meta: &Mapping, body: &str) -> Result<String, &'static str> {
    let yaml = serde_yaml::to_string(meta).map_err(|_| "Could not encode frontmatter.")?;
    Ok(format!("---\n{yaml}---\n{body}"))
}
