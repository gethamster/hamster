fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Compile the exact pinned OpenShell sources already owned by sandbox-access.
    // No access runtime, credentials, JWT implementation or SDK is linked here.
    let root = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?)
        .join("../sandbox-access/proto");
    let mut prost = tonic_prost_build::Config::new();
    prost.protoc_executable(protoc_bin_vendored::protoc_bin_path()?);
    tonic_prost_build::configure()
        .build_server(false)
        .compile_with_config(
            prost,
            &[root.join("openshell.proto")],
            std::slice::from_ref(&root),
        )?;
    println!("cargo:rerun-if-changed={}", root.display());
    Ok(())
}
