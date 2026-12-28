//! Which model a thread gets when the person who started it has a key of their own. Without the
//! hosted broker their key takes the place of the team's in the thread's sandbox.
use super::*;

const CHOSEN: &str = "chosen-model";

/// The model index these cases read, in place of OpenRouter's.
async fn index() {
    catalog::set_for_test(json!([{"id":"vendor/other","context_length":200_000}])).await;
}

/// An API connection of the instance, or of `owner` when one is given.
async fn connect(roles: &Roles, owner: Option<Uuid>, library: &str) -> anyhow::Result<Uuid> {
    let connection = Uuid::new_v4();
    let name = connection.simple().to_string();
    let (scope, slot) = (
        owner.map_or("instance", |_| "personal"),
        match library {
            "openai-compatible" => "openai",
            other => other,
        },
    );
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,created_by,label,provider_name,profile_name,state,selected) VALUES($1,'model-settings-test',$2,'api-key',$3,$4,$5,$6,'Key',$7,$8,'active',true)")
        .bind(connection).bind(library).bind(slot).bind(scope).bind(owner).bind(roles.actor)
        .bind(system_provider_library::connection_name(&name)).bind(system_provider_library::profile_name(&name))
        .execute(&roles.state.pool).await?;
    Ok(connection)
}

async fn disconnect(roles: &Roles, connection: Uuid) -> anyhow::Result<()> {
    sqlx::query("UPDATE provider_connections SET state='revoked',selected=false WHERE id=$1")
        .bind(connection)
        .execute(&roles.state.pool)
        .await?;
    Ok(())
}

/// The person's own Default, on `connection`.
async fn save_own(roles: &Roles, connection: Uuid, model: &str) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO provider_model_defaults(tenant_id,scope,owner_user_id,role,connection_id,model_id,updated_by) VALUES('model-settings-test','personal',$1,'system',$2,$3,$1)")
        .bind(roles.actor).bind(connection).bind(model).execute(&roles.state.pool).await?;
    Ok(())
}

/// What the delivery's agent is told, when it was packaged with a model of `packaged`.
/// `missing` is its word on whether its sandbox has no key for that model; an older agent
/// gives none.
async fn told_with(roles: &Roles, packaged: &str, missing: Option<bool>) -> AppResult<Value> {
    let mut ask =
        json!({"role":"delivery","model":{"provider":packaged,"modelId":"packaged-model"}});
    if let Some(missing) = missing {
        ask["packagedKeyMissing"] = json!(missing);
    }
    selection::native(&roles.state, &roles.delivery, &ask).await
}

/// The same for an agent whose sandbox has no key for its packaged model.
async fn told(roles: &Roles, packaged: &str) -> AppResult<Value> {
    told_with(roles, packaged, Some(true)).await
}

/// Asserts that the thread got the model `model` of `connection`.
async fn assert_chosen(roles: &Roles, connection: Uuid, model: &str) -> anyhow::Result<()> {
    let answer = told(roles, "chatgpt").await?;
    assert_eq!(answer["selection"]["modelId"], model, "{answer}");
    assert_eq!(answer["selection"]["connectionId"], json!(connection));
    Ok(())
}

/// Asserts that an agent packaged with `packaged` is refused and starts no model.
async fn assert_no_model(roles: &Roles, packaged: &str) {
    let answer = told(roles, packaged).await;
    assert!(
        matches!(
            answer,
            Err(AppError::ModelRefusal(ModelRefusal::ThreadHasNoModel))
        ),
        "{packaged}: {answer:?}"
    );
}

