fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut prost = tonic_prost_build::Config::new();
    prost.protoc_executable(protoc_bin_vendored::protoc_bin_path()?);
    tonic_prost_build::configure()
        .build_server(false)
        .file_descriptor_set_path(
            std::path::PathBuf::from(std::env::var("OUT_DIR")?).join("openshell.bin"),
        )
        .compile_with_config(prost, &["proto/openshell.proto"], &["proto"])?;
    println!("cargo:rerun-if-changed=proto");
    Ok(())
}
