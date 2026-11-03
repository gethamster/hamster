#[path = "assembly.rs"]
mod assembly;
use std::env;
use std::fs;
use std::path::PathBuf;

fn main() -> anyhow::Result<()> {
    println!("cargo:rerun-if-env-changed=SYSTEM_BUILD_REPOSITORY_ROOT");
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?)
        .join("../..")
        .canonicalize()?;
    if let Some(expected) = env::var_os("SYSTEM_BUILD_REPOSITORY_ROOT") {
        anyhow::ensure!(
            PathBuf::from(expected).canonicalize()? == root,
            "build repository root differs from package checkout"
        );
    }
    let output = PathBuf::from(env::var("OUT_DIR")?);
    let bundle = assembly::assemble(&root, "distribution/assembly.v1.json")?;
    for input in bundle.inputs {
        println!("cargo:rerun-if-changed={}", input.display());
    }
    fs::write(
        output.join("compose.template.json"),
        serde_json::to_vec_pretty(&bundle.compose)?,
    )?;
    let studio = assembly::assemble(&root, "distribution/assembly.studio-candidate.v1.json")?;
    for input in studio.inputs {
        println!("cargo:rerun-if-changed={}", input.display());
    }
    fs::write(
        output.join("studio-candidate.compose.json"),
        serde_json::to_vec_pretty(&studio.compose)?,
    )?;
    let host = assembly::assemble(&root, "distribution/assembly.host-docker.v1.json")?;
    for input in host.inputs {
        println!("cargo:rerun-if-changed={}", input.display());
    }
    fs::write(
        output.join("host-docker.template.json"),
        serde_json::to_vec_pretty(&host.compose)?,
    )?;
    let chart_dir = output.join("system-chart");
    if chart_dir.exists() {
        fs::remove_dir_all(&chart_dir)?;
    }
    fs::create_dir_all(&chart_dir)?;
    let mut resources = String::from("pub const CHART_FILES: &[(&str, &[u8])] = &[\n");
    for (name, bytes) in bundle.chart {
        let path = chart_dir.join(&name);
        fs::create_dir_all(path.parent().expect("chart file parent"))?;
        fs::write(&path, bytes)?;
        resources.push_str(&format!(
            "    ({name:?}, include_bytes!({:?})),\n",
            path.to_str().expect("UTF8 output path")
        ));
    }
    resources.push_str("];\n");
    resources.push_str("pub const EXAMPLE_FILES: &[(&str, &[u8])] = &[\n");
    let examples = root.join("examples/local-projects");
    println!("cargo:rerun-if-changed={}", examples.display());
    embed_examples(&examples, &examples, &mut resources)?;
    resources.push_str("];\n");
    resources.push_str("pub const ADDITIONAL_FILES: &[(&str, &[u8])] = &[\n");
    for (name, source) in [
        (
            "signals/compose/telemetry.yaml",
            "signals/compose/telemetry.yaml",
        ),
        (
            "signals/collector/config.yaml",
            "signals/collector/config.yaml",
        ),
        (
            "signals/runtime/configure-telemetry.py",
            "signals/runtime/configure-telemetry.py",
        ),
        (
            "signals/runtime/bootstrap-clickstack.py",
            "signals/runtime/bootstrap-clickstack.py",
        ),
        (
            "signals/runtime/observe-openshell.py",
            "signals/runtime/observe-openshell.py",
        ),
        ("signals/bundle.lock.json", "signals/bundle.lock.json"),
        (
            "compose/studio-postgres.yaml",
            "foundations/compose/studio-postgres.yaml",
        ),
        (
            "compose/preview-forwarder.yaml",
            "releases/compose/preview-forwarder.yaml",
        ),
        (
            "studio/candidate.env.example",
            "distribution/studio/candidate.env.example",
        ),
        (
            "studio/validate-candidate.sh",
            "distribution/studio/validate-candidate.sh",
        ),
    ] {
        let path = root.join(source);
        anyhow::ensure!(path.is_file(), "missing distribution resource {source}");
        println!("cargo:rerun-if-changed={}", path.display());
        resources.push_str(&format!(
            "    ({name:?}, include_bytes!({:?})),\n",
            path.to_str().expect("UTF8 resource path")
        ));
    }
    resources.push_str("];\n");
    fs::write(output.join("chart_resources.rs"), resources)?;
    println!("cargo:rustc-env=SYSTEM_REPOSITORY_ROOT={}", root.display());
    println!("cargo:rustc-env=SYSTEM_CHART_DIR={}", chart_dir.display());
    Ok(())
}

fn embed_examples(
    root: &std::path::Path,
    directory: &std::path::Path,
    resources: &mut String,
) -> anyhow::Result<()> {
    let mut entries = fs::read_dir(directory)?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name();
        if ["target", ".git"].contains(&name.to_string_lossy().as_ref()) {
            continue;
        }
        let path = entry.path();
        anyhow::ensure!(
            !entry.file_type()?.is_symlink(),
            "example source contains symlink {}",
            path.display()
        );
        if path.is_dir() {
            embed_examples(root, &path, resources)?;
        } else {
            let name = path
                .strip_prefix(root)?
                .to_str()
                .expect("UTF8 example path");
            resources.push_str(&format!(
                "    ({name:?}, include_bytes!({:?})),\n",
                path.to_str().expect("UTF8 example source")
            ));
        }
    }
    Ok(())
}