/// Asserts that an agent packaged with `packaged` runs that model.
async fn assert_packaged(roles: &Roles, packaged: &str) -> anyhow::Result<()> {
    let answer = told(roles, packaged).await?;
    assert!(answer["selection"].is_null(), "{packaged}: {answer}");
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_person_with_their_own_key_keeps_the_teams_model() -> anyhow::Result<()> {
    with_roles("own_key_same_provider", async |roles| {
        index().await;
        let org = roles.delivery.organization_id;
        for library in ["openrouter", "tuara", "openai", "anthropic"] {
            let team = connect(roles, None, library).await?;
            roles.save_on("system", team, CHOSEN).await?;
            assert_chosen(roles, team, CHOSEN).await?;

            let own = connect(roles, Some(roles.actor), library).await?;
            assert_chosen(roles, team, CHOSEN).await?;
            // The thread's sandbox still holds the person's key, so that key pays.
            let held =
                crate::providers::selected(&roles.state.pool, org, Some(roles.actor)).await?;
            assert_eq!(
                held[library],
                system_provider_library::connection_name(&own.simple().to_string())
            );
            // A model the person chose for themselves still comes first.
            save_own(roles, own, "own-model").await?;
            assert_chosen(roles, own, "own-model").await?;
            sqlx::query("DELETE FROM provider_model_defaults")
                .execute(&roles.state.pool)
                .await?;
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_persons_key_for_another_provider_leaves_the_teams_model() -> anyhow::Result<()>
{
    with_roles("own_key_other_provider", async |roles| {
        index().await;
        let router = connect(roles, None, "openrouter").await?;
        roles.save_on("system", router, CHOSEN).await?;
        connect(roles, Some(roles.actor), "anthropic").await?;
        assert_chosen(roles, router, CHOSEN).await?;

        // OpenAI and a server of one's own share one place in the sandbox. The person's server
        // does not serve the team's OpenAI model, so the thread takes the team's next choice.
        let openai = connect(roles, None, "openai").await?;
        roles.save_on("discovery", openai, "gpt-chosen").await?;
        assert_chosen(roles, openai, "gpt-chosen").await?;
        connect(roles, Some(roles.actor), "openai-compatible").await?;
        assert_chosen(roles, router, CHOSEN).await?;
        // Chief never uses a personal key here, so its model stays.
        assert_eq!(
            roles.model(&roles.chief).await?.as_deref(),
            Some("gpt-chosen")
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_model_the_persons_key_cannot_use_is_refused() -> anyhow::Result<()> {
    with_roles("own_key_unusable_model", async |roles| {
        index().await;
        // The team's Default runs on a server of its own. The person's OpenAI key is held in
        // its place and does not work there.
        let server = connect(roles, None, "openai-compatible").await?;
        roles.save_on("system", server, CHOSEN).await?;
        let own = connect(roles, Some(roles.actor), "openai").await?;
        for packaged in ["chatgpt", "openrouter", "anthropic", "vertex"] {
            assert_no_model(roles, packaged).await;
        }
        // An agent packaged with an OpenAI model has a key for it: the person's. It may not have
        // reached the sandbox yet.
        assert_packaged(roles, "openai").await?;

        // The other way round: the team's OpenAI model, and the person's own server.
        disconnect(roles, own).await?;
        disconnect(roles, server).await?;
        let openai = connect(roles, None, "openai").await?;
        roles.save_on("discovery", openai, CHOSEN).await?;
        assert_chosen(roles, openai, CHOSEN).await?;
        connect(roles, Some(roles.actor), "openai-compatible").await?;
        for packaged in ["chatgpt", "openai"] {
            assert_no_model(roles, packaged).await;
        }
        // The key this agent sees for OpenAI is the one of the person's server.
        let answer = told_with(roles, "openai", Some(false)).await;
        assert!(
            matches!(
                answer,
                Err(AppError::ModelRefusal(ModelRefusal::ThreadHasNoModel))
            ),
            "{answer:?}"
        );
        Ok(())
    })
    .await
}

/// An installation without a broker can give its sandboxes a key of its own (the sandbox
/// owner's `--model-provider`). Studio has no record of it, so only the agent's word that no
/// key is there refuses a thread.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_an_installations_own_key_serves_a_thread_without_a_default_model()
-> anyhow::Result<()> {
    with_roles("own_key_installation", async |roles| {
        index().await;
        let packages = [
            "openrouter",
            "tuara",
            "openai",
            "anthropic",
            "vertex",
            "bedrock",
            "chatgpt",
        ];
        for packaged in packages {
            // An agent that has a key, and one from before it could say so.
            for word in [Some(false), None] {
                let answer = told_with(roles, packaged, word).await?;
                assert!(
                    answer["selection"].is_null(),
                    "{packaged} {word:?}: {answer}"
                );
            }
            assert_no_model(roles, packaged).await;
        }
        // The person's key for another provider leaves the installation's key where it is.
        connect(roles, Some(roles.actor), "anthropic").await?;
        let answer = told_with(roles, "openrouter", Some(false)).await?;
        assert!(answer["selection"].is_null(), "{answer}");
        // The team's chosen model still comes before the packaged one.
        let team = connect(roles, None, "openrouter").await?;
        roles.save_on("system", team, CHOSEN).await?;
        let answer = told_with(roles, "openrouter", Some(false)).await?;
        assert_eq!(answer["selection"]["modelId"], CHOSEN, "{answer}");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_thread_without_a_default_model_says_so() -> anyhow::Result<()> {
    with_roles("own_key_no_default", async |roles| {
        index().await;
        // The team has a ChatGPT sign-in and chose no model. A packaged ChatGPT model does not
        // use that sign-in.
        for packaged in ["chatgpt", "openrouter"] {
            assert_no_model(roles, packaged).await;
        }
        // An old agent does not name its model either. It is not refused.
        let unnamed = json!({"role":"delivery"});
        let answer = selection::native(&roles.state, &roles.delivery, &unnamed).await?;
        assert!(answer["selection"].is_null(), "{answer}");
        // A Default whose provider is disconnected is no model either.
        roles
            .save_on("system", roles.revoked().await?, CHOSEN)
            .await?;
        assert_no_model(roles, "chatgpt").await;
        // The person's key makes the model packaged for the same provider work, as before.
        connect(roles, Some(roles.actor), "openrouter").await?;
        assert_packaged(roles, "openrouter").await?;
        assert_no_model(roles, "chatgpt").await;

        // The sentence names both pages, and they become links where the thread shows it.
        let linked = crate::system_mcp::links::linkify_settings(
            ModelRefusal::ThreadHasNoModel.sentence(),
            "https://studio.example",
        );
        assert_eq!(
            linked
                .matches("](https://studio.example/#settings/")
                .count(),
            2,
            "{linked}"
        );

        // An installation without model settings keeps the model it packages.
        sqlx::query("DELETE FROM provider_model_defaults")
            .execute(&roles.state.pool)
            .await?;
        // The repository runs each database case in its own process.
        unsafe { std::env::remove_var("STUDIO_SANDBOX_ACCESS_TENANT") };
        assert_packaged(roles, "chatgpt").await
    })
    .await
}

/// With the broker the call goes out on the connection Studio chose, never on a key in the
/// sandbox. So a person's own connection still replaces the team's, and a thread without a
/// choice runs on the installation's model.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_persons_key_changes_nothing_with_a_broker() -> anyhow::Result<()> {
    with_roles("own_key_broker", async |roles| {
        index().await;
        hosted_eligibility_env(true)?;
        // The repository runs each database case in its own process.
        unsafe { std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "model-settings-test") };
        assert!(hosted_transport()?);
        assert_packaged(roles, "vertex").await?;

        let team = connect(roles, None, "openrouter").await?;
        roles.save_on("system", team, CHOSEN).await?;
        assert_chosen(roles, team, CHOSEN).await?;
        let own = connect(roles, Some(roles.actor), "openrouter").await?;
        assert_packaged(roles, "vertex").await?;
        save_own(roles, own, "own-model").await?;
        assert_chosen(roles, own, "own-model").await?;
        disconnect(roles, own).await?;
        assert_chosen(roles, team, CHOSEN).await
    })
    .await
}
