//! The hold target, cause, backstop and check-result rules.
use super::*;

#[test]
fn targets_and_causes_are_exact() {
    assert_eq!(
        target("track:general-release").unwrap(),
        json!({"kind":"track","track":"general-release"})
    );
    assert!(target("track:stable").is_err());
    let b = "a".repeat(64);
    assert_eq!(
        target(&format!("release:{b}")).unwrap()["build_id"],
        b.as_str()
    );
    assert!(target("release:abc").is_err());
    assert_eq!(
        target("rollout:general-release:standalone-linux-x86_64:tenant-a").unwrap(),
        json!({"kind":"rollout","track":"general-release","deployment_target":"standalone-linux-x86_64","install":"tenant-a"})
    );
    assert!(target("rollout:general-release:Bad Target").is_err());
    assert!(target("project:other").is_err());
    assert_eq!(cause(None).unwrap(), json!({"kind":"thread"}));
    assert_eq!(
        cause(Some(&format!("check:{b}:standalone-linux-x86_64"))).unwrap()["kind"],
        "check"
    );
    assert!(cause(Some("check:x")).is_err());
}

#[test]
fn the_backstop_is_named_settings() {
    // SAFETY: this test alone reads these settings.
    unsafe {
        std::env::remove_var(DEFAULT_HOURS_SETTING);
        std::env::remove_var(MAX_HOURS_SETTING);
    }
    assert_eq!(backstop(), (4, 24));
    assert_eq!(hours(None).unwrap(), 4);
    assert!(hours(Some(25)).is_err());
    assert!(hours(Some(0)).is_err());
    unsafe {
        std::env::set_var(DEFAULT_HOURS_SETTING, "30");
        std::env::set_var(MAX_HOURS_SETTING, "12");
    }
    assert_eq!(backstop(), (12, 12), "the default never passes the most");
    unsafe {
        std::env::set_var(MAX_HOURS_SETTING, "9999");
    }
    assert_eq!(
        backstop().1,
        24,
        "an unreasonable setting falls back to its named default"
    );
    unsafe {
        std::env::remove_var(DEFAULT_HOURS_SETTING);
        std::env::remove_var(MAX_HOURS_SETTING);
    }
}

#[test]
fn a_check_passes_only_for_its_target() {
    let build = json!({"check_results": [
        {"deployment_target": "standalone-linux-x86_64", "status": "failed"},
        {"deployment_target": "kubernetes-linux-x86_64", "status": "passed"}
    ]});
    assert!(check_passed(&build, "kubernetes-linux-x86_64"));
    assert!(!check_passed(&build, "standalone-linux-x86_64"));
    assert!(!check_passed(&json!({}), "kubernetes-linux-x86_64"));
}

#[test]
fn targets_read_plainly() {
    assert_eq!(
        target_words(&json!({"kind":"track","track":"general-release"})),
        "general-release"
    );
    assert_eq!(
        target_words(&json!({"kind":"release","build_id":"1a2b3c4d5e"})),
        "build 1a2b3c4d"
    );
    assert_eq!(
        target_words(
            &json!({"kind":"rollout","track":"general-release","deployment_target":"standalone-linux-x86_64"})
        ),
        "the general-release rollout to standalone-linux-x86_64"
    );
}
