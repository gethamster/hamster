use std::process::Command;
#[test]
fn native_admission_version_and_help_are_successful() {
    let binary = env!("CARGO_BIN_EXE_system-admission");
    let version = Command::new(binary).arg("--version").output().unwrap();
    assert!(version.status.success());
    assert_eq!(
        String::from_utf8(version.stdout).unwrap().trim(),
        format!("system-admission {}", env!("CARGO_PKG_VERSION"))
    );
    let help = Command::new(binary).arg("--help").output().unwrap();
    assert!(help.status.success());
    let invalid = Command::new(binary).arg("wrong").output().unwrap();
    assert_eq!(invalid.status.code(), Some(2));
}
