use super::*;
use crate::source::readiness::OWN_GITHUB_LINK;
use crate::system_mcp::events::tests::{member, state_for};
use crate::system_mcp::tests::call_as;
use crate::system_mcp::tools;
use sqlx::PgPool;
use uuid::Uuid;

/// One tool call through `grant`'s agent connection: its result.
async fn call(
    state: &AppState,
    grant: &Grant,
    tool: &str,
    arguments: Value,
) -> anyhow::Result<Value> {
    let guard = crate::agent_access::operation_guard(state, grant.id).await?;
    let response = call_as(state.clone(), grant.clone(), Some(guard), tool, arguments).await?;
    Ok(response["result"].clone())
}

async fn root(state: &AppState, grant: &Grant) -> anyhow::Result<Value> {
    let result = call(state, grant, "read", json!({"path": "/"})).await?;
    assert_eq!(result["isError"], false, "{result}");
    Ok(result)
}

fn text(root: &Value) -> &str {
    root["content"][0]["text"].as_str().unwrap_or_default()
}

/// `read /`'s access section, from its heading up to the next section.
fn section(root: &Value) -> String {
    let text = text(root);
    let start = text.find(HEADING).expect(text);
    let rest = &text[start..];
    let end = rest[2..].find("\n## ").map_or(rest.len(), |at| at + 2);
    format!("{}\n", rest[..end].trim_end_matches('\n'))
}

/// What `read /` writes after its index.
fn after_index(root: &Value) -> &str {
    let text = text(root);
    [true, false]
        .into_iter()
        .find_map(|managed| text.strip_prefix(tools::index(managed)))
        .expect("read / starts with the index")
}

/// The admin-only entries, the admins and `ask` stay data: `read /`'s text says none of them.
fn says_no_admin_only(root: &Value) {
    let after = after_index(root);
    for entry in &ADMIN_ONLY {
        assert!(!after.contains(entry.what), "{after}");
    }
    assert!(!after.contains("Admins of this instance"), "{after}");
    assert!(!after.contains("Offer to ask one of them"), "{after}");
}

/// Replaces `user`'s grants in `org` with the tier named `role`, given as `source`
/// (`role` when set in Studio, `tenant_identity` when the hosted account site sets it).
async fn hold(
    pool: &PgPool,
    org: Uuid,
    user: Uuid,
    role: &str,
    source: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "DELETE FROM authz_grants WHERE org_id=$1 AND subject_type='user' AND subject_id=$2",
    )
    .bind(org)
    .bind(user)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO authz_grants
           (id,org_id,resource_id,subject_type,subject_id,role_id,effect,source)
         SELECT $1,$2,$2,'user',$3,id,'allow',$5 FROM authz_roles
         WHERE org_id=$2 AND name=$4 AND tier IS NOT NULL",
    )
    .bind(Uuid::new_v4())
    .bind(org)
    .bind(user)
    .bind(role)
    .bind(source)
    .execute(pool)
    .await?;
    Ok(())
}

/// Adds to `user`'s grants a custom role holding exactly `actions` across `org`.
async fn also_hold(pool: &PgPool, org: Uuid, user: Uuid, actions: &[&str]) -> anyhow::Result<()> {
    let role = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,$3,$4)")
        .bind(role)
        .bind(org)
        .bind(format!("Fixture {}", actions.join(" ")))
        .bind(actions)
        .execute(pool)
        .await?;
    sqlx::query(
        "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect)
         VALUES($1,$2,$2,'user',$3,$4,'allow')",
    )
    .bind(Uuid::new_v4())
    .bind(org)
    .bind(user)
    .bind(role)
    .execute(pool)
    .await?;
    Ok(())
}

/// Another member of `grant`'s organization holding the Admin role: their id.
async fn admin(pool: &PgPool, grant: &Grant, name: &str) -> anyhow::Result<Uuid> {
    let user = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
        .bind(user)
        .bind(name)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(grant.org_id)
        .bind(user)
        .execute(pool)
        .await?;
    hold(pool, grant.org_id, user, "Admin", "role").await?;
    Ok(user)
}

/// Gives `user` the tier named `role` on `grant`'s project itself, as a project grant.
async fn hold_on_project(
    pool: &PgPool,
    grant: &Grant,
    user: Uuid,
    role: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO authz_grants
           (id,org_id,resource_id,subject_type,subject_id,role_id,effect,source)
         SELECT $1,$2,$3,'user',$4,id,'allow','role' FROM authz_roles
         WHERE org_id=$2 AND name=$5 AND tier IS NOT NULL",
    )
    .bind(Uuid::new_v4())
    .bind(grant.org_id)
    .bind(grant.project_id)
    .bind(user)
    .bind(role)
    .execute(pool)
    .await?;
    Ok(())
}

