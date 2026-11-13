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
    println!("cargo:rerun-if-changed=src/proxy.rs");

    // Patch Frame import: http_body_util no longer re-exports Frame.
    let source = std::fs::read_to_string("src/proxy.rs")?;
    let mut fixed = source.replace(
        "use http_body_util::{BodyExt, StreamBody};",
        "use http_body::Frame;\nuse http_body_util::{BodyExt, StreamBody};",
    );
    fixed = fixed.replace("http_body_util::Frame::", "Frame::");
    fixed = fixed.replace(
        "    use crate::proto::openshell::v1::{\n        GetProviderCredentialsRequest, GetProviderCredentialsResponse,\n    };",
        "    use crate::proto::openshell::v1::GetProviderCredentialsRequest;",
    );
    // Avoid duplicating the import if source was already patched.
    if fixed.matches("use http_body::Frame;").count() > 1 {
        fixed = fixed.replacen("use http_body::Frame;\n", "", 1);
    }
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR")?).join("proxy.rs");
    std::fs::write(out, fixed)?;
    Ok(())
}
