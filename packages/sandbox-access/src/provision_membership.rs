//! Exact tenant workspace membership, including a separate policy-only broker subject.
use super::{remote, scope};
use crate::{ApiError, config::DeploymentProfile, proto::openshell::v1::*, store::Binding};
use axum::http::StatusCode;
use std::collections::BTreeSet;
use tonic::transport::Channel;

/// Derive a distinct broker subject without accepting caller-selected authority.
pub(crate) fn network_policy_principal(
    binding: &Binding,
    deployment_profile: DeploymentProfile,
) -> Result<String, ApiError> {
    deployment_profile
        .tenant_name(&binding.tenant_id)
        .map_err(|_| mismatch("binding_invalid"))?;
    if binding.workspace_id != binding.tenant_id
        || (binding.policy_principal.is_empty()
            || binding.policy_principal == binding.tenant_principal)
    {
        return Err(mismatch("binding_invalid"));
    }
    let principal = binding.policy_principal.clone();
    if principal.len() > 192 {
        return Err(mismatch("binding_invalid"));
    }
    Ok(principal)
}

/// Describe the complete operator-owned membership set for one workspace.
pub(crate) fn expected_members(
    binding: &Binding,
    network_enabled: bool,
    deployment_profile: DeploymentProfile,
) -> Result<Vec<WorkspaceMember>, ApiError> {
    deployment_profile
        .tenant_name(&binding.tenant_id)
        .map_err(|_| mismatch("binding_invalid"))?;
    if binding.workspace_id != binding.tenant_id || binding.tenant_principal.is_empty() {
        return Err(mismatch("binding_invalid"));
    }
    let network = network_enabled
        .then(|| network_policy_principal(binding, deployment_profile))
        .transpose()?;
    let user = WorkspaceMember {
        principal_subject: binding.tenant_principal.clone(),
        role: WorkspaceRole::User as i32,
        ..Default::default()
    };
    let mut members = if let Some(network) = network {
        vec![
            user,
            WorkspaceMember {
                principal_subject: network,
                role: WorkspaceRole::Admin as i32,
                ..Default::default()
            },
        ]
    } else {
        vec![user]
    };
    if let Some(owner) = &binding.owner_principal {
        if owner == &binding.tenant_principal || owner == &binding.policy_principal {
            return Err(mismatch("binding_invalid"));
        }
        members.push(WorkspaceMember {
            principal_subject: owner.clone(),
            role: WorkspaceRole::User as i32,
            ..Default::default()
        });
    }
    members.sort_by(|left, right| left.principal_subject.cmp(&right.principal_subject));
    Ok(members)
}

/// Describe the memberships removal revokes. A binding enrolled before policy
/// principals were stored owns the broker subject the retired signer derived.
fn removal_members(
    binding: &Binding,
    deployment_profile: DeploymentProfile,
) -> Result<Vec<WorkspaceMember>, ApiError> {
    if !binding.policy_principal.is_empty() {
        return expected_members(binding, true, deployment_profile);
    }
    let legacy = Binding {
        policy_principal: format!("tenant:{}:network-policy", binding.tenant_id),
        ..binding.clone()
    };
    expected_members(&legacy, true, deployment_profile)
}

/// Verify exact subjects and roles while preserving observed membership metadata.
pub(crate) fn verify_members(
    binding: &Binding,
    network_enabled: bool,
    response: ListWorkspaceMembersResponse,
    deployment_profile: DeploymentProfile,
) -> Result<Vec<WorkspaceMember>, ApiError> {
    let expected = expected_members(binding, network_enabled, deployment_profile)?;
    validate_subset(&expected, &response)?;
    if response.members.len() != expected.len() {
        return Err(mismatch("membership_mismatch"));
    }
    let mut members = response.members;
    members.sort_by(|left, right| left.principal_subject.cmp(&right.principal_subject));
    Ok(members)
}