/// `grant`'s project on GitHub: installation 1 and `acme/app`, chosen by `binder`.
async fn on_github(pool: &PgPool, grant: &Grant, binder: Uuid) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO github_installations(org_id,installation_id,account_login,account_type)
         VALUES($1,1,'acme','Organization')",
    )
    .bind(grant.org_id)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO project_repositories
           (project_id,org_id,installation_id,repository_id,full_name,default_branch,added_by)
         VALUES($1,$2,1,9,'acme/app','main',$3)",
    )
    .bind(grant.project_id)
    .bind(grant.org_id)
    .bind(binder)
    .execute(pool)
    .await?;
    Ok(())
}

/// `grant`'s project on Our Git, Supabuild's own Git server.
async fn on_our_git(pool: &PgPool, grant: &Grant) -> anyhow::Result<()> {
    let connection = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO provider_connections
           (id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state)
         VALUES($1,'test','our-git','token','our-git','organization',$2,
           'our-git','our-git','our-git','active')",
    )
    .bind(connection)
    .bind(grant.org_id)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected)
         VALUES($1,$2,'team/app','main',true)",
    )
    .bind(connection)
    .bind(grant.project_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Links `user`'s own GitHub account, as Settings > Source does.
async fn link_github(pool: &PgPool, user: Uuid, login: &str) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO member_github_accounts(user_id,github_user_id,login,reach)
         VALUES($1,(SELECT count(*)+1 FROM member_github_accounts),$2,'{}')",
    )
    .bind(user)
    .bind(login)
    .execute(pool)
    .await?;
    Ok(())
}

/// An agent connection for `user` in `grant`'s project.
async fn connect(pool: &PgPool, grant: &Grant, user: Uuid) -> anyhow::Result<Grant> {
    let connected = Grant {
        actor_id: user,
        id: Uuid::new_v4(),
        ..grant.clone()
    };
    sqlx::query(
        "INSERT INTO agent_connections
           (id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at)
         VALUES($1,$2,$3,$4,'other','Admin',$5,now()+interval '1 hour')",
    )
    .bind(connected.id)
    .bind(user)
    .bind(connected.org_id)
    .bind(connected.project_id)
    .bind(Uuid::new_v4().to_string())
    .execute(pool)
    .await?;
    Ok(connected)
}

