use super::*;
use chrono::Duration;
fn binding() -> Binding {
    Binding {
        project_id: "system-test".into(),
        location: "global".into(),
        model_id: MODEL.into(),
        service_account: "test-vertex@system-test.iam.gserviceaccount.com".into(),
    }
}
#[test]
fn direct_vm_binding_requires_no_openshell_export_or_consumer_identity() {
    let public = json!({"project_id":"system-test","location":"global","model_id":"gemini-4-argon",
        "service_account":"test-vertex@system-test.iam.gserviceaccount.com"});
    let binding = serde_json::from_value::<Binding>(public).unwrap();
    binding.validate().unwrap();
}
#[test]
fn public_binding_requires_a_valid_configured_principal_and_pinned_model() {
    let source = binding();
    source.validate().unwrap();
    let mut alternate = source.clone();
    alternate.project_id = "other-project".into();
    alternate.service_account = "other-account@other-project.iam.gserviceaccount.com".into();
    alternate.validate().unwrap();
    for (field, value) in [
        ("access_token", "private"),
        ("openshell_provider_id", "old-export"),
        ("google_subject", "consumer"),
    ] {
        let mut public = source.value().unwrap();
        public[field] = json!(value);
        assert!(
            serde_json::from_value::<Binding>(public).is_err(),
            "field {field}"
        );
    }
    let mut changed = source.clone();
    changed.service_account = "other-account@other-project.iam.gserviceaccount.com".into();
    assert!(changed.validate().is_err());
    changed = source.clone();
    changed.project_id = "other-project".into();
    assert!(changed.validate().is_err());
    changed = source.clone();
    changed.model_id = "other-model".into();
    assert!(changed.validate().is_err());
}
#[test]
fn hosted_google_enrollment_requires_platform_ownership() {
    let now = Utc::now() - Duration::seconds(1);
    let args = json!({"tenant_id":"studio","provider":PROVIDER,"ownership":"platform","connection_revision":1,
        "google_subject":"103490330938874148670","enrollment_id":"not-native-identity","exchange_verified_at":now,"inference_verified_at":now});
    assert!(connections::validate_enrollment(&args, "studio").is_ok());
    let mut customer = args;
    customer["ownership"] = json!("customer");
    assert!(connections::validate_enrollment(&customer, "studio").is_err());
}
