use super::*;
use crate::config::DeploymentProfile;

fn binding(tenant: &str) -> Binding {
    let mut binding = Binding::for_tenant(tenant).expect("canonical binding");
    binding.policy_principal = format!("tenant:{tenant}:network-policy");
    binding
}

#[test]
fn policy_principal_is_canonical_disjoint_and_workspace_bound() {
    let tenant = binding("tenant-a");
    assert_eq!(
        network_policy_principal(&tenant, DeploymentProfile::Hosted).expect("policy subject"),
        "tenant:tenant-a:network-policy"
    );
    let other = binding("tenant-a-network-policy");
    assert_ne!(
        network_policy_principal(&tenant, DeploymentProfile::Hosted).expect("policy subject"),
        other.tenant_principal
    );
    assert_ne!(
        network_policy_principal(&tenant, DeploymentProfile::Hosted).expect("policy subject"),
        network_policy_principal(&other, DeploymentProfile::Hosted).expect("other policy subject")
    );
    for invalid in [
        Binding {
            tenant_id: "bad:tenant".into(),
            ..tenant.clone()
        },
        Binding {
            policy_principal: tenant.tenant_principal.clone(),
            ..tenant.clone()
        },
        Binding {
            workspace_id: "other".into(),
            ..tenant.clone()
        },
    ] {
        assert!(network_policy_principal(&invalid, DeploymentProfile::Hosted).is_err());
        assert!(expected_members(&invalid, true, DeploymentProfile::Hosted).is_err());
    }
}

#[test]
fn network_opt_in_adds_only_a_separate_workspace_admin_subject() {
    let binding = binding("tenant-a");
    let ordinary =
        expected_members(&binding, false, DeploymentProfile::Hosted).expect("ordinary memberships");
    assert_eq!(ordinary.len(), 1);
    assert_eq!(ordinary[0].principal_subject, binding.tenant_principal);
    assert_eq!(ordinary[0].role, WorkspaceRole::User as i32);
    let network =
        expected_members(&binding, true, DeploymentProfile::Hosted).expect("network memberships");
    assert_eq!(network.len(), 2);
    assert_eq!(network[0], ordinary[0]);
    assert_eq!(
        network[1].principal_subject,
        "tenant:tenant-a:network-policy"
    );
    assert_eq!(network[1].role, WorkspaceRole::Admin as i32);
}

#[test]
fn membership_verification_rejects_elevation_duplicates_and_foreign_administrators() {
    let binding = binding("tenant-a");
    let expected =
        expected_members(&binding, true, DeploymentProfile::Hosted).expect("memberships");
    let response = |members| ListWorkspaceMembersResponse {
        members,
        next_page_token: String::new(),
    };
    assert!(
        verify_members(
            &binding,
            true,
            response(expected.clone()),
            DeploymentProfile::Hosted
        )
        .is_ok()
    );
    assert!(
        verify_members(
            &binding,
            false,
            response(expected.clone()),
            DeploymentProfile::Hosted
        )
        .is_err()
    );
    let mut elevated = expected.clone();
    elevated[0].role = WorkspaceRole::Admin as i32;
    let mut downgraded = expected.clone();
    downgraded[1].role = WorkspaceRole::User as i32;
    let mut foreign = expected.clone();
    foreign.push(WorkspaceMember {
        principal_subject: "tenant:other:network-policy".into(),
        role: WorkspaceRole::Admin as i32,
        ..Default::default()
    });
    let mut duplicated = expected.clone();
    duplicated.push(expected[0].clone());
    for members in [
        elevated,
        downgraded,
        foreign,
        duplicated,
        vec![expected[0].clone()],
    ] {
        assert!(
            verify_members(&binding, true, response(members), DeploymentProfile::Hosted).is_err()
        );
    }
    assert!(
        verify_members(
            &binding,
            true,
            ListWorkspaceMembersResponse {
                members: expected,
                next_page_token: "more".into()
            },
            DeploymentProfile::Hosted
        )
        .is_err()
    );
}

