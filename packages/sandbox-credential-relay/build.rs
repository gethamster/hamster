use sha2::{Digest, Sha256};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let pins: serde_json::Value = serde_json::from_slice(&std::fs::read("proto/UPSTREAM.json")?)?;
    for (name, expected) in pins["sha256"].as_object().ok_or("missing protocol pins")? {
        let actual = format!(
            "{:x}",
            Sha256::digest(std::fs::read(format!("proto/{name}"))?)
        );
        assert_eq!(
            Some(actual.as_str()),
            expected.as_str(),
            "upstream protocol changed: {name}"
        );
    }
    let mut prost = tonic_prost_build::Config::new();
    prost.protoc_executable(protoc_bin_vendored::protoc_bin_path()?);
    tonic_prost_build::configure().compile_with_config(
        prost,
        &["proto/credential_driver.proto", "proto/openshell.proto"],
        &["proto"],
    )?;
    println!("cargo:rerun-if-changed=proto");
    Ok(())
}
