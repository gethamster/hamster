fn main() {
    let root = std::path::PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("Cargo supplies the extension root"),
    );
    adam_extension::build_extension(&root).expect("System shared extension must be valid");
    adam_build::extension();
    // The manifests are generated into the source tree, which a fresh checkout or an
    // image build copies without them while its cached build output says this ran.
    // Watching them makes Cargo rerun the script whenever they are missing.
    for generated in [
        "extension/_manifest.json",
        "extension/discovery-manifest.json",
    ] {
        println!("cargo:rerun-if-changed={generated}");
    }
}
