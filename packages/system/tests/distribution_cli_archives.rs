use std::path::Path;
use std::process::Command;

#[test]
fn platform_cli_archives_preserve_provenance_and_native_catalogs() {
    let test =
        Path::new(env!("SYSTEM_REPOSITORY_ROOT")).join("scripts/package_distribution_test.py");
    let output = Command::new("python3")
        .arg("-B")
        .arg(test)
        .output()
        .expect("run platform CLI archive regressions");
    assert!(
        output.status.success(),
        "platform CLI archive regressions failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
