//! The Built-in coding job on an installation without the hosted broker: which model
//! `model.selection` names for it, what it refuses, and what Settings saves.
use super::*;

const PARTICLE: &str = "particle-ai/particle-1";
const OTHER: &str = "vendor/coder";

/// The model index these cases read, in place of OpenRouter's.
async fn index() {
    catalog::set_for_test(json!([
        {"id":PARTICLE,"context_length":1_048_576,"supported_parameters":["tools","temperature"]},
        {"id":OTHER,"context_length":200_000,"supported_parameters":["tools"]},
        {"id":"vendor/talker","context_length":200_000,"supported_parameters":["temperature"]},
        {"id":"vendor/short","context_length":32_000,"supported_parameters":["tools"]},
        {"id":"vendor/unsaid","context_length":200_000}
    ]))
    .await;
}

/// An OpenRouter connection of the instance, or of `owner` when one is given.
async fn openrouter(roles: &Roles, owner: Option<Uuid>) -> anyhow::Result<Uuid> {
    let connection = Uuid::new_v4();
    let name = connection.simple().to_string();
    let scope = if owner.is_some() {
        "personal"
    } else {
        "instance"
    };
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,created_by,label,provider_name,profile_name,state,selected) VALUES($1,'model-settings-test','openrouter','api-key','openrouter',$2,$3,$4,'Router',$5,$6,'active',true)")
        .bind(connection).bind(scope).bind(owner).bind(roles.actor)
        .bind(system_provider_library::connection_name(&name)).bind(system_provider_library::profile_name(&name))
        .execute(&roles.state.pool).await?;
    Ok(connection)
}

/// What an agent that knows the coding job is told for the delivery thread.
async fn told(roles: &Roles) -> anyhow::Result<Value> {
    let answer = selection::native(
        &roles.state,
        &roles.delivery,
        &json!({"role":"delivery","job":"coding"}),
    )
    .await?;
    assert_eq!(answer["job"], "coding");
    Ok(answer)
}

fn refusal(answer: &Value) -> &str {
    assert!(answer["selection"].is_null(), "{answer}");
    answer["refusal"].as_str().unwrap_or_default()
}

/// What Settings says about built-in coding before a thread starts it.
async fn shown(roles: &Roles) -> anyhow::Result<Value> {
    Ok(settings_for(&roles.state, roles.actor, true).await?["codingProblem"].take())
}