/// The `what` of each `blocked` entry, in order.
fn blocked(root: &Value) -> Vec<String> {
    root["structuredContent"]["access"]["blocked"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| entry["what"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// The admin-only entries a Contributor gets: GitHub's only on a GitHub project, connecting
/// the App only while it is not connected, and the invitation only where the installation
/// has an identity service.
fn admin_only(github: bool, connected: bool, invitations: bool) -> Vec<String> {
    ADMIN_ONLY
        .iter()
        .filter(|entry| github || !entry.github)
        .filter(|entry| !connected || !entry.connects_app)
        .filter(|entry| invitations || !entry.invite)
        // The tests' member is a Contributor, who chooses the project's repositories.
        .filter(|entry| entry.action != crate::system_mcp::source::SELECT_OPERATION)
        .map(|entry| entry.what.to_owned())
        .collect()
}

/// Runs `test` again where the installation has an identity service, so it holds
/// invitations; true here once that passed.
async fn with_invitations(test: &str) -> anyhow::Result<bool> {
    crate::system_mcp::tests::mailing_identity_child(&format!("system_mcp::access::tests::{test}"))
        .await
}

/// What a Contributor on a GitHub project with a connected App cannot do here (choosing
/// the project's repositories is theirs: it takes Merge Git on the project), each with the
/// operation an admin of this instance runs for it.
fn contributor_entries() -> Vec<Value> {
    [
        (
            "Only an admin of this instance can invite people.",
            "invitations.create",
        ),
        (
            "Only an admin of this instance can create a project.",
            "projects.create",
        ),
    ]
    .into_iter()
    .map(|(what, action)| {
        json!({"what": what, "adminOnly": true, "next": {
            "actor": "organization_admin", "action": action,
            "toolAvailable": false, "readAfter": "/",
        }})
    })
    .collect()
}

/// A member's own link step, as `read source` gives it.
fn link_entry() -> Value {
    json!({"what": NOT_LINKED, "next": {
        "actor": "member", "action": "link_own_github_identity",
        "tool": "update", "path": "github/account", "toolAvailable": true,
        "browserAction": "redirectUrl",
        "page": "#settings/personal-source", "readAfter": "source",
    }})
}

/// The teammate message that asks one of `admins`.
fn ask(admins: &[Uuid]) -> Value {
    json!({
        "actor": "agent", "tool": "message", "path": "teammates/<memberId>?key=<key>",
        "to": admins, "toolAvailable": true, "readAfter": "/",
    })
}

const HEADING: &str = "## Access";

/// Jay, a Contributor, and Jeremiah, an Admin, on a GitHub project with a connected App.
async fn contributor(
    pool: &PgPool,
    state: &AppState,
    source: &str,
) -> anyhow::Result<(Grant, Uuid)> {
    let jay = member(state, "Jay").await?;
    let jeremiah = admin(pool, &jay, "Jeremiah Harvey").await?;
    hold(pool, jay.org_id, jeremiah, "Admin", source).await?;
    hold(pool, jay.org_id, jay.actor_id, "Contributor", source).await?;
    on_github(pool, &jay, jeremiah).await?;
    Ok((jay, jeremiah))
}

/// Staging, 19 Nov 2026: an assistant acting for a new Contributor could not say their role,
/// name an admin, or say what to do about merging a pull request or linking GitHub. `read /`
/// carries it as data: the person's own step, and for what only an admin does, that an admin
/// does it and the teammate message that asks one. Its text shows the person's own step only.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_root_access_for_a_self_hosted_contributor() -> anyhow::Result<()> {
    if with_invitations("postgres_root_access_for_a_self_hosted_contributor").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("mcp_root_access", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let (jay, jeremiah) = contributor(&pool, &state, "role").await?;

        let read = root(&state, &jay).await?;
        let mut entries = vec![link_entry()];
        entries.extend(contributor_entries());
        let expected = json!({
            "you": {
                "memberId": jay.actor_id, "name": "Jay", "role": "Contributor",
                "githubMemberAuthorized": false, "mustConnectGitHub": true,
            },
            "admins": [{"memberId": jeremiah, "name": "Jeremiah Harvey"}],
            "ask": ask(&[jeremiah]),
            "blocked": entries,
        });
        assert_eq!(read["structuredContent"]["access"], expected);
        assert!(
            read["structuredContent"]["untrusted"]
                .as_array()
                .unwrap()
                .contains(&json!("access"))
        );
        assert_eq!(
            section(&read),
            format!("{HEADING}\n\n- {OWN_GITHUB_LINK}\n")
        );
        says_no_admin_only(&read);

        // The repository is selected, but Jay has no linked GitHub account.
        // A project Contributor cannot approve without repository write access.
        let (head, base) = ("a".repeat(40), "b".repeat(40));
        let approval = format!("changes/github:9:7/approval?key=approve-1&head={head}&base={base}");
        let refused = call(&state, &jay, "update", json!({"path": approval})).await?;
        let error = &refused["structuredContent"]["error"];
        assert_eq!(error["code"], "forbidden", "{refused}");
        assert!(error.get("handoff").is_none());
        assert!(
            error["recovery"]
                .as_str()
                .unwrap()
                .contains("write access to the repository on GitHub")
        );

        link_github(&pool, jay.actor_id, "jay").await?;
        let linked = root(&state, &jay).await?;
        let mut expected = expected;
        expected["you"]["githubMemberAuthorized"] = Value::Null;
        expected["you"]["mustConnectGitHub"] = json!(false);
        expected["blocked"] = json!(contributor_entries());
        assert_eq!(linked["structuredContent"]["access"], expected);
        assert!(!text(&linked).contains(HEADING), "{}", text(&linked));
        says_no_admin_only(&linked);
        Ok(())
    })
    .await
}

/// An admin of this instance whose own GitHub link is missing while their install code
/// waits: `access` has no step of theirs for it, so `read /` shows the setup section with
/// `read source`'s `nextStep` to wait.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_root_shows_a_waiting_install_in_setup() -> anyhow::Result<()> {
    if with_invitations("postgres_root_shows_a_waiting_install_in_setup").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("mcp_root_access_waiting_install", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let (jay, jeremiah) = contributor(&pool, &state, "role").await?;
        let admin = connect(&pool, &jay, jeremiah).await?;
        crate::github::device::set_progress_for_test(
            &pool,
            admin.org_id,
            jeremiah,
            Some(crate::github::device::Progress::Waiting),
        )
        .await?;

        let read = root(&state, &admin).await?;
        let source = &read["structuredContent"]["source"];
        assert_eq!(source["mustConnectGitHub"], true, "{read}");
        assert_eq!(source["githubDeviceCode"], "waiting", "{read}");
        assert_eq!(
            read["structuredContent"]["access"]["blocked"],
            json!([]),
            "{read}"
        );
        let next = source["nextStep"].as_str().expect("nextStep");
        assert!(next.contains("device approval is still pending"), "{next}");
        assert!(
            text(&read).contains(&format!("\n\n## Connections for coding work\n\n{next}")),
            "{}",
            text(&read)
        );
        assert!(!text(&read).contains(HEADING), "{}", text(&read));
        Ok(())
    })
    .await
}

/// On a hosted instance the account site sets the member's highest role. What an admin of
/// this instance does, and the text, are the same as self-hosted.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_root_access_for_a_hosted_contributor() -> anyhow::Result<()> {
    if with_invitations("postgres_root_access_for_a_hosted_contributor").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("mcp_root_access_hosted", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let (jay, jeremiah) = contributor(&pool, &state, "tenant_identity").await?;

        let read = root(&state, &jay).await?;
        let access = &read["structuredContent"]["access"];
        assert_eq!(access["ask"], ask(&[jeremiah]));
        let mut entries = vec![link_entry()];
        entries.extend(contributor_entries());
        assert_eq!(access["blocked"], json!(entries));
        assert_eq!(
            section(&read),
            format!("{HEADING}\n\n- {OWN_GITHUB_LINK}\n")
        );
        says_no_admin_only(&read);
        Ok(())
    })
    .await
}

