use super::*;
use crate::source::{
    agent, catalog, create, github, our_git, revisions as source_revisions, status,
};
use sqlx::PgPool;

async fn member(pool: &PgPool, org: Uuid, actions: &[&str]) -> anyhow::Result<CurrentUser> {
    let user = Uuid::new_v4();
    let role = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Git permission fixture')")
        .bind(user)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(user)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,$3,$4)")
        .bind(role)
        .bind(org)
        .bind(format!("Git fixture {role}"))
        .bind(actions)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$2,'user',$3,$4,'allow')")
        .bind(Uuid::new_v4()).bind(org).bind(user).bind(role).execute(pool).await?;
    Ok(CurrentUser {
        user_id: user,
        session_id: Uuid::new_v4(),
    })
}

fn refused<T>(result: &AppResult<T>) -> bool {
    matches!(
        result,
        Err(AppError::Forbidden | AppError::ForbiddenBecause(_))
    )
}

/// Whether `user` is refused each project repository operation: creating, choosing
/// GitHub repositories, the source status, the selectable list and merged revisions.
async fn project_repositories_refused(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    user: CurrentUser,
) -> [bool; 5] {
    let path = || Path((org, project));
    [
        refused(
            &create::create_in(
                state,
                user,
                org,
                project,
                create::Creation::named(Uuid::nil(), "fixture"),
            )
            .await,
        ),
        refused(&github::save(state, user.user_id, org, project, Vec::new()).await),
        refused(&status::get(State(state.clone()), user, path()).await),
        refused(&catalog::list(State(state.clone()), user, path()).await),
        refused(&source_revisions::recent(State(state.clone()), user, path()).await),
    ]
}

/// Whether `user` is refused connecting the installation repository `full_name` to `project`.
async fn installation_refused(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    user: CurrentUser,
    full_name: &str,
) -> anyhow::Result<bool> {
    let enrollment = serde_json::from_value(
        json!({"operationId": Uuid::new_v4(), "fullName": full_name, "baseBranch": "main"}),
    )?;
    Ok(refused(
        &our_git::enroll_installation(
            State(state.clone()),
            user,
            Path((org, project)),
            Json(enrollment),
        )
        .await,
    ))
}

