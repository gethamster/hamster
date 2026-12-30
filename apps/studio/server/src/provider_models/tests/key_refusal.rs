//! Whose key the model server refused, and what each reader is told to do about it.
use super::*;
use crate::provider_models::refused_key::Reader;
use studio_core::turn_failure::{KeyConnection, RefusedKey, TurnFailure};

const FAILED_AT: &str = "2026-12-30T10:00:00.000Z";
const TODAY: &str = "The model settings on this installation are not valid. Ask the people who run this Hamster installation to check the model settings.";

/// The failure of a turn on `model` whose call the server answered with `status`.
fn failed(model: &str, status: u16, upstream_type: &str) -> TurnFailure {
    TurnFailure::latest(&events(model, status, upstream_type)).unwrap()
}

fn events(model: &str, status: u16, upstream_type: &str) -> [Value; 2] {
    let answer = if upstream_type == "authentication_error" {
        "Invalid API key sk-made-up"
    } else {
        "This key has no access to the model."
    };
    [
        json!({"type":"step.started","data":{"turnId":"t","stepIndex":0,"modelId":model}}),
        json!({"type":"turn.failed","meta":{"id":"e1","at":FAILED_AT},"data":{"turnId":"t",
            "code":"MODEL_CALL_FAILED",
            "details":{"statusCode":status,"upstreamType":upstream_type,"errorId":"e1",
                "upstreamMessage":answer},
            "failure":{"success":false,"code":"model_configuration_invalid","effect":"none",
                "retryable":false}}}),
    ]
}

/// An active connection made before the failure, in the scope of its owner or organization.
async fn connect(
    roles: &Roles,
    name: &str,
    library: &str,
    owner: Option<Uuid>,
    org: Option<Uuid>,
) -> anyhow::Result<Uuid> {
    let connection = Uuid::new_v4();
    let id = connection.simple().to_string();
    let scope = match (owner, org) {
        (Some(_), _) => "personal",
        (_, Some(_)) => "organization",
        _ => "instance",
    };
    let slot = if library == "openai-compatible" {
        "openai"
    } else {
        library
    };
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,org_id,created_by,label,provider_name,profile_name,state,selected,created_at) VALUES($1,'model-settings-test',$2,'api-key',$3,$4,$5,$6,$7,$8,$9,$10,'active',true,'2026-12-01T00:00:00Z')")
        .bind(connection).bind(library).bind(slot).bind(scope).bind(owner).bind(org).bind(roles.actor).bind(name)
        .bind(system_provider_library::connection_name(&id)).bind(system_provider_library::profile_name(&id))
        .execute(&roles.state.pool).await?;
    Ok(connection)
}

/// Another member of the organization, with no right of their own.
async fn member(roles: &Roles) -> anyhow::Result<Uuid> {
    let person = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Member')")
        .bind(person)
        .execute(&roles.state.pool)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(roles.delivery.organization_id)
        .bind(person)
        .execute(&roles.state.pool)
        .await?;
    Ok(person)
}

fn person(id: Uuid, admin: bool) -> Option<Reader> {
    Some(Reader { id, admin })
}

