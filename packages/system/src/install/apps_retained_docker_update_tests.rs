use super::*;

#[test]
fn owner_update_provenance_failure_preserves_routes_history_and_runtime() {
    let f = Fixture::new();
    let runtime = Runtime {
        rustfs_oidc_config: None,
        organization_id: "org".into(),
        studio_url: "http://127.0.0.1:31990".into(),
        native_url: f.owner.url.clone(),
        postgres_name: String::new(),
        postgres_image: String::new(),
        native_deployment_id: f.owner.deployment_id.clone(),
        studio_env: Environment::from([(
            "STUDIO_ORGANIZATION_EXECUTION_JSON".into(),
            "old-route".into(),
        )]),
        native_env: f.owner.environment.clone(),
        native_package_root: f.owner.package_root.clone(),
        processes: BTreeMap::new(),
        retained_native: Vec::new(),
    };
    let before = serde_json::to_value(&runtime).unwrap();
    private_json(&f.p.options.state.join("apps/runtime.json"), &before).unwrap();
    fs::write(
        f.p.options.state.join("apps/native/history"),
        b"retained history",
    )
    .unwrap();
    let mut broken = f.prior.clone();
    *broken
        .pointer_mut(&format!(
            "/images/{}~1core~1discover/nativeDeploymentId",
            f.p.options.scope
        ))
        .unwrap() = json!("foreign-owner");
    f.save_prior(&broken);
    assert!(super::super::validate_owner_update(&f.p, &runtime).is_err());
    assert_eq!(serde_json::to_value(&runtime).unwrap(), before);
    assert_eq!(
        serde_json::from_slice::<Value>(
            &fs::read(f.p.options.state.join("apps/runtime.json")).unwrap()
        )
        .unwrap(),
        before
    );
    assert_eq!(
        fs::read(f.p.options.state.join("apps/native/history")).unwrap(),
        b"retained history"
    );
    assert!(runtime.retained_native.is_empty());
}