async fn choose(roles: &Roles, scope: &str, connection: Uuid, model: &str) -> AppResult<()> {
    save_default(
        &roles.state,
        roles.actor,
        true,
        Save {
            scope: scope.into(),
            role: "coding".into(),
            connection_id: Some(connection),
            model_id: Some(model.into()),
        },
    )
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_built_in_coding_uses_default_and_never_chiefs_model() -> anyhow::Result<()> {
    with_roles("coding_default", async |roles| {
        index().await;
        let router = openrouter(roles, None).await?;
        // Only Chief has a model: built-in coding does not borrow it.
        roles
            .save_on("discovery", router, "vendor/chief-only")
            .await?;
        assert!(refusal(&told(roles).await?).contains("No model is chosen for built-in coding"));
        roles.save_on("system", router, PARTICLE).await?;
        // A member's own choice for Chief and for themselves does not reach it either.
        for role in ["system", "discovery"] {
            sqlx::query("INSERT INTO provider_model_defaults(tenant_id,scope,owner_user_id,role,connection_id,model_id,updated_by) VALUES('model-settings-test','personal',$1,$2,$3,'vendor/personal',$1)")
                .bind(roles.actor).bind(role).bind(router).execute(&roles.state.pool).await?;
        }
        let answer = told(roles).await?;
        assert_eq!(answer["selection"]["provider"], "openrouter", "{answer}");
        assert_eq!(answer["selection"]["modelId"], PARTICLE);
        assert_eq!(answer["selection"]["connectionId"], json!(router));
        assert_eq!(answer["selection"]["contextWindowTokens"], 1_048_576);
        // An agent from before the job does not name it, and is answered for the thread.
        let older = selection::native(&roles.state, &roles.delivery, &json!({"role":"delivery"})).await?;
        assert!(older.get("job").is_none());
        assert_eq!(older["selection"]["modelId"], "vendor/personal");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_built_in_coding_has_a_choice_of_its_own() -> anyhow::Result<()> {
    with_roles("coding_own_choice", async |roles| {
        index().await;
        let router = openrouter(roles, None).await?;
        roles.save_on("system", router, PARTICLE).await?;
        let chief = roles.model(&roles.chief).await?;
        choose(roles, "instance", router, OTHER).await?;
        assert_eq!(told(roles).await?["selection"]["modelId"], OTHER);
        assert_eq!(
            roles.model(&roles.chief).await?,
            chief,
            "Chief keeps its model"
        );
        assert_eq!(
            roles.model(&roles.delivery).await?.as_deref(),
            Some(PARTICLE),
            "the thread's own agent keeps its model"
        );
        // Cleared, it follows Default again.
        save_default(
            &roles.state,
            roles.actor,
            true,
            Save {
                scope: "instance".into(),
                role: "coding".into(),
                connection_id: None,
                model_id: None,
            },
        )
        .await?;
        assert_eq!(told(roles).await?["selection"]["modelId"], PARTICLE);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_an_unusable_coding_choice_is_said_and_never_replaced() -> anyhow::Result<()> {
    with_roles("coding_unusable", async |roles| {
        index().await;
        let router = openrouter(roles, None).await?;
        let gone = roles.revoked().await?;
        // Default is a ChatGPT sign-in, which only Codex can use.
        roles.save("system", "gpt-5.5").await?;
        assert!(refusal(&told(roles).await?).contains("cannot run on the provider"));
        sqlx::query("DELETE FROM provider_model_defaults")
            .execute(&roles.state.pool)
            .await?;
        // Default works, and the model chosen for coding does not: no fallback to Default.
        roles.save_on("system", router, PARTICLE).await?;
        roles.save_on("coding", gone, "gpt-5.5").await?;
        assert!(refusal(&told(roles).await?).contains("is disconnected"));
        assert_eq!(shown(roles).await?, told(roles).await?["refusal"]);
        for (model, why) in [
            ("vendor/talker", "cannot call tools"),
            ("vendor/short", "reads 32000 tokens at once"),
        ] {
            sqlx::query("UPDATE provider_model_defaults SET connection_id=$1,model_id=$2 WHERE role='coding'")
                .bind(router).bind(model).execute(&roles.state.pool).await?;
            let answer = told(roles).await?;
            assert!(refusal(&answer).contains(why), "{answer}");
            assert!(refusal(&answer).contains("Settings"), "{answer}");
            assert_eq!(shown(roles).await?, answer["refusal"]);
        }
        // The index says nothing about this one's tools: the provider answers for it.
        sqlx::query("UPDATE provider_model_defaults SET model_id='vendor/unsaid' WHERE role='coding'")
            .execute(&roles.state.pool).await?;
        assert_eq!(told(roles).await?["selection"]["modelId"], "vendor/unsaid");
        assert_eq!(shown(roles).await?, Value::Null);
        // The thread's sandbox holds the member's own key for the provider; the same
        // provider still serves the team's model.
        openrouter(roles, Some(roles.actor)).await?;
        assert_eq!(told(roles).await?["selection"]["modelId"], "vendor/unsaid");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_settings_save_only_a_usable_instance_coding_choice() -> anyhow::Result<()> {
    with_roles("coding_save", async |roles| {
        index().await;
        let router = openrouter(roles, None).await?;
        let refused = async |scope: &str, connection: Uuid, model: &str| {
            let error = choose(roles, scope, connection, model).await.unwrap_err();
            assert!(matches!(error, AppError::Invalid(_)), "{error:?}");
            error.to_string()
        };
        assert!(
            refused("personal", router, PARTICLE)
                .await
                .contains("whole instance")
        );
        assert!(
            refused("instance", router, "vendor/talker")
                .await
                .contains("cannot call tools")
        );
        assert!(
            refused("instance", router, "vendor/short")
                .await
                .contains("reads 32000 tokens")
        );
        assert!(
            refused("instance", roles.connection, "gpt-5.5")
                .await
                .contains("cannot run on this provider")
        );
        let saved: i64 =
            sqlx::query_scalar("SELECT count(*) FROM provider_model_defaults WHERE role='coding'")
                .fetch_one(&roles.state.pool)
                .await?;
        assert_eq!(saved, 0);
        let input = Save {
            scope: "instance".into(),
            role: "coding".into(),
            connection_id: Some(router),
            model_id: Some(PARTICLE.into()),
        };
        assert!(matches!(
            save_default(&roles.state, roles.actor, false, input).await,
            Err(AppError::Forbidden)
        ));
        choose(roles, "instance", router, PARTICLE).await?;
        Ok(())
    })
    .await
}