/// What `reader` is shown for the refused key of `model` in `context`.
async fn shown(
    roles: &Roles,
    context: &ExecutionContext,
    reader: Option<Reader>,
    model: &str,
) -> String {
    let mut failure = failed(model, 401, "authentication_error");
    let conversation = context.conversation_id.unwrap();
    refused_key::name(&roles.state, reader, conversation, &mut failure).await;
    failure.sentence()
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_refused_key_names_the_teams_connection_and_who_can_replace_it()
-> anyhow::Result<()> {
    with_roles("refused_key_team", async |roles| {
        connect(roles, "Lab server", "openai-compatible", None, None).await?;
        let replace = "The model server refused the key of the connection \"Lab server\". Replace the key in Settings → Instance → Inference → Connections, then send your message again.";
        let ask = "The model server refused the key of the connection \"Lab server\". An admin can replace the key in Settings → Instance → Inference → Connections. Then send your message again.";
        for context in [&roles.chief, &roles.delivery] {
            let model = "openai/stand-in-1";
            assert_eq!(shown(roles, context, person(roles.actor, true), model).await, replace);
            assert_eq!(shown(roles, context, person(roles.actor, false), model).await, ask);
            // A line that every member reads.
            assert_eq!(shown(roles, context, None, model).await, ask);
            // A person outside the organization learns no name.
            let outside = person(Uuid::new_v4(), false);
            assert_eq!(shown(roles, context, outside, model).await, TODAY);
        }
        Ok(())
    })
    .await
}

/// A key of the installation itself is on no Settings page, so its text stays.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_refused_key_of_the_installation_keeps_its_text() -> anyhow::Result<()> {
    with_roles("refused_key_installation", async |roles| {
        connect(roles, "Lab server", "openai-compatible", None, None).await?;
        let admin = person(roles.actor, true);
        for model in [
            "anthropic/claude-sonnet-4.6",
            "openrouter/vendor/model",
            "vertex/gemini-4-argon",
        ] {
            assert_eq!(shown(roles, &roles.chief, admin, model).await, TODAY);
        }
        // A 403 that is not about the key keeps its text, also on a connection.
        let mut other = failed("openai/stand-in-1", 403, "permission_error");
        let conversation = roles.chief.conversation_id.unwrap();
        refused_key::name(&roles.state, admin, conversation, &mut other).await;
        assert_eq!(other.sentence(), TODAY);
        // A connection made after the failure is not the one that was refused.
        sqlx::query("UPDATE provider_connections SET created_at='2026-12-30T10:05:00Z'")
            .execute(&roles.state.pool)
            .await?;
        assert_eq!(
            shown(roles, &roles.chief, admin, "openai/stand-in-1").await,
            TODAY
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_refused_personal_key_is_named_only_to_its_owner() -> anyhow::Result<()> {
    with_roles("refused_key_personal", async |roles| {
        connect(roles, "Team router", "openrouter", None, None).await?;
        connect(roles, "My router", "openrouter", Some(roles.actor), None).await?;
        let model = "openrouter/vendor/model";
        assert_eq!(
            shown(roles, &roles.delivery, person(roles.actor, false), model).await,
            "The model server refused the key of the connection \"My router\". Replace the key in Settings → Personal → Inference → Connections, then send your message again."
        );
        let theirs = "The model server refused the key of a member's own connection. Only the person who connected it can replace the key, in Settings → Personal → Inference → Connections.";
        let other = member(roles).await?;
        // An admin cannot replace another member's key either.
        for reader in [person(other, false), person(other, true), None] {
            assert_eq!(shown(roles, &roles.delivery, reader, model).await, theirs);
        }
        // Chief runs on the team's key.
        assert!(
            shown(roles, &roles.chief, person(roles.actor, false), model)
                .await
                .contains("\"Team router\"")
        );
        Ok(())
    })
    .await
}

/// A connection of one organization is on the instance's page, and the organization's own
/// administrator can replace its key.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_refused_organization_key_follows_the_organizations_rights() -> anyhow::Result<()>
{
    with_roles("refused_key_organization", async |roles| {
        let org = roles.delivery.organization_id;
        connect(roles, "Shared key", "anthropic", None, Some(org)).await?;
        let refused = RefusedKey {
            provider: "anthropic".into(),
            at: Some(FAILED_AT.into()),
        };
        let conversation = roles.chief.conversation_id.unwrap();
        let told = async |reader| {
            refused_key::connection(&roles.state, reader, conversation, &refused).await
        };
        let shared = Some(KeyConnection::Shared("Shared key".into()));
        assert_eq!(told(None).await, shared);
        assert_eq!(told(person(member(roles).await?, false)).await, shared);
        let manages = roles
            .state
            .authz
            .check(roles.actor, org, org, "manage_org")
            .await
            .is_ok();
        let expected = if manages {
            Some(KeyConnection::Managed("Shared key".into()))
        } else {
            shared
        };
        assert_eq!(told(person(roles.actor, false)).await, expected);
        Ok(())
    })
    .await
}

/// With the broker the call goes out on the connection Studio chose, and the broker gives its
/// own reasons.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_refused_key_names_no_connection_with_a_broker() -> anyhow::Result<()> {
    with_roles("refused_key_broker", async |roles| {
        connect(roles, "Lab server", "openai-compatible", None, None).await?;
        hosted_eligibility_env(true)?;
        // The repository runs each database case in its own process.
        unsafe { std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "model-settings-test") };
        assert!(hosted_transport()?);
        let admin = person(roles.actor, true);
        assert_eq!(
            shown(roles, &roles.chief, admin, "openai/stand-in-1").await,
            TODAY
        );
        Ok(())
    })
    .await
}

/// The status line of a thread is one stored line for every member.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_threads_status_line_names_the_refused_connection() -> anyhow::Result<()> {
    with_roles("refused_key_thread", async |roles| {
        connect(roles, "Lab server", "openai-compatible", None, None).await?;
        let conversation = roles.delivery.conversation_id.unwrap();
        let line = async |events: [Value; 2]| {
            crate::team_work::failure_line(&roles.state, conversation, &json!({"events":events}))
                .await
        };
        assert_eq!(
            line(events("openai/stand-in-1", 401, "authentication_error")).await,
            Some("Delivery execution failed: The model server refused the key of the connection \"Lab server\". An admin can replace the key in Settings → Instance → Inference → Connections. Then ask Chief to retry this thread. (Error e1)".into())
        );
        assert_eq!(
            line(events("anthropic/claude-sonnet-4.6", 401, "authentication_error")).await,
            Some(format!("Delivery execution failed: {TODAY} (Error e1)"))
        );
        Ok(())
    })
    .await
}

/// The web app asks with the provider and the time, and gets the two sentences.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_the_web_app_reads_the_refused_connection_from_the_hint() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("refused_key_hint", 4).await?;
    let result = hint_case(scratch.pool()).await;
    scratch.drop().await?;
    result
}

