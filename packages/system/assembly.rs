//! Deterministic distribution assembly, shared by the build script and regression tests.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

#[derive(Debug)]
pub struct Bundle {
    pub compose: Value,
    pub chart: BTreeMap<String, Vec<u8>>,
    pub inputs: BTreeSet<PathBuf>,
}

fn relative(path: &str) -> Result<&Path> {
    let path = Path::new(path);
    ensure!(
        !path.as_os_str().is_empty()
            && path.components().all(|c| matches!(c, Component::Normal(_))),
        "unsafe relative path: {}",
        path.display()
    );
    Ok(path)
}
fn input(root: &Path, path: &str, inputs: &mut BTreeSet<PathBuf>) -> Result<PathBuf> {
    let path = root.join(relative(path)?);
    let canonical = path
        .canonicalize()
        .with_context(|| format!("missing input {}", path.display()))?;
    ensure!(
        canonical.starts_with(root),
        "input escapes repository: {}",
        path.display()
    );
    inputs.insert(path);
    Ok(canonical)
}
fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .with_context(|| format!("missing string {key}"))
}
fn owner(value: &Value) -> Result<&str> {
    let owner = text(value, "owner")?;
    ensure!(
        [
            "discovery",
            "delivery",
            "releases",
            "signals",
            "sandboxes",
            "foundations",
            "distribution"
        ]
        .contains(&owner),
        "unknown resource owner {owner}"
    );
    Ok(owner)
}
fn read_json(path: &Path) -> Result<Value> {
    serde_json::from_slice(&fs::read(path)?)
        .with_context(|| format!("invalid JSON {}", path.display()))
}
fn merge(compose: &mut Map<String, Value>, fragment: Value, owner: &str) -> Result<()> {
    let object = fragment
        .as_object()
        .context("Compose input must be an object")?;
    for (key, value) in object {
        if ["services", "networks", "volumes", "configs", "secrets"].contains(&key.as_str()) {
            let resources = value
                .as_object()
                .with_context(|| format!("{key} must be an object"))?;
            let destination = compose
                .entry(key.clone())
                .or_insert_with(|| Value::Object(Map::new()))
                .as_object_mut()
                .context("invalid resource map")?;
            for (name, resource) in resources {
                ensure!(
                    !destination.contains_key(name),
                    "duplicate {key} resource {name} assigned to {owner}"
                );
                destination.insert(name.clone(), resource.clone());
            }
        } else {
            ensure!(
                !compose.contains_key(key),
                "duplicate Compose field {key} assigned to {owner}"
            );
            compose.insert(key.clone(), value.clone());
        }
    }
    Ok(())
}
fn reference_names(value: Option<&Value>) -> Result<Vec<&str>> {
    match value {
        None => Ok(Vec::new()),
        Some(Value::Object(map)) => Ok(map.keys().map(String::as_str).collect()),
        Some(Value::Array(array)) => array
            .iter()
            .map(|v| v.as_str().context("reference must be a string"))
            .collect(),
        _ => bail!("references must be an object or array"),
    }
}
fn require(compose: &Value, kind: &str, name: &str, service: &str) -> Result<()> {
    ensure!(
        compose
            .get(kind)
            .and_then(Value::as_object)
            .is_some_and(|m| m.contains_key(name)),
        "unresolved {kind} reference {name} in service {service}"
    );
    Ok(())
}
fn validate_references(compose: &Value) -> Result<()> {
    let services = compose
        .get("services")
        .and_then(Value::as_object)
        .context("Compose services are missing")?;
    ensure!(!services.is_empty(), "Compose services are empty");
    for (name, service) in services {
        ensure!(service.is_object(), "service {name} must be an object");
        for dependency in reference_names(service.get("depends_on"))? {
            require(compose, "services", dependency, name)?;
        }
        for network in reference_names(service.get("networks"))? {
            require(compose, "networks", network, name)?;
        }
        if let Some(volumes) = service.get("volumes") {
            for volume in volumes
                .as_array()
                .context("service volumes must be an array")?
            {
                let source = match volume {
                    Value::String(spec) => spec.split_once(':').map(|(source, _)| source),
                    Value::Object(spec)
                        if spec.get("type").and_then(Value::as_str) == Some("volume") =>
                    {
                        spec.get("source").and_then(Value::as_str)
                    }
                    Value::Object(spec)
                        if spec.get("type").and_then(Value::as_str) == Some("bind") =>
                    {
                        None
                    }
                    Value::Object(_) => bail!("volume type must be explicit in service {name}"),
                    _ => bail!("invalid volume in service {name}"),
                };
                if let Some(source) = source.filter(|s| !s.starts_with(['/', '.', '$', '~'])) {
                    require(compose, "volumes", source, name)?;
                }
            }
        }
    }
    Ok(())
}
fn walk(root: &Path, dir: &Path, files: &mut BTreeMap<String, PathBuf>) -> Result<()> {
    let mut entries = fs::read_dir(dir)?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        ensure!(
            !entry.file_type()?.is_symlink(),
            "chart contains symlink {}",
            path.display()
        );
        if path.is_dir() {
            walk(root, &path, files)?;
        } else {
            let name = path
                .strip_prefix(root)?
                .to_str()
                .context("non-UTF8 chart path")?
                .replace('\\', "/");
            files.insert(name, path);
        }
    }
    Ok(())
}

