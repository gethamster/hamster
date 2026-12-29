const GENERATED: [&str; 2] = ["_manifest.json", "discovery-manifest.json"];

fn main() {
    let root = std::path::PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("Cargo supplies the extension root"),
    );
    adam_extension::build_extension(&root).expect("System shared extension must be valid");
    adam_build::extension();
    // The manifests are generated into the source tree, which a fresh checkout or an
    // image build copies without them while its cached build output says this ran.
    // Watching them makes Cargo rerun the script whenever they are missing.
    for generated in GENERATED {
        println!("cargo:rerun-if-changed=extension/{generated}");
    }
    if let Err(error) = keep_older_than_this_run(&root.join("extension")) {
        println!("cargo:warning=The next build repeats this one: {error}");
    }
}

/// `build_extension` writes the manifests anew each time, and Cargo runs this script again when
/// anything it watches is newer than the start of its last run. So the manifests and their folder
/// get the time of an authored file. Authored files keep their own, so a change to one still counts.
fn keep_older_than_this_run(extension: &std::path::Path) -> std::io::Result<()> {
    let authored = std::fs::metadata(extension.join("extension.rs"))?.modified()?;
    for generated in GENERATED {
        std::fs::File::open(extension.join(generated))?.set_modified(authored)?;
    }
    std::fs::File::open(extension)?.set_modified(authored)
}