async fn hint_case(pool: sqlx::PgPool) -> anyhow::Result<()> {
    direct_provider_env();
    let (state, app, cookie, session) = seed(pool.clone()).await?;
    let app = app.merge(router().with_state(state.clone()));
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let scope = crate::model_access::smoke::conversation(&state, actor, org).await?;
    let conversation = scope["conversationId"].as_str().unwrap();
    let connection = Uuid::new_v4();
    let name = connection.simple().to_string();
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,created_by,label,provider_name,profile_name,state,selected,created_at) VALUES($1,'model-settings-test','openai-compatible','api-key','openai','instance',$2,'Lab server',$3,$4,'active',true,'2026-12-01T00:00:00Z')")
        .bind(connection).bind(actor).bind(system_provider_library::connection_name(&name))
        .bind(system_provider_library::profile_name(&name)).execute(&pool).await?;
    let path = format!("/api/v1/models/rate-limit-hint?conversation={conversation}");
    let asked = format!("{path}&refused=openai&at={FAILED_AT}");
    let answer = body(get(&app, &asked, &cookie).await).await;
    assert_eq!(
        answer["refusedKey"],
        json!({"reason":"The model server refused the key of the connection \"Lab server\".",
            "next":"An admin can replace the key in Settings → Instance → Inference → Connections. Then send your message again."}),
        "{answer}"
    );
    for other in [path.clone(), format!("{path}&refused=anthropic")] {
        let answer = body(get(&app, &other, &cookie).await).await;
        assert_eq!(answer["refusedKey"], Value::Null, "{answer}");
        assert_eq!(
            answer["settings"],
            "#settings/personal-inference?tab=models"
        );
    }
    Ok(())
}
