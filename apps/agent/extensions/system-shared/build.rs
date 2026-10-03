fn main() {
    let root = std::path::PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("Cargo supplies the extension root"),
    );
    adam_extension::build_extension(&root).expect("System shared extension must be valid");
    adam_build::extension();
}