/// Whether `user` is refused what stays with the organization's administrators:
/// enrolling with a pasted token, and exporting to another host.
async fn administration_refused(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    user: CurrentUser,
) -> anyhow::Result<[bool; 2]> {
    let pasted = serde_json::from_value(
        json!({"operationId": Uuid::new_v4(), "fullName": "fixture/permissions", "baseBranch": "main", "token": "fixture"}),
    )?;
    Ok([
        refused(
            &our_git::enroll(
                State(state.clone()),
                user,
                Path((org, project)),
                Json(pasted),
            )
            .await,
        ),
        refused(&agent::export_remove(state, user.user_id, org, project).await),
    ])
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_git_source_roles_enforce_read_write_merge_and_denials() -> anyhow::Result<()> {
    studio_db::test_util::isolated("source_permissions", exercise).await
}

async fn exercise(pool: PgPool) -> anyhow::Result<()> {
    let recorded = || Query(ChangeListQuery { recorded: true });
    let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
    let owner: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Git permissions','git-permissions')")
        .bind(project).bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(owner).execute(&pool).await?;
    let reader = member(&pool, org, &["git_read"]).await?;
    let writer = member(&pool, org, &["git_read", "git_write"]).await?;
    let merger = member(&pool, org, &["git_read", "git_write", "git_merge"]).await?;
    let administrator = member(&pool, org, &["manage_org"]).await?;
    let admin = member(&pool, org, &["manage_org", "git_merge"]).await?;

    let repository = Uuid::new_v4();
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','our-git','token',$2,'organization',$3,$4,'Our Git',$2,$2,$5,'active')")
        .bind(repository).bind(format!("source-{repository}")).bind(org).bind(owner)
        .bind(json!({"remote":"https://forge.example/fixture/permissions.git"})).execute(&pool).await?;
    sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'fixture/permissions','main',true)")
        .bind(repository).bind(project).execute(&pool).await?;
    let ours = Uuid::new_v4();
    let github = Uuid::new_v4();
    for (id, provider, repository_id) in [
        (ours, "our_git", repository.to_string()),
        (github, "github", "42".into()),
    ] {
        sqlx::query("INSERT INTO source_merged_revisions(id,project_id,provider,repository_id,branch_ref,commit_sha,tree_sha,approval_reference,merged_at) VALUES($1,$2,$3,$4,'refs/heads/main',$5,$6,$7,now())")
            .bind(id).bind(project).bind(provider).bind(repository_id).bind("a".repeat(40))
            .bind("b".repeat(40)).bind(format!("fixture:{provider}")).execute(&pool).await?;
    }
    let changes = list(
        State(state.clone()),
        reader,
        Path((org, project)),
        recorded(),
    )
    .await?
    .0;
    assert_eq!(changes["changes"].as_array().unwrap().len(), 1);
    assert_eq!(changes["changes"][0]["provider"], "our_git");
    assert!(matches!(
        detail(
            State(state.clone()),
            reader,
            Path((org, project, format!("revision:{github}")))
        )
        .await,
        Err(AppError::NotFound)
    ));

    let github_project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'GitHub permissions','github-permissions')")
        .bind(github_project).bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(github_project).bind(org).bind(owner).execute(&pool).await?;
    sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type,connected_by) VALUES($1,4242,'fixture','Organization',$2)")
        .bind(org).bind(owner).execute(&pool).await?;
    sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch,added_by) VALUES($1,$2,4242,42,'fixture/permissions','main',$3)")
        .bind(github_project).bind(org).bind(owner).execute(&pool).await?;
    let selected = Uuid::new_v4();
    sqlx::query("INSERT INTO source_merged_revisions(id,project_id,provider,repository_id,branch_ref,commit_sha,tree_sha,approval_reference,merged_at) VALUES($1,$2,'github','42','refs/heads/main',$3,$4,'fixture:selected',now())")
        .bind(selected).bind(github_project).bind("a".repeat(40)).bind("b".repeat(40))
        .execute(&pool).await?;
    assert!(matches!(
        detail(
            State(state.clone()),
            reader,
            Path((org, github_project, format!("revision:{selected}")))
        )
        .await,
        Err(AppError::Forbidden)
    ));
    cache::set_reach(reader.user_id, 42, crate::github::repositories::Reach::Read);
    assert!(matches!(
        require_change(
            &state,
            reader.user_id,
            org,
            github_project,
            &ChangeId::Revision(selected)
        )
        .await,
        Ok(Permissions {
            read: true,
            github: true,
            write: false,
            merge: false,
            ..
        })
    ));

    let changes = list(
        State(state.clone()),
        administrator,
        Path((org, project)),
        recorded(),
    )
    .await?
    .0;
    assert_eq!(changes["changes"].as_array().unwrap().len(), 1);
    assert_eq!(changes["changes"][0]["provider"], "github");
    assert!(matches!(
        detail(
            State(state.clone()),
            administrator,
            Path((org, project, format!("revision:{ours}")))
        )
        .await,
        Err(AppError::Forbidden)
    ));
    assert!(matches!(
        submissions::submit(
            State(state.clone()),
            reader,
            Path((org, project)),
            Json(submissions::Input {
                operation_id: Uuid::new_v4(),
                thread_id: Uuid::new_v4(),
                repository_id: None,
                head_sha: "invalid".into(),
                title: None,
                description: None,
            })
        )
        .await,
        Err(AppError::Forbidden)
    ));
    assert!(matches!(
        submissions::submit(
            State(state.clone()),
            writer,
            Path((org, project)),
            Json(submissions::Input {
                operation_id: Uuid::new_v4(),
                thread_id: Uuid::new_v4(),
                repository_id: None,
                head_sha: "invalid".into(),
                title: None,
                description: None,
            })
        )
        .await,
        Err(AppError::Invalid(_))
    ));

    let thread = Uuid::new_v4();
    let submission = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO resources(id,org_id,project_id,kind,creator_id) VALUES($1,$2,$3,'thread',$4)",
    )
    .bind(thread)
    .bind(org)
    .bind(project)
    .bind(owner)
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO thread_source_bindings(thread_id,project_id,repositories) VALUES($1,$2,$3)")
        .bind(thread).bind(project)
        .bind(json!([{"provider":"our_git","repositoryId":repository,"fullName":"fixture/permissions","defaultBranch":"main","remote":"https://forge.example/fixture/permissions.git"}]))
        .execute(&pool).await?;
    let head = "c".repeat(40);
    sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
        .bind(submission).bind(project).bind(thread).bind(repository)
        .bind("a".repeat(40)).bind(&head).bind("b".repeat(40)).bind(writer.user_id).execute(&pool).await?;

    for (user, can_review, can_approve) in [
        (reader, false, false),
        (writer, true, false),
        (merger, true, true),
    ] {
        let rows = list(State(state.clone()), user, Path((org, project)), recorded())
            .await?
            .0;
        let pending = rows["changes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["state"] == "pending")
            .unwrap();
        assert_eq!(pending["canReview"], can_review);
        assert_eq!(pending["canApprove"], can_approve);
        assert_eq!(
            pending["canReject"], can_review,
            "rejecting takes Write Git"
        );
    }
    assert!(matches!(
        reject(
            State(state.clone()),
            reader,
            Path((org, project, format!("submission:{submission}"))),
            Json(rejection::RejectInput {
                operation_id: Uuid::new_v4(),
                head_sha: head.clone(),
            })
        )
        .await,
        Err(AppError::Forbidden)
    ));
    for user in [reader, writer, administrator] {
        assert!(matches!(
            submissions::approve(
                State(state.clone()),
                user,
                Path((org, project, submission)),
                Json(submissions::Approval {
                    head_sha: head.clone()
                })
            )
            .await,
            Err(AppError::Forbidden)
        ));
    }
    let _ = submissions::approve(
        State(state.clone()),
        merger,
        Path((org, project, submission)),
        Json(submissions::Approval {
            head_sha: head.clone(),
        }),
    )
    .await?;
    let approved: String = sqlx::query_scalar("SELECT state FROM source_submissions WHERE id=$1")
        .bind(submission)
        .fetch_one(&pool)
        .await?;
    assert_eq!(approved, "approved");

    // Managing a project's repositories takes Merge Git on the project, not organization
    // administration; exporting and enrolling stay with administrators.
    for user in [reader, writer] {
        assert_eq!(
            project_repositories_refused(&state, org, project, user).await,
            [true; 5]
        );
    }
    assert_eq!(
        project_repositories_refused(&state, org, project, merger).await,
        [false; 5]
    );
    assert_eq!(
        project_repositories_refused(&state, org, project, admin).await,
        [false; 5]
    );
    assert_eq!(
        administration_refused(&state, org, project, merger).await?,
        [true; 2]
    );
    assert_eq!(
        administration_refused(&state, org, project, admin).await?,
        [false; 2]
    );
    // Connecting an installation repository: an unclaimed one, or one this project owns,
    // takes Merge Git here; one another project owns takes Merge Git there too.
    let other = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Other project','other-project')",
    )
    .bind(other)
    .bind(org)
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(other).bind(org).bind(owner).execute(&pool).await?;
    let owned = Uuid::new_v4();
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','our-git','token',$2,'organization',$3,$4,'Our Git',$2,$2,$5,'active')")
        .bind(owned).bind(format!("source-{owned}")).bind(org).bind(owner)
        .bind(json!({"remote":"https://forge.example/fixture/owned.git"})).execute(&pool).await?;
    sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'fixture/owned','main',true)")
        .bind(owned).bind(other).execute(&pool).await?;
    let scoped = member(&pool, org, &["read"]).await?;
    let project_merge = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Project merge',ARRAY['git_read','git_write','git_merge'])")
        .bind(project_merge).bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'allow')")
        .bind(Uuid::new_v4()).bind(org).bind(project).bind(scoped.user_id).bind(project_merge).execute(&pool).await?;
    assert!(!installation_refused(&state, org, project, scoped, "fixture/unclaimed").await?);
    assert!(!installation_refused(&state, org, project, scoped, "fixture/permissions").await?);
    assert!(installation_refused(&state, org, project, scoped, "fixture/owned").await?);
    assert!(!installation_refused(&state, org, project, merger, "fixture/owned").await?);
    assert!(installation_refused(&state, org, project, writer, "fixture/unclaimed").await?);
    // A repository whose access project is archived, as the Foundry project move left
    // them: an Admin adds it, and a member without Merge Git there is told which project
    // and who can grant it, not the generic refusal.
    let archived = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug,archived_at) VALUES($1,$2,'Old access','old-access',now())")
        .bind(archived).bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(archived).bind(org).bind(owner).execute(&pool).await?;
    let moved = Uuid::new_v4();
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','our-git','token',$2,'organization',$3,$4,'Our Git',$2,$2,$5,'active')")
        .bind(moved).bind(format!("source-{moved}")).bind(org).bind(owner)
        .bind(json!({"remote":"https://forge.example/fixture/moved.git"})).execute(&pool).await?;
    sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected,access_project_id) VALUES($1,$2,'fixture/moved','main',true,$3)")
        .bind(moved).bind(other).bind(archived).execute(&pool).await?;
    assert!(!installation_refused(&state, org, project, admin, "fixture/moved").await?);
    assert!(!installation_refused(&state, org, project, merger, "fixture/moved").await?);
    let enrollment = serde_json::from_value(
        json!({"operationId": Uuid::new_v4(), "fullName": "fixture/moved", "baseBranch": "main"}),
    )?;
    let refusal = our_git::enroll_installation(
        State(state.clone()),
        scoped,
        Path((org, project)),
        Json(enrollment),
    )
    .await
    .err()
    .map(|error| error.answer());
    assert_eq!(
        refusal.map(|(status, body)| (status.as_u16(), body["error"].clone())),
        Some((
            403,
            json!(
                "fixture/moved is also in the archived project Old access. To add it here, you need Merge Git there too. An admin of this instance can give it in Settings > Access."
            )
        ))
    );
    // Sandbox access stores the new repository's credential as the member who created it:
    // Merge Git on the repository's project is enough; any other organization credential
    // stays with administrators.
    let _environment = crate::integrations::conversations::fake_harness::Environment::keys(&[
        "STUDIO_SANDBOX_ACCESS_TENANT",
    ]);
    // SAFETY: database tests run one at a time (`--test-threads=1`); the guard restores it.
    unsafe { std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "fixture") };
    let credential = system_provider_library::connection_name(&repository.simple().to_string());
    crate::providers::authorize_credential(&pool, merger.user_id, &credential).await?;
    assert!(
        crate::providers::authorize_credential(&pool, writer.user_id, &credential)
            .await
            .is_err()
    );
    let model_key = Uuid::new_v4();
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','anthropic','api_key',$2,'organization',$3,$4,'Model key',$2,$2,'{}','active')")
        .bind(model_key).bind(format!("model-{model_key}")).bind(org).bind(owner).execute(&pool).await?;
    let model_credential =
        system_provider_library::connection_name(&model_key.simple().to_string());
    assert!(
        crate::providers::authorize_credential(&pool, merger.user_id, &model_credential)
            .await
            .is_err()
    );
    crate::providers::authorize_credential(&pool, administrator.user_id, &model_credential).await?;

    // An explicit project denial overrides inherited Git permission and organization administration.
    let deny_role = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Deny merging',ARRAY['git_merge'])")
        .bind(deny_role).bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'deny')")
        .bind(Uuid::new_v4()).bind(org).bind(project).bind(merger.user_id).bind(deny_role).execute(&pool).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$2,'user',$3,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Admin'")
        .bind(Uuid::new_v4()).bind(org).bind(merger.user_id).execute(&pool).await?;
    assert!(matches!(
        submissions::approve(
            State(state.clone()),
            merger,
            Path((org, project, submission)),
            Json(submissions::Approval { head_sha: head })
        )
        .await,
        Err(AppError::Forbidden)
    ));
    // A project-level denial of Merge Git also ends repository management, though the
    // member is an Admin of the organization.
    assert_eq!(
        project_repositories_refused(&state, org, project, merger).await,
        [true; 5]
    );
    sqlx::query("UPDATE memberships SET active=false WHERE org_id=$1 AND user_id=$2")
        .bind(org)
        .bind(reader.user_id)
        .execute(&pool)
        .await?;
    assert!(matches!(
        list(State(state), reader, Path((org, project)), recorded()).await,
        Err(AppError::Forbidden)
    ));
    Ok(())
}
