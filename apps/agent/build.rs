use std::path::PathBuf;

fn main() {
    adam_build::agent();
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("Cargo manifest"));
    let output = PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo output")).join("delivery");
    std::fs::create_dir_all(&output).expect("delivery output directory");
    adam_build::agent_with(adam_build::BuildOptions {
        manifest_dir: Some(manifest.join("delivery")),
        out_dir: Some(output),
        ..Default::default()
    })
    .expect("delivery agent definition");
}