/// With no other admin of this instance there is nobody to ask: no `ask`. Nothing is the
/// person's own step, so there is no section.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_root_access_with_no_other_admin() -> anyhow::Result<()> {
    if with_invitations("postgres_root_access_with_no_other_admin").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("mcp_root_access_alone", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let jay = member(&state, "Jay").await?;
        hold(&pool, jay.org_id, jay.actor_id, "Contributor", "role").await?;
        on_github(&pool, &jay, jay.actor_id).await?;
        link_github(&pool, jay.actor_id, "jay").await?;

        let read = root(&state, &jay).await?;
        let access = &read["structuredContent"]["access"];
        assert_eq!(access["admins"], json!([]));
        assert!(access.get("ask").is_none(), "{access}");
        assert_eq!(access["blocked"], json!(contributor_entries()));
        assert!(!text(&read).contains(HEADING), "{}", text(&read));
        says_no_admin_only(&read);
        Ok(())
    })
    .await
}

/// An admin of this instance whose own GitHub account is not linked: the link is the one
/// thing next, as `read source` gives it for an admin, and there is nobody to ask.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_root_access_for_an_admin_not_linked() -> anyhow::Result<()> {
    if with_invitations("postgres_root_access_for_an_admin_not_linked").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("mcp_root_access_admin", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let (jay, jeremiah) = contributor(&pool, &state, "role").await?;
        let admin = connect(&pool, &jay, jeremiah).await?;

        let read = root(&state, &admin).await?;
        let expected = json!({
            "you": {
                "memberId": jeremiah, "name": "Jeremiah Harvey", "role": "Admin",
                "githubMemberAuthorized": false, "mustConnectGitHub": true,
            },
            "admins": [],
            "blocked": [{"what": NOT_LINKED, "next": {
                "actor": "organization_admin", "tool": "update", "path": "github/installations",
                "browserAction": "installUrl_if_needed_then_userCode_with_verificationUri_if_returned_otherwise_redirectUrl",
                "readAfter": "source/repositories",
            }}],
        });
        assert_eq!(read["structuredContent"]["access"], expected);
        assert_eq!(
            section(&read),
            format!("{HEADING}\n\n- {NOT_LINKED} Next: update github/installations.\n")
        );

        link_github(&pool, jeremiah, "jeremiah").await?;
        let free = root(&state, &admin).await?;
        // `access` is on every `read /`: with nothing blocked, `blocked` is empty.
        assert_eq!(free["structuredContent"]["access"]["blocked"], json!([]), "{free}");
        assert!(!text(&free).contains(HEADING), "{}", text(&free));
        Ok(())
    })
    .await
}

/// Two admins of this instance, and the project is private: an admin who cannot read it is
/// named, but a teammate message cannot reach them, so `ask` leaves them out. When it
/// reaches no admin there is no `ask`. Either way the text says none of it. Admins a message
/// reaches are named first, so with more admins than `admins` names, the reachable one is
/// named and askable, and the admins left out are ones it cannot reach.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_ask_names_only_admins_a_message_reaches() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_root_access_private", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let (jay, jeremiah) = contributor(&pool, &state, "role").await?;
        link_github(&pool, jay.actor_id, "jay").await?;
        let ada = admin(&pool, &jay, "Ada Lovelace").await?;
        sqlx::query("UPDATE resources SET private=true WHERE id=$1")
            .bind(jay.project_id)
            .execute(&pool)
            .await?;
        hold_on_project(&pool, &jay, jay.actor_id, "Contributor").await?;
        hold_on_project(&pool, &jay, jeremiah, "Contributor").await?;
        let by_name = json!([
            {"memberId": ada, "name": "Ada Lovelace"},
            {"memberId": jeremiah, "name": "Jeremiah Harvey"},
        ]);
        let reachable_first = json!([
            {"memberId": jeremiah, "name": "Jeremiah Harvey"},
            {"memberId": ada, "name": "Ada Lovelace"},
        ]);

        let read = root(&state, &jay).await?;
        let access = &read["structuredContent"]["access"];
        assert_eq!(access["admins"], reachable_first);
        assert_eq!(access["ask"], ask(&[jeremiah]));
        says_no_admin_only(&read);

        sqlx::query(
            "DELETE FROM authz_grants WHERE org_id=$1 AND resource_id=$2 AND subject_id=$3",
        )
        .bind(jay.org_id)
        .bind(jay.project_id)
        .bind(jeremiah)
        .execute(&pool)
        .await?;
        let unreached = root(&state, &jay).await?;
        let access = &unreached["structuredContent"]["access"];
        assert_eq!(access["admins"], by_name);
        assert!(access.get("ask").is_none(), "{access}");
        says_no_admin_only(&unreached);
        assert_eq!(blocked(&unreached), admin_only(true, true, false));

        hold_on_project(&pool, &jay, jeremiah, "Contributor").await?;
        let mut shown = vec![json!(jeremiah)];
        for n in 0..9 {
            shown.push(json!(admin(&pool, &jay, &format!("Aa {n}")).await?));
        }
        let many = root(&state, &jay).await?;
        let access = &many["structuredContent"]["access"];
        let named: Vec<Value> = access["admins"]
            .as_array()
            .expect("admins")
            .iter()
            .map(|admin| admin["memberId"].clone())
            .collect();
        assert_eq!(named, shown, "{access}");
        assert_eq!(access["ask"], ask(&[jeremiah]), "{access}");
        Ok(())
    })
    .await
}

