use std::path::PathBuf;

/// The agent kit's thread-writing rules, which the coding session's guide includes
/// (`delivery_run::GUIDE`). One file serves both: the kit's skill links to it, and this
/// build copies it into the guide. A packaged build stages it under `shared/agent-kit/`
/// (`scripts/native_package.py`); a checkout build reads it from the kit beside this app.
const THREAD_WRITING: [&str; 2] = [
    "shared/agent-kit/thread-writing.md",
    "../studio/agent-kit/skills/hamster-oss/references/thread-writing.md",
];

fn main() {
    adam_build::agent();
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("Cargo manifest"));
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo output"));
    let output = out.join("delivery");
    std::fs::create_dir_all(&output).expect("delivery output directory");
    // Cargo builds again on every run while a watched file is missing. Adam would watch a
    // `delivery/Cargo.toml`, which does not exist, so this names the folder itself; the packages
    // are watched by `agent()` above. Adam's warnings about the folder still show when
    // `adam-compile` packages it.
    adam_build::agent_with(adam_build::BuildOptions {
        manifest_dir: Some(manifest.join("delivery")),
        out_dir: Some(output),
        quiet: true,
        ..Default::default()
    })
    .expect("delivery agent definition");
    println!("cargo:rerun-if-changed=delivery");
    let source = THREAD_WRITING
        .iter()
        .map(|candidate| manifest.join(candidate))
        .find(|path| path.is_file())
        .expect("the agent kit's thread-writing rules (apps/studio/agent-kit/skills/hamster-oss/references/thread-writing.md)");
    // Only the one in use: the other place is empty.
    println!("cargo:rerun-if-changed={}", source.display());
    let rules = std::fs::read(&source).expect("read the thread-writing rules");
    let target = out.join("thread-writing.md");
    // A previous copy may have inherited the packaged source's read-only mode.
    if target.exists() {
        std::fs::remove_file(&target).expect("replace the generated thread-writing rules");
    }
    std::fs::write(&target, rules).expect("write the thread-writing rules");
}
