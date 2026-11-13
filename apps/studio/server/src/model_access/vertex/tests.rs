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
/// The broker side computes the same ids from the published formula; these vectors are
/// published with it and must never change.
#[test]
fn derived_connection_id_matches_the_published_vectors() {
    for (tenant, organization, expected) in [
        (
            "pcbdc1bcb6d8d4f2803",
            "6f1c2a3e-8b4d-4e5f-9a6b-7c8d9e0f1a2b",
            "1d44a810-eca8-5ae4-93f5-419815c3d5bd",
        ),
        (
            "tenant-fixture",
            "00000000-0000-4000-8000-000000000001",
            "f7c55f9f-b954-5a78-b546-d8bd324b5fc1",
        ),
        (
            "p52d0a1b2c3d4e5f6a7",
            "d3b07384-d9a0-4c9b-8f6e-1a2b3c4d5e6f",
            "5f7c2146-5599-5e9d-a706-bf9d5d5a70b8",
        ),
        (
            "A-Mixed-Case-Tenant",
            "FFFFFFFF-FFFF-4FFF-BFFF-FFFFFFFFFFFF",
            "c5d53560-956a-5c09-855e-103fcf343007",
        ),
        (
            "release-0123456789ab",
            "12345678-1234-4123-8123-123456789abc",
            "a2628150-b3f6-5cf7-8675-9995c765ff28",
        ),
    ] {
        let organization: Uuid = organization.parse().unwrap();
        assert_eq!(
            connections::platform_connection_id(tenant, organization, PROVIDER).to_string(),
            expected,
            "{tenant}"
        );
    }
}