/// The link entry is the reader's own step: a member's own link or an admin's own install
/// step. While the GitHub App is not configured, `githubNextStep` belongs to the operator or
/// to an installation admin, and `access` lists no link entry.
#[test]
fn the_link_entry_is_only_the_readers_own_step() {
    for admin in [false, true] {
        let mut source = json!({
            "provider": "github", "appConfigured": true, "githubConnected": true,
            "githubMemberAuthorized": false, "mustConnectGitHub": true,
        });
        crate::source::readiness::for_member(&mut source, admin);
        let own = super::link_entry(&source, admin).expect("the reader's own step");
        assert_eq!(own["what"], NOT_LINKED);
        assert_eq!(own["next"], source["githubNextStep"]);
        source["appConfigured"] = json!(false);
        for (management, actor) in [
            ("browser_check", "installation_admin"),
            ("operator", "operator"),
        ] {
            source["githubAppManagement"] = json!(management);
            crate::source::readiness::for_member(&mut source, admin);
            assert_eq!(source["githubNextStep"]["actor"], actor, "{admin}");
            assert_eq!(
                super::link_entry(&source, admin),
                None,
                "{admin}: {management}"
            );
        }
    }
}

/// A page step is its `what` and its page: no sentence about GitHub settings is added. The
/// member's own link is the ask alone, which states the fact and names the call.
#[test]
fn a_page_step_is_its_page() {
    let access = json!({
        "you": {"name": "Jay", "role": "Admin"},
        "admins": [],
        "blocked": [link_entry(), {"what": "The GitHub App is not configured.", "next": {
            "actor": "installation_admin", "action": "check_own_app_support_in_browser",
            "page": "#settings/instance-source", "toolAvailable": false, "readAfter": "source",
        }}],
    });
    let mut result =
        json!({"content": [{"type": "text", "text": "Index"}], "structuredContent": {}});
    crate::system_mcp::tools::with_access(&mut result, &access, "https://studio.test");
    assert_eq!(
        text(&result),
        format!(
            "Index\n\n{HEADING}\n\n\
             - {OWN_GITHUB_LINK}\n\
             - The GitHub App is not configured. https://studio.test/#settings/instance-source\n"
        )
    );
}

/// A step that names no page or call, such as an admin's existing connect link, gives its
/// instruction, so the line still says what to do.
#[test]
fn a_step_without_page_or_call_gives_its_instruction() {
    let access = json!({
        "you": {"name": "Jay", "role": "Admin"},
        "admins": [],
        "blocked": [{"what": NOT_LINKED, "instruction": "Send the existing redirectUrl again.",
            "next": {"actor": "organization_admin", "action": "open_existing_connect_link"}}],
    });
    let mut result =
        json!({"content": [{"type": "text", "text": "Index"}], "structuredContent": {}});
    crate::system_mcp::tools::with_access(&mut result, &access, "https://studio.test");
    assert_eq!(
        text(&result),
        format!(
            "Index\n\n{HEADING}\n\n\
             - {NOT_LINKED} Send the existing redirectUrl again.\n"
        )
    );
}

/// Admin-only entries, the admins and `ask` are data alone: with nothing of the person's own
/// there is no section, and with something there it holds only that.
#[test]
fn admin_only_entries_are_data_only() {
    let admin_only = json!({"what": "Only an admin of this instance can create a project.",
        "adminOnly": true, "next": {"actor": "organization_admin", "action": "projects.create"}});
    let mut access = json!({
        "you": {"name": "Jay", "role": "Contributor"},
        "admins": [{"memberId": Uuid::nil(), "name": "Jeremiah Harvey"}],
        "ask": ask(&[Uuid::nil()]),
        "blocked": [admin_only.clone()],
    });
    let index = || json!({"content": [{"type": "text", "text": "Index"}], "structuredContent": {}});
    let mut result = index();
    crate::system_mcp::tools::with_access(&mut result, &access, "https://studio.test");
    assert_eq!(text(&result), "Index");
    assert_eq!(result["structuredContent"]["access"], access);

    access["blocked"] = json!([link_entry(), admin_only]);
    let mut result = index();
    crate::system_mcp::tools::with_access(&mut result, &access, "https://studio.test");
    assert_eq!(
        text(&result),
        format!("Index\n\n{HEADING}\n\n- {OWN_GITHUB_LINK}\n")
    );
    assert_eq!(result["structuredContent"]["access"], access);
}