pub fn assemble(root: &Path, manifest: &str) -> Result<Bundle> {
    let root = root.canonicalize()?;
    let mut inputs = BTreeSet::new();
    let manifest = read_json(&input(&root, manifest, &mut inputs)?)?;
    ensure!(
        manifest.get("schemaVersion").and_then(Value::as_u64) == Some(1),
        "unsupported assembly schema version"
    );
    let compose = assemble_compose(
        &root,
        manifest
            .get("compose")
            .context("missing compose manifest")?,
        &mut inputs,
    )?;
    let chart = assemble_chart(
        &root,
        manifest.get("helm").context("missing helm manifest")?,
        &mut inputs,
    )?;
    Ok(Bundle {
        compose,
        chart,
        inputs,
    })
}

fn assemble_compose(
    root: &Path,
    compose_spec: &Value,
    inputs: &mut BTreeSet<PathBuf>,
) -> Result<Value> {
    let mut compose = Map::new();
    merge(
        &mut compose,
        read_json(&input(root, text(compose_spec, "shared")?, inputs)?)?,
        "distribution",
    )?;
    let mut sources = BTreeSet::new();
    for fragment in compose_spec
        .get("fragments")
        .and_then(Value::as_array)
        .context("missing fragments")?
    {
        let owner = owner(fragment)?;
        let source = input(root, text(fragment, "path")?, inputs)?;
        ensure!(
            sources.insert(source.clone()),
            "duplicate Compose fragment {}",
            source.display()
        );
        merge(&mut compose, read_json(&source)?, owner)?;
    }
    let compose = Value::Object(compose);
    validate_references(&compose)?;
    Ok(compose)
}

fn assemble_chart(
    root: &Path,
    helm: &Value,
    inputs: &mut BTreeSet<PathBuf>,
) -> Result<BTreeMap<String, Vec<u8>>> {
    let chart_root = input(root, text(helm, "chartRoot")?, inputs)?;
    let mut chart_sources = BTreeMap::new();
    walk(&chart_root, &chart_root, &mut chart_sources)?;
    let mut chart = BTreeMap::new();
    for (name, path) in &chart_sources {
        inputs.insert(path.clone());
        if !name.starts_with("templates/") {
            chart.insert(name.clone(), fs::read(path)?);
        }
    }
    let mut targets = BTreeSet::new();
    for file in helm
        .get("files")
        .and_then(Value::as_array)
        .context("missing Helm files")?
    {
        owner(file)?;
        let target = text(file, "target")?;
        relative(target)?;
        ensure!(
            targets.insert(target.to_owned()) && !chart.contains_key(target),
            "duplicate Helm target {target}"
        );
        let source = input(root, text(file, "source")?, inputs)?;
        chart.insert(target.to_owned(), fs::read(source)?);
    }
    for name in chart_sources
        .keys()
        .filter(|name| name.starts_with("templates/"))
    {
        ensure!(targets.contains(name), "unlisted Helm template {name}");
    }
    ensure!(chart.contains_key("Chart.yaml"), "missing Helm Chart.yaml");
    Ok(chart)
}
