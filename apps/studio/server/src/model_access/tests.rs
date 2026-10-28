use super::*;
#[test]
fn connection_targets_require_verified_tenant_owned_enrollment() {
    let candidate = json!({"ownership":"customer","tenant_id":"tenant-a","subject":"12345","exchange_verified":false,"inference_verified":false});
    assert!(connections::validate_enrollment(&candidate, "tenant-a").is_err());
}
