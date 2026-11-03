fn main() -> Result<(), Box<dyn std::error::Error>> {
    let proto = std::path::Path::new("../sandbox-access/proto");
    let mut config = prost_build::Config::new();
    config.protoc_executable(protoc_bin_vendored::protoc_bin_path()?);
    config.file_descriptor_set_path(
        std::path::PathBuf::from(std::env::var("OUT_DIR")?).join("openshell.bin"),
    );
    config.compile_protos(&[proto.join("openshell.proto")], &[proto])?;
    println!("cargo:rerun-if-changed=../sandbox-access/proto");
    Ok(())
}