/// Each admin-only `what` is its refusal's own words.
#[test]
fn each_entry_says_its_refusal_words() {
    let refused = |verb: tools::Verb, arguments: Value| {
        let tools::Resolved::Call(call) = tools::route(verb, &arguments).unwrap() else {
            panic!("{arguments} is a call");
        };
        let error = tools::settle(&call, Err(crate::error::AppError::Forbidden)).unwrap_err();
        error["error"]["recovery"].as_str().unwrap().to_owned()
    };
    let [invite, project, app, source] = &ADMIN_ONLY;
    assert!(super::super::server::ADMIN_INVITES.starts_with(invite.what));
    let created = refused(
        tools::Verb::Create,
        json!({"path": "source/project", "body": "Second"}),
    );
    assert!(created.starts_with(project.what), "{created}");
    assert!(tools::ONTOLOGY.contains(app.what));
    let chosen = refused(
        tools::Verb::Update,
        json!({"path": "source/repositories", "body": "acme/app"}),
    );
    assert!(chosen.starts_with(source.what), "{chosen}");
}

/// A Contributor on a GitHub project whose App is not connected yet: connecting it is listed
/// among what only an admin can do. Once it is connected the entry is gone, as the Contributor
/// test above shows. With no repository chosen yet the member's own link is still listed:
/// `read source` asks for it too.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_root_lists_connecting_the_app_while_it_is_not_connected() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_root_access_app", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let jay = member(&state, "Jay").await?;
        admin(&pool, &jay, "Jeremiah Harvey").await?;
        hold(&pool, jay.org_id, jay.actor_id, "Contributor", "role").await?;

        let read = root(&state, &jay).await?;
        let source = &read["structuredContent"]["source"];
        assert_eq!(source["githubConnected"], false, "{source}");
        assert_eq!(source["mustConnectGitHub"], true, "{source}");
        let mut expected = vec![NOT_LINKED.to_owned()];
        expected.extend(admin_only(true, false, false));
        assert_eq!(blocked(&read), expected);
        Ok(())
    })
    .await
}

/// A project on Our Git has no GitHub link or pull request to speak of, and an installation
/// without an identity service holds no invitations, so inviting is nobody's gap there. With
/// no step of the person's own there is no section.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_root_says_nothing_about_github_for_our_git() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_root_access_our_git", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let jay = member(&state, "Jay").await?;
        admin(&pool, &jay, "Jeremiah Harvey").await?;
        hold(&pool, jay.org_id, jay.actor_id, "Contributor", "role").await?;
        on_our_git(&pool, &jay).await?;

        let read = root(&state, &jay).await?;
        assert_eq!(blocked(&read), admin_only(false, false, false));
        let you = &read["structuredContent"]["access"]["you"];
        assert!(you.get("githubMemberAuthorized").is_none(), "{you}");
        assert!(!text(&read).contains(HEADING), "{}", text(&read));
        says_no_admin_only(&read);
        Ok(())
    })
    .await
}

/// `read source` gives an Our Git repository the address a member clones and pushes it from.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_read_source_gives_our_git_clone_url() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_source_clone_url", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let jay = member(&state, "Jay").await?;
        on_our_git(&pool, &jay).await?;
        let read = call(&state, &jay, "read", json!({"path": "source"})).await?;
        assert_eq!(read["isError"], false, "{read}");
        let repository = &read["structuredContent"]["repositories"][0];
        assert_eq!(repository["fullName"], "team/app", "{read}");
        let expected = format!("{}/git/team/app.git", state.config.origin());
        assert_eq!(repository["cloneUrl"], expected.as_str(), "{read}");
        assert!(repository["repositoryId"].is_string(), "{read}");
        Ok(())
    })
    .await
}

