use super::*;
#[test]
fn connection_targets_require_verified_tenant_owned_enrollment() {
    let candidate = json!({"ownership":"customer","tenant_id":"tenant-a","subject":"12345","exchange_verified":false,"inference_verified":false});
    assert!(connections::validate_enrollment(&candidate, "tenant-a").is_err());
}

#[test]
fn trusted_native_vertex_route_is_recognized_without_accepting_other_google_routes() {
    assert!(route("google.vertex.chat").is_ok());
    assert!(route("google.generative_ai.chat").is_err());
    assert!(route("vertex").is_err());
}