#[test]
fn exact_member_order_is_stable_and_preserves_observed_metadata() {
    let binding = binding("tenant-a");
    let mut expected =
        expected_members(&binding, true, DeploymentProfile::Hosted).expect("memberships");
    expected[1].metadata = Some(crate::proto::openshell::datamodel::v1::ObjectMeta {
        id: "observed-policy-membership".into(),
        resource_version: 7,
        ..Default::default()
    });
    let mut reversed = expected.clone();
    reversed.reverse();
    let observed = verify_members(
        &binding,
        true,
        ListWorkspaceMembersResponse {
            members: reversed,
            next_page_token: String::new(),
        },
        DeploymentProfile::Hosted,
    )
    .expect("exact observed memberships");
    assert_eq!(observed, expected);
}

#[tokio::test]
async fn real_operator_enrollment_adds_exact_scoped_roles_and_rejects_role_drift() {
    let fixture = crate::test_fixture::fixture().await;
    let binding = binding("membership-test");
    let mut client = admin_client(&fixture.app)
        .await
        .expect("verified operator channel");
    client
        .create_workspace(CreateWorkspaceRequest {
            name: binding.workspace_id.clone(),
            labels: HashMap::from([
                ("platform.tenant-id".into(), binding.tenant_id.clone()),
                ("platform.managed-by".into(), "sandbox-access".into()),
            ]),
            request_id: String::new(),
        })
        .await
        .expect("owned workspace");
    ensure_members(
        &mut client,
        &binding,
        false,
        DeploymentProfile::Hosted,
        None,
    )
    .await
    .expect("default user only");
    assert_eq!(
        fixture.state.members.lock().await[&binding.workspace_id],
        expected_members(&binding, false, DeploymentProfile::Hosted).expect("default memberships")
    );
    ensure_members(&mut client, &binding, true, DeploymentProfile::Hosted, None)
        .await
        .expect("scoped policy broker membership");
    ensure_members(&mut client, &binding, true, DeploymentProfile::Hosted, None)
        .await
        .expect("idempotent exact readback");
    let expected = expected_members(&binding, true, DeploymentProfile::Hosted)
        .expect("managed network memberships");
    assert_eq!(
        fixture.state.members.lock().await[&binding.workspace_id],
        expected
    );
    let elevated = {
        let mut members = fixture.state.members.lock().await;
        let actual = members
            .get_mut(&binding.workspace_id)
            .expect("workspace memberships");
        actual[0].role = WorkspaceRole::Admin as i32;
        actual.clone()
    };
    assert!(
        ensure_members(&mut client, &binding, true, DeploymentProfile::Hosted, None)
            .await
            .is_err()
    );
    assert_eq!(
        fixture.state.members.lock().await[&binding.workspace_id],
        elevated,
        "enrollment cannot repair or adopt a foreign elevated role"
    );
    fixture
        .state
        .members
        .lock()
        .await
        .insert(binding.workspace_id.clone(), expected.clone());
    let mut foreign = expected.clone();
    foreign.push(WorkspaceMember {
        principal_subject: "tenant:other:network-policy".into(),
        role: WorkspaceRole::Admin as i32,
        ..Default::default()
    });
    fixture
        .state
        .members
        .lock()
        .await
        .insert(binding.workspace_id.clone(), foreign.clone());
    assert!(
        ensure_members(&mut client, &binding, true, DeploymentProfile::Hosted, None)
            .await
            .is_err()
    );
    assert_eq!(
        fixture.state.members.lock().await[&binding.workspace_id],
        foreign
    );
    assert!(
        membership::remove_members(&mut client, &binding, DeploymentProfile::Hosted)
            .await
            .is_err(),
        "removal cannot adopt a foreign administrator"
    );
    assert_eq!(
        fixture.state.members.lock().await[&binding.workspace_id],
        foreign
    );
    fixture
        .state
        .members
        .lock()
        .await
        .insert(binding.workspace_id.clone(), expected);
    membership::remove_members(&mut client, &binding, DeploymentProfile::Hosted)
        .await
        .expect("remove both owned memberships");
    assert!(
        fixture.state.members.lock().await[&binding.workspace_id].is_empty(),
        "deprovisioning must not orphan the policy admin"
    );
    membership::remove_members(&mut client, &binding, DeploymentProfile::Hosted)
        .await
        .expect("idempotent partial-cleanup retry");
}

