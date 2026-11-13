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
    println!("cargo:rerun-if-changed=src/proxy.parts");

    // Assemble proxy.rs from fixed parts (http_body::Frame already applied).
    let parts_dir = std::path::Path::new("src/proxy.parts");
    let mut proxy = String::new();
    let mut i = 0usize;
    loop {
        let part = parts_dir.join(format!("{i:02}.txt"));
        if !part.exists() {
            break;
        }
        proxy.push_str(&std::fs::read_to_string(&part)?);
        println!("cargo:rerun-if-changed={}", part.display());
        i += 1;
    }
    if i == 0 {
        return Err("missing src/proxy.parts".into());
    }
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR")?).join("proxy.rs");
    std::fs::write(out, proxy)?;
    Ok(())
}