/// Each admin-only entry comes from the check its refusal runs: without it the action is
/// refused (`forbidden`) and the entry is listed; with it the entry is gone and the action
/// gets past that check. `manage_org` across the organization allows every action, so it
/// also satisfies the invitation's check (`people::can_invite`: `manage_org` and
/// `manage_access`); `manage_access` alone satisfies neither. The project is on GitHub with
/// no App connected yet, so connecting it is one of the entries.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_each_entry_follows_its_refusal_check() -> anyhow::Result<()> {
    if with_invitations("postgres_each_entry_follows_its_refusal_check").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("mcp_root_access_checks", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let jay = member(&state, "Jay").await?;
        admin(&pool, &jay, "Jeremiah Harvey").await?;
        hold(&pool, jay.org_id, jay.actor_id, "Contributor", "role").await?;

        let calls = [
            (
                "create",
                json!({"path": "invitations?email=sam@example.com", "body": "Sam"}),
            ),
            (
                "create",
                json!({"path": "source/project", "body": "Second"}),
            ),
            ("update", json!({"path": "github/installations"})),
        ];
        // Choosing repositories follows project Merge Git instead: the source tests cover it.
        let actions: Vec<_> = ADMIN_ONLY
            .iter()
            .filter(|entry| entry.action != crate::system_mcp::source::SELECT_OPERATION)
            .map(|entry| entry.what)
            .zip(calls)
            .collect();
        // Refused for the permission: `forbidden` without an invitation handoff, which says
        // what the installation itself cannot do.
        let refused = |result: &Value| {
            let error = &result["structuredContent"]["error"];
            error["code"] == "forbidden" && error.get("handoff").is_none()
        };

        for granted in [&[][..], &["manage_access"][..], &["manage_org"][..]] {
            if !granted.is_empty() {
                also_hold(&pool, jay.org_id, jay.actor_id, granted).await?;
            }
            let listed = blocked(&root(&state, &jay).await?);
            // Approval depends on the repository. An unselected repository stays hidden even for admins.
            let (head, base) = ("a".repeat(40), "b".repeat(40));
            let approval =
                format!("changes/github:9:7/approval?key=approve-1&head={head}&base={base}");
            let missing = call(&state, &jay, "update", json!({"path":approval})).await?;
            assert_eq!(
                missing["structuredContent"]["error"]["code"], "not_found",
                "{missing}"
            );
            for (what, (tool, arguments)) in &actions {
                let result = call(&state, &jay, tool, arguments.clone()).await?;
                let allowed = granted == ["manage_org"];
                assert_eq!(
                    listed.iter().any(|entry| entry == what),
                    !allowed,
                    "{granted:?}: {what}"
                );
                assert_eq!(refused(&result), !allowed, "{granted:?}: {what}: {result}");
            }
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_read_root_agent_kit_and_per_connection_declination() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_agent_kit_decline", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let conn1 = member(&state, "jay").await?;

        // Create a second connection for the same member (e.g. second machine / client).
        let conn2_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at)
             VALUES($1,$2,$3,$4,'other','Second coding agent',$5,now()+interval '1 hour')",
        )
        .bind(conn2_id)
        .bind(conn1.actor_id)
        .bind(conn1.org_id)
        .bind(conn1.project_id)
        .bind(format!("hash-{conn2_id}"))
        .execute(&pool)
        .await?;
        let conn2 = Grant {
            id: conn2_id,
            client_id: "other".into(),
            ..conn1.clone()
        };

        // Create a web-only connection (chatgpt / openai) for the same member.
        let web_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at)
             VALUES($1,$2,$3,$4,'openai','ChatGPT web',$5,now()+interval '1 hour')",
        )
        .bind(web_id)
        .bind(conn1.actor_id)
        .bind(conn1.org_id)
        .bind(conn1.project_id)
        .bind(format!("hash-{web_id}"))
        .execute(&pool)
        .await?;
        let web_conn = Grant {
            id: web_id,
            client_id: "openai".into(),
            ..conn1.clone()
        };

        // 1. Fresh coding-agent connection receives agentKit { version, mcpUrl } and 2-line rule.
        let r1 = root(&state, &conn1).await?;
        let expected_kit = crate::agent_kit::kit(&state);
        assert_eq!(
            r1["structuredContent"]["agentKit"],
            json!({
                "version": expected_kit.version,
                "mcpUrl": expected_kit.instance.mcp_url,
            }),
            "{r1}"
        );
        assert!(text(&r1).contains("## Agent kit"), "{}", text(&r1));

        // 2. Web-only connection omits agentKit.
        let r_web = root(&state, &web_conn).await?;
        assert!(
            r_web["structuredContent"].get("agentKit").is_none(),
            "{r_web}"
        );
        assert!(!text(&r_web).contains("## Agent kit"), "{}", text(&r_web));

        // 3. Declining on conn1 persists agent_kit_declined_at and omits agentKit on subsequent read /.
        let decline = call(
            &state,
            &conn1,
            "update",
            json!({"path": "agent-kit/declination?key=decline-conn1"}),
        )
        .await?;
        assert_eq!(decline["isError"], false, "{decline}");
        assert_eq!(decline["structuredContent"]["declined"], true, "{decline}");

        let declined_at: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
            "SELECT agent_kit_declined_at FROM agent_connections WHERE id=$1",
        )
        .bind(conn1.id)
        .fetch_one(&pool)
        .await?;
        assert!(declined_at.is_some(), "agent_kit_declined_at must be set");

        let r1_after = root(&state, &conn1).await?;
        assert!(
            r1_after["structuredContent"].get("agentKit").is_none(),
            "{r1_after}"
        );
        assert!(
            !text(&r1_after).contains("## Agent kit"),
            "{}",
            text(&r1_after)
        );

        // 4. Second connection for the same member still receives agentKit.
        let r2 = root(&state, &conn2).await?;
        assert_eq!(
            r2["structuredContent"]["agentKit"],
            json!({
                "version": expected_kit.version,
                "mcpUrl": expected_kit.instance.mcp_url,
            }),
            "{r2}"
        );

        // 5. Second member's connection is isolated from conn1's declination.
        let other_member = member(&state, "sam").await?;
        let r_other = root(&state, &other_member).await?;
        assert_eq!(
            r_other["structuredContent"]["agentKit"],
            json!({
                "version": expected_kit.version,
                "mcpUrl": expected_kit.instance.mcp_url,
            }),
            "{r_other}"
        );
        let other_declined_at: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
            "SELECT agent_kit_declined_at FROM agent_connections WHERE id=$1",
        )
        .bind(other_member.id)
        .fetch_one(&pool)
        .await?;
        assert!(
            other_declined_at.is_none(),
            "declining conn1 must not touch another member's connection"
        );

        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_agent_kit_claude_host_classification_and_inactive_declination()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_agent_kit_hosts_inactive", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let conn1 = member(&state, "jay").await?;
        let expected_kit = crate::agent_kit::kit(&state);

        // 1. Pinned claude.ai registration omits agentKit; unpinned Claude Code registration receives it.
        const CLAUDE_WEB_CLIENT_ID: &str = "dcr_claude_web_00000000000000000000000000000000";
        const CLAUDE_CODE_CLIENT_ID: &str = "dcr_claude_code_0000000000000000000000000000000";
        sqlx::query(
            "INSERT INTO agent_oauth_registrations(client_id,name,redirect_uris,expires_at)
             VALUES
               ($1,'Claude',ARRAY['https://claude.ai/api/mcp/auth_callback'],now()+interval '1 hour'),
               ($2,'Claude Code',ARRAY['http://127.0.0.1:41234/callback'],now()+interval '1 hour')",
        )
        .bind(CLAUDE_WEB_CLIENT_ID)
        .bind(CLAUDE_CODE_CLIENT_ID)
        .execute(&pool)
        .await?;

        let claude_web_id = Uuid::new_v4();
        let claude_code_id = Uuid::new_v4();
        for (id, client_id, label) in [
            (claude_web_id, CLAUDE_WEB_CLIENT_ID, "Claude web"),
            (claude_code_id, CLAUDE_CODE_CLIENT_ID, "Claude Code"),
        ] {
            sqlx::query(
                "INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at)
                 VALUES($1,$2,$3,$4,$5,$6,$7,now()+interval '1 hour')",
            )
            .bind(id)
            .bind(conn1.actor_id)
            .bind(conn1.org_id)
            .bind(conn1.project_id)
            .bind(client_id)
            .bind(label)
            .bind(format!("hash-{id}"))
            .execute(&pool)
            .await?;
        }
        let claude_web_conn = Grant {
            id: claude_web_id,
            client_id: CLAUDE_WEB_CLIENT_ID.into(),
            ..conn1.clone()
        };
        let claude_code_conn = Grant {
            id: claude_code_id,
            client_id: CLAUDE_CODE_CLIENT_ID.into(),
            ..conn1.clone()
        };

        let r_claude_web = root(&state, &claude_web_conn).await?;
        assert!(
            r_claude_web["structuredContent"].get("agentKit").is_none(),
            "pinned claude.ai host must omit agentKit: {r_claude_web}"
        );
        let r_claude_code = root(&state, &claude_code_conn).await?;
        assert_eq!(
            r_claude_code["structuredContent"]["agentKit"],
            json!({
                "version": expected_kit.version,
                "mcpUrl": expected_kit.instance.mcp_url,
            }),
            "unpinned Claude Code host must receive agentKit: {r_claude_code}"
        );

        // 2. Revoked and expired connections return declined: false and leave agent_kit_declined_at NULL.
        let revoked_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at,revoked_at)
             VALUES($1,$2,$3,$4,'other','Revoked agent',$5,now()+interval '1 hour',now())",
        )
        .bind(revoked_id)
        .bind(conn1.actor_id)
        .bind(conn1.org_id)
        .bind(conn1.project_id)
        .bind(format!("hash-{revoked_id}"))
        .execute(&pool)
        .await?;
        let revoked_grant = Grant {
            id: revoked_id,
            client_id: "other".into(),
            ..conn1.clone()
        };
        let revoked_res = crate::agent_kit::decline(&state, &revoked_grant).await?;
        assert_eq!(revoked_res["declined"], false, "{revoked_res}");
        let revoked_declined_at: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
            "SELECT agent_kit_declined_at FROM agent_connections WHERE id=$1",
        )
        .bind(revoked_id)
        .fetch_one(&pool)
        .await?;
        assert!(revoked_declined_at.is_none());

        let expired_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at)
             VALUES($1,$2,$3,$4,'other','Expired agent',$5,now()-interval '1 hour')",
        )
        .bind(expired_id)
        .bind(conn1.actor_id)
        .bind(conn1.org_id)
        .bind(conn1.project_id)
        .bind(format!("hash-{expired_id}"))
        .execute(&pool)
        .await?;
        let expired_grant = Grant {
            id: expired_id,
            client_id: "other".into(),
            ..conn1.clone()
        };
        let expired_res = crate::agent_kit::decline(&state, &expired_grant).await?;
        assert_eq!(expired_res["declined"], false, "{expired_res}");
        let expired_declined_at: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
            "SELECT agent_kit_declined_at FROM agent_connections WHERE id=$1",
        )
        .bind(expired_id)
        .fetch_one(&pool)
        .await?;
        assert!(expired_declined_at.is_none());

        Ok(())
    })
    .await
}
