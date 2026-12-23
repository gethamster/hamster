//! Which model built-in coding gets on an installation without the hosted broker, and what the
//! thread is told when the team's Default cannot write code.
use super::*;

const PARTICLE: &str = "particle-ai/particle-1";

/// The model index these cases read, in place of OpenRouter's.
async fn index() {
    catalog::set_for_test(json!([
        {"id":PARTICLE,"context_length":1_048_576,"supported_parameters":["tools","temperature"]},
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
        assert!(refusal(&told(roles).await?).contains("Built-in coding has no model"));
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
async fn postgres_an_unusable_default_is_said_and_never_replaced() -> anyhow::Result<()> {
    with_roles("coding_unusable", async |roles| {
        index().await;
        let router = openrouter(roles, None).await?;
        // Default is a ChatGPT sign-in, which only Codex can use.
        roles.save("system", "gpt-5.5").await?;
        // Chief has a model that could write code, and coding does not borrow it.
        roles.save_on("discovery", router, PARTICLE).await?;
        assert!(refusal(&told(roles).await?).contains("ChatGPT sign-in"));
        let default = async |connection: Uuid, model: &str| {
            sqlx::query("UPDATE provider_model_defaults SET connection_id=$1,model_id=$2 WHERE role='system'")
                .bind(connection).bind(model).execute(&roles.state.pool).await
        };
        default(roles.revoked().await?, "gpt-5.5").await?;
        assert!(refusal(&told(roles).await?).contains("is disconnected"));
        for (model, why) in [
            ("vendor/talker", "cannot call tools"),
            ("vendor/short", "reads 32000 tokens at once"),
        ] {
            default(router, model).await?;
            let answer = told(roles).await?;
            assert!(refusal(&answer).contains(why), "{answer}");
            assert!(refusal(&answer).contains("another Default model in Settings"), "{answer}");
        }
        // The index says nothing about this one's tools: the provider answers for it.
        default(router, "vendor/unsaid").await?;
        assert_eq!(told(roles).await?["selection"]["modelId"], "vendor/unsaid");
        // The thread's sandbox holds the member's own key for the provider; the same
        // provider still serves the team's model.
        openrouter(roles, Some(roles.actor)).await?;
        assert_eq!(told(roles).await?["selection"]["modelId"], "vendor/unsaid");
        Ok(())
    })
    .await
}
