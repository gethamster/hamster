use super::*;

fn binding(tenant: &str) -> Binding {
    Binding::for_tenant(tenant, "private-fixture-token").expect("canonical binding")
}

#[test]
fn policy_principal_is_canonical_disjoint_and_workspace_bound() {
    let tenant = binding("tenant-a");
    assert_eq!(
        network_policy_principal(&tenant).expect("policy subject"),
        "tenant:tenant-a:network-policy"
    );
    let other = binding("tenant-a-network-policy");
    assert_ne!(
        network_policy_principal(&tenant).expect("policy subject"),
        other.tenant_principal
    );
    assert_ne!(
        network_policy_principal(&tenant).expect("policy subject"),
        network_policy_principal(&other).expect("other policy subject")
    );
    for invalid in [
        Binding {
            tenant_id: "bad:tenant".into(),
            ..tenant.clone()
        },
        Binding {
            tenant_principal: "tenant:other".into(),
            ..tenant.clone()
        },
        Binding {
            workspace_id: "other".into(),
            ..tenant.clone()
        },
    ] {
        assert!(network_policy_principal(&invalid).is_err());
        assert!(expected_members(&invalid, true).is_err());
    }
}

#[test]
fn network_opt_in_adds_only_a_separate_workspace_admin_subject() {
    let binding = binding("tenant-a");
    let ordinary = expected_members(&binding, false).expect("ordinary memberships");
    assert_eq!(ordinary.len(), 1);
    assert_eq!(ordinary[0].principal_subject, binding.tenant_principal);
    assert_eq!(ordinary[0].role, WorkspaceRole::User as i32);
    let network = expected_members(&binding, true).expect("network memberships");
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
    let expected = expected_members(&binding, true).expect("memberships");
    let response = |members| ListWorkspaceMembersResponse {
        members,
        next_page_token: String::new(),
    };
    assert!(verify_members(&binding, true, response(expected.clone())).is_ok());
    assert!(verify_members(&binding, false, response(expected.clone())).is_err());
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
        assert!(verify_members(&binding, true, response(members)).is_err());
    }
    assert!(
        verify_members(
            &binding,
            true,
            ListWorkspaceMembersResponse {
                members: expected,
                next_page_token: "more".into()
            }
        )
        .is_err()
    );
}

#[test]
fn exact_member_order_is_stable_and_preserves_observed_metadata() {
    let binding = binding("tenant-a");
    let mut expected = expected_members(&binding, true).expect("memberships");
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
    ensure_members(&mut client, &binding, false)
        .await
        .expect("default user only");
    assert_eq!(
        fixture.state.members.lock().await[&binding.workspace_id],
        expected_members(&binding, false).expect("default memberships")
    );
    ensure_members(&mut client, &binding, true)
        .await
        .expect("scoped policy broker membership");
    ensure_members(&mut client, &binding, true)
        .await
        .expect("idempotent exact readback");
    let expected = expected_members(&binding, true).expect("managed network memberships");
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
    assert!(ensure_members(&mut client, &binding, true).await.is_err());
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
    assert!(ensure_members(&mut client, &binding, true).await.is_err());
    assert_eq!(
        fixture.state.members.lock().await[&binding.workspace_id],
        foreign
    );
    assert!(
        membership::remove_members(&mut client, &binding)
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
    membership::remove_members(&mut client, &binding)
        .await
        .expect("remove both owned memberships");
    assert!(
        fixture.state.members.lock().await[&binding.workspace_id].is_empty(),
        "deprovisioning must not orphan the policy admin"
    );
    membership::remove_members(&mut client, &binding)
        .await
        .expect("idempotent partial-cleanup retry");
}