/// Add only missing owned memberships, then read back the exact complete set.
pub(crate) async fn ensure_members(
    client: &mut open_shell_client::OpenShellClient<Channel>,
    binding: &Binding,
    network_enabled: bool,
    deployment_profile: DeploymentProfile,
    replaced_owner: Option<&str>,
) -> Result<(), ApiError> {
    let expected = expected_members(binding, network_enabled, deployment_profile)?;
    let mut existing = read_members(client, binding).await?;
    // Replace only the two deterministic subjects from the retired local signer
    // and a lifecycle owner that re-enrollment replaced. All replacement
    // memberships are installed before any old one is removed.
    let previous: Vec<String> = [
        format!("tenant:{}", binding.tenant_id),
        format!("tenant:{}:network-policy", binding.tenant_id),
    ]
    .into_iter()
    .chain(replaced_owner.map(str::to_owned))
    .collect();
    let retired: Vec<_> = existing
        .members
        .iter()
        .filter(|member| {
            previous.contains(&member.principal_subject)
                && !expected
                    .iter()
                    .any(|current| current.principal_subject == member.principal_subject)
        })
        .map(|member| member.principal_subject.clone())
        .collect();
    existing
        .members
        .retain(|member| !retired.contains(&member.principal_subject));
    validate_subset(&expected, &existing)?;
    for member in expected.iter().filter(|expected| {
        !existing
            .members
            .iter()
            .any(|actual| actual.principal_subject == expected.principal_subject)
    }) {
        let added = client
            .add_workspace_member(AddWorkspaceMemberRequest {
                workspace_scope: scope(&binding.workspace_id),
                principal_subject: member.principal_subject.clone(),
                role: member.role,
                request_id: String::new(),
            })
            .await;
        if let Err(error) = added
            && error.code() != tonic::Code::AlreadyExists
        {
            return Err(remote(error));
        }
    }
    for subject in retired {
        client
            .remove_workspace_member(RemoveWorkspaceMemberRequest {
                workspace_scope: scope(&binding.workspace_id),
                principal_subject: subject,
                allow_missing: true,
                request_id: String::new(),
            })
            .await
            .map_err(remote)?;
    }
    verify_members(
        binding,
        network_enabled,
        read_members(client, binding).await?,
        deployment_profile,
    )?;
    Ok(())
}

/// Reject foreign workspace or membership authority before destructive cleanup.
pub(super) async fn verify_removal(
    client: &mut open_shell_client::OpenShellClient<Channel>,
    binding: &Binding,
    deployment_profile: DeploymentProfile,
) -> Result<bool, ApiError> {
    let expected = removal_members(binding, deployment_profile)?;
    let workspace = match client
        .get_workspace(GetWorkspaceRequest {
            name: binding.workspace_id.clone(),
        })
        .await
    {
        Ok(response) => response.into_inner().workspace,
        Err(error) if error.code() == tonic::Code::NotFound => return Ok(false),
        Err(error) => return Err(remote(error)),
    };
    let metadata = workspace
        .and_then(|workspace| workspace.metadata)
        .ok_or(mismatch("workspace_not_owned"))?;
    if metadata.name != binding.workspace_id
        || metadata.labels.get("platform.tenant-id") != Some(&binding.tenant_id)
        || metadata
            .labels
            .get("platform.managed-by")
            .map(String::as_str)
            != Some("sandbox-access")
    {
        return Err(mismatch("workspace_not_owned"));
    }
    validate_subset(&expected, &read_members(client, binding).await?)?;
    Ok(true)
}

/// Remove both owned subjects, including a broker left by an earlier enabled profile.
pub(crate) async fn remove_members(
    client: &mut open_shell_client::OpenShellClient<Channel>,
    binding: &Binding,
    deployment_profile: DeploymentProfile,
) -> Result<(), ApiError> {
    if !verify_removal(client, binding, deployment_profile).await? {
        return Ok(());
    }
    for member in removal_members(binding, deployment_profile)? {
        let removed = client
            .remove_workspace_member(RemoveWorkspaceMemberRequest {
                workspace_scope: scope(&binding.workspace_id),
                principal_subject: member.principal_subject,
                allow_missing: true,
                request_id: String::new(),
            })
            .await;
        if let Err(error) = removed
            && error.code() != tonic::Code::NotFound
        {
            return Err(remote(error));
        }
    }
    let remaining = read_members(client, binding).await?;
    if !remaining.next_page_token.is_empty() || !remaining.members.is_empty() {
        return Err(mismatch("membership_mismatch"));
    }
    Ok(())
}

async fn read_members(
    client: &mut open_shell_client::OpenShellClient<Channel>,
    binding: &Binding,
) -> Result<ListWorkspaceMembersResponse, ApiError> {
    client
        .list_workspace_members(ListWorkspaceMembersRequest {
            workspace_scope: scope(&binding.workspace_id),
            page_size: 1000,
            page_token: String::new(),
        })
        .await
        .map(|response| response.into_inner())
        .map_err(remote)
}

fn validate_subset(
    expected: &[WorkspaceMember],
    response: &ListWorkspaceMembersResponse,
) -> Result<(), ApiError> {
    let subjects: BTreeSet<_> = response
        .members
        .iter()
        .map(|member| &member.principal_subject)
        .collect();
    if !response.next_page_token.is_empty()
        || subjects.len() != response.members.len()
        || !response.members.iter().all(|actual| {
            expected.iter().any(|expected| {
                actual.principal_subject == expected.principal_subject
                    && actual.role == expected.role
            })
        })
    {
        return Err(mismatch("membership_mismatch"));
    }
    Ok(())
}
fn mismatch(code: &'static str) -> ApiError {
    ApiError(StatusCode::CONFLICT, code)
}