#[tokio::test]
async fn removal_revokes_a_binding_enrolled_before_policy_principals_were_stored() {
    let fixture = crate::test_fixture::fixture().await;
    let legacy = Binding::for_tenant("legacy-test").expect("legacy binding");
    assert!(legacy.policy_principal.is_empty());
    let mut client = admin_client(&fixture.app)
        .await
        .expect("verified operator channel");
    client
        .create_workspace(CreateWorkspaceRequest {
            name: legacy.workspace_id.clone(),
            labels: HashMap::from([
                ("platform.tenant-id".into(), legacy.tenant_id.clone()),
                ("platform.managed-by".into(), "sandbox-access".into()),
            ]),
            request_id: String::new(),
        })
        .await
        .expect("owned workspace");
    let enrolled = expected_members(&binding("legacy-test"), true, DeploymentProfile::Hosted)
        .expect("retired signer memberships");
    let mut foreign = enrolled.clone();
    foreign.push(WorkspaceMember {
        principal_subject: "tenant:other:network-policy".into(),
        role: WorkspaceRole::Admin as i32,
        ..Default::default()
    });
    fixture
        .state
        .members
        .lock()
        .await
        .insert(legacy.workspace_id.clone(), foreign.clone());
    assert!(
        membership::remove_members(&mut client, &legacy, DeploymentProfile::Hosted)
            .await
            .is_err(),
        "removal cannot adopt a foreign administrator"
    );
    assert_eq!(
        fixture.state.members.lock().await[&legacy.workspace_id],
        foreign
    );
    fixture
        .state
        .members
        .lock()
        .await
        .insert(legacy.workspace_id.clone(), enrolled);
    membership::remove_members(&mut client, &legacy, DeploymentProfile::Hosted)
        .await
        .expect("remove the retired signer memberships");
    assert!(fixture.state.members.lock().await[&legacy.workspace_id].is_empty());
}

fn studio_binding() -> Binding {
    let mut value = Binding::for_profile("studio", crate::config::DeploymentProfile::Standalone)
        .expect("operator-approved standalone binding");
    value.policy_principal = "tenant:studio:network-policy".into();
    value
}

#[test]
fn standalone_studio_without_network_has_only_its_user_membership() {
    let binding = studio_binding();
    let members = expected_members(&binding, false, DeploymentProfile::Standalone)
        .expect("standalone memberships");
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].principal_subject, "tenant:studio");
    assert_eq!(members[0].role, WorkspaceRole::User as i32);
}

#[test]
fn standalone_studio_network_has_only_its_scoped_policy_administrator() {
    let binding = studio_binding();
    let members = expected_members(&binding, true, DeploymentProfile::Standalone)
        .expect("standalone network memberships");
    assert_eq!(members.len(), 2);
    assert_eq!(members[0].principal_subject, "tenant:studio");
    assert_eq!(members[0].role, WorkspaceRole::User as i32);
    assert_eq!(members[1].principal_subject, "tenant:studio:network-policy");
    assert_eq!(members[1].role, WorkspaceRole::Admin as i32);
}

#[test]
fn hosted_tenant_boundary_keeps_studio_reserved() {
    assert!(
        crate::config::DeploymentProfile::Hosted
            .tenant_name("studio")
            .is_err()
    );
    assert!(crate::config::tenant_name("studio").is_err());
    assert!(Binding::for_tenant("studio").is_err());
}

#[test]
fn trusted_membership_profile_cannot_adopt_another_deployment_tenant() {
    let studio = studio_binding();
    assert!(network_policy_principal(&studio, DeploymentProfile::Hosted).is_err());
    for network_enabled in [false, true] {
        assert!(expected_members(&studio, network_enabled, DeploymentProfile::Hosted).is_err());
    }
    let root = tempfile::tempdir().expect("private standalone state");
    let store = crate::store::Store::open_for_profile(
        root.path(),
        DeploymentProfile::Standalone,
        Some("instance-a"),
    )
    .expect("configured instance");
    assert!(store.prepare("instance-a").is_ok());
    assert!(store.prepare("tenant-a").is_err());
    assert!(store.publish(binding("tenant-a")).is_err());
}
