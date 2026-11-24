//! The Decisions job: which key and model Jev decisions run on. Studio always asks the model
//! broker; this setting only says whose OpenRouter key the broker uses. "Hamster (platform)"
//! is the broker's own key, billed from credits on hosted and the install's own key on
//! Standalone and dev. An instance OpenRouter connection is the team's own key, unbilled. With
//! no choice saved, the order that was in place before this job existed still applies
//! (`saved_openrouter::connection_name`). The choice is for the instance: an ambient decision
//! has no acting person, so a personal choice would never be read.
use super::*;
use crate::chat::ambient::provider::jev;

/// A model the Decisions job can run, with the provider library whose connection serves it.
/// Add a row to offer another decision model; nothing else lists them.
pub(super) struct DecisionModel {
    pub library: &'static str,
    pub id: &'static str,
    pub name: &'static str,
}

pub(super) const MODELS: &[DecisionModel] = &[DecisionModel {
    library: "openrouter",
    id: jev::MODEL,
    name: "Jev 1.14",
}];

pub(super) const ROLE: &str = "decisions";
const PLATFORM_NAME: &str = "Hamster (platform)";

fn serves(library: &str) -> bool {
    MODELS.iter().any(|m| m.library == library)
}

fn offers(model: &str) -> bool {
    MODELS.iter().any(|m| m.id == model)
}

/// The id Settings and the System MCP use for the platform choice. It is derived, like
/// `model_access::connections::platform_connection_id`, and has no `provider_connections` row.
pub(crate) fn platform_id(tenant: &str) -> Uuid {
    Uuid::new_v5(
        &Uuid::NAMESPACE_URL,
        format!("decision-connection/platform/{tenant}").as_bytes(),
    )
}

/// Whose key the broker uses for a decision.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum KeySource {
    /// The broker's own key.
    Platform,
    /// The saved connection with this registry name.
    Connection(String),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Chosen {
    pub model: String,
    pub key: KeySource,
}

/// The instance's saved Decisions choice. `None` when nothing is saved. A saved connection
/// that is gone, revoked or no longer serves decisions is an error, not the platform key:
/// the team chose to pay OpenRouter itself.
pub(crate) async fn chosen(pool: &sqlx::PgPool) -> AppResult<Option<Chosen>> {
    // No tenant means no model settings at all (local dev): nothing is chosen.
    let Ok(tenant) = tenant() else {
        return Ok(None);
    };
    let Some(row) = sqlx::query("SELECT d.model_id,d.connection_id,p.provider_name,p.library_id,p.state,p.scope FROM provider_model_defaults d LEFT JOIN provider_connections p ON p.id=d.connection_id WHERE d.tenant_id=$1 AND d.scope='instance' AND d.role=$2")
        .bind(tenant).bind(ROLE).fetch_optional(pool).await? else {
        return Ok(None);
    };
    let model: String = row.get("model_id");
    if !offers(&model) {
        return Err(unavailable());
    }
    if row.get::<Option<Uuid>, _>("connection_id").is_none() {
        return Ok(Some(Chosen {
            model,
            key: KeySource::Platform,
        }));
    }
    let usable = row.get::<Option<String>, _>("state").as_deref() == Some("active")
        && row.get::<Option<String>, _>("scope").as_deref() == Some("instance")
        && row
            .get::<Option<String>, _>("library_id")
            .as_deref()
            .is_some_and(serves);
    match row.get::<Option<String>, _>("provider_name") {
        Some(name) if usable => Ok(Some(Chosen {
            model,
            key: KeySource::Connection(name),
        })),
        _ => Err(unavailable()),
    }
}

/// Saved provider keys are read through the credential relay. Without one a chosen key can
/// never be exported, so it cannot be chosen.
fn relay_missing() -> bool {
    studio_core::env::var_os("STUDIO_PROVIDER_CREDENTIALS_CONFIG").is_none()
}

const NO_RELAY: &str =
    "This installation cannot read saved provider keys. Choose Hamster (platform).";

fn unavailable() -> AppError {
    AppError::Unavailable(
        "The model chosen for Decisions is unavailable. Update Models in Settings.".into(),
    )
}

/// What Settings > Models offers for Decisions: the platform choice, the instance connections
/// that can serve a decision model, and the models.
pub(super) fn offer(connections: &[Value]) -> AppResult<Value> {
    let mut list = vec![json!({
        "id": platform_id(&tenant()?),
        "libraryId": "hamster-platform",
        "name": PLATFORM_NAME,
        "scope": "platform",
        "state": "active",
        "selected": true,
        "usable": true,
        "billed": true,
    })];
    list.extend(
        connections
            .iter()
            .filter(|c| c["scope"] == "instance" && c["libraryId"].as_str().is_some_and(serves))
            .cloned()
            .map(|mut c| {
                if relay_missing() && c["usable"] == true {
                    c["usable"] = json!(false);
                    c["unusableReason"] = json!("credential_relay_missing");
                    c["unusableMessage"] = json!(NO_RELAY);
                }
                c
            }),
    );
    let models: Vec<_> = MODELS
        .iter()
        .map(|m| json!({"id": m.id, "name": m.name, "libraryId": m.library}))
        .collect();
    Ok(
        json!({"connections": list, "models": models, "platformConnectionId": platform_id(&tenant()?)}),
    )
}

/// Saves or clears the instance's Decisions choice; `save_default` hands it the job.
pub(super) async fn save(
    state: &AppState,
    user: Uuid,
    can_manage_instance: bool,
    input: Save,
) -> AppResult<()> {
    if input.scope != "instance" {
        return Err(invalid(
            "Decisions use one choice for the whole instance. Choose Instance.",
        ));
    }
    if !can_manage_instance {
        return Err(AppError::Forbidden);
    }
    let (connection, model) = match (input.connection_id, input.model_id) {
        (None, None) => {
            sqlx::query("DELETE FROM provider_model_defaults WHERE tenant_id=$1 AND scope='instance' AND role=$2")
                .bind(tenant()?).bind(ROLE).execute(&state.pool).await?;
            return Ok(());
        }
        (Some(id), Some(model)) => (id, model),
        _ => return Err(invalid("Choose both a provider and a model.")),
    };
    if !offers(&model) {
        return Err(invalid("Choose a model from the list for Decisions."));
    }
    let stored = if connection == platform_id(&tenant()?) {
        None
    } else {
        let row = super::connection(state, user, connection).await?;
        let library: String = row.get("library_id");
        if !serves(&library)
            || row.get::<String, _>("scope") != "instance"
            || !MODELS.iter().any(|m| m.library == library && m.id == model)
        {
            return Err(invalid(
                "Decisions run on Hamster (platform) or an instance OpenRouter connection.",
            ));
        }
        if let Some(reason) = selection::hosted_provider_unusable_reason(&library)? {
            return Err(reason.error());
        }
        if relay_missing() {
            return Err(invalid(NO_RELAY));
        }
        Some(connection)
    };
    sqlx::query("INSERT INTO provider_model_defaults(tenant_id,scope,owner_user_id,role,connection_id,model_id,updated_by) VALUES($1,'instance',NULL,$2,$3,$4,$5) ON CONFLICT(tenant_id,scope,owner_user_id,role) DO UPDATE SET connection_id=EXCLUDED.connection_id,model_id=EXCLUDED.model_id,updated_by=EXCLUDED.updated_by,updated_at=now()")
        .bind(tenant()?).bind(ROLE).bind(stored).bind(model).bind(user).execute(&state.pool).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model_access::smoke::seed;

    #[test]
    fn the_model_list_is_data_and_names_what_serves_each() {
        assert!(serves("openrouter") && !serves("openai") && !serves("gcp"));
        assert!(offers(jev::MODEL) && !offers("gpt-6"));
        assert_ne!(platform_id("a"), platform_id("b"));
        assert_eq!(platform_id("a"), platform_id("a"));
    }

    #[tokio::test]
    #[ignore = "requires isolated TEST_DATABASE_URL"]
    async fn postgres_the_decisions_choice_is_instance_wide_and_fails_closed() -> anyhow::Result<()>
    {
        let scratch = studio_db::test_util::TestSchema::create("decisions_job", 4).await?;
        let result = exercise(scratch.pool()).await;
        scratch.drop().await?;
        result
    }

    async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
        studio_db::migrate(&pool).await?;
        unsafe {
            std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "decisions-test");
            std::env::remove_var("STUDIO_PROVIDER_CREDENTIALS_CONFIG");
        }
        let (state, _app, _cookie, session) = seed(pool.clone()).await?;
        let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let platform = platform_id("decisions-test");
        let add = async |scope: &str, library: &str, state: &str, name: &str| {
            let id = Uuid::new_v4();
            let owner = (scope == "personal").then_some(actor);
            sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,created_by,label,provider_name,profile_name,state,selected) VALUES($1,'decisions-test',$2,'api-key',$2,$3,$4,$5,$6,$6,$6,$7,true)")
                .bind(id).bind(library).bind(scope).bind(owner).bind(actor).bind(name).bind(state)
                .execute(&pool).await.map(|_| id)
        };
        let save = |scope: &str, connection: Option<Uuid>, admin: bool| {
            let input = Save {
                scope: scope.into(),
                role: ROLE.into(),
                connection_id: connection,
                model_id: connection.map(|_| jev::MODEL.to_owned()),
            };
            let state = state.clone();
            async move { super::super::save_default(&state, actor, admin, input).await }
        };

        // Nothing chosen: no row, no choice.
        assert_eq!(chosen(&pool).await?, None);
        // Only an administrator, and only for the instance.
        assert!(matches!(
            save("instance", Some(platform), false).await,
            Err(AppError::Forbidden)
        ));
        assert!(matches!(
            save("personal", Some(platform), true).await,
            Err(AppError::Invalid(_))
        ));
        // The platform choice is a row with no connection.
        save("instance", Some(platform), true).await?;
        assert_eq!(
            chosen(&pool).await?,
            Some(Chosen {
                model: jev::MODEL.into(),
                key: KeySource::Platform
            })
        );
        let listed = super::super::settings_for(&state, actor, true).await?;
        assert_eq!(
            listed["defaults"]
                .as_array()
                .unwrap()
                .iter()
                .find(|d| d["role"] == ROLE)
                .unwrap()["connectionId"],
            json!(platform)
        );
        assert_eq!(listed["decisions"]["connections"][0]["id"], json!(platform));
        // Only OpenRouter instance connections serve; another provider, a personal key and a model
        // outside the list are refused.
        let other = add("instance", "openai", "active", "OpenAI").await?;
        let personal = add("personal", "openrouter", "active", "Mine").await?;
        assert!(save("instance", Some(other), true).await.is_err());
        assert!(save("instance", Some(personal), true).await.is_err());
        let own = add("instance", "openrouter", "active", "Team key").await?;
        // Without a credential relay a chosen key could never be read, so it cannot be chosen.
        assert!(save("instance", Some(own), true).await.is_err());
        let listed = super::super::settings_for(&state, actor, true).await?;
        assert_eq!(
            listed["decisions"]["connections"][1]["usable"],
            json!(false)
        );
        unsafe {
            std::env::set_var(
                "STUDIO_PROVIDER_CREDENTIALS_CONFIG",
                "/nonexistent/relay.json",
            );
        }
        let input = Save {
            scope: "instance".into(),
            role: ROLE.into(),
            connection_id: Some(own),
            model_id: Some("gpt-6".into()),
        };
        assert!(
            super::super::save_default(&state, actor, true, input)
                .await
                .is_err()
        );
        let listed = super::super::settings_for(&state, actor, true).await?;
        let offered: Vec<_> = listed["decisions"]["connections"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["name"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(offered, ["Hamster (platform)", "Team key"]);
        // The team's own connection: chosen by registry name.
        save("instance", Some(own), true).await?;
        assert_eq!(
            chosen(&pool).await?,
            Some(Chosen {
                model: jev::MODEL.into(),
                key: KeySource::Connection("Team key".into())
            })
        );
        // The other jobs are untouched by the Decisions row.
        assert!(
            super::super::selection::for_scope(
                &mut *pool.acquire().await?,
                &crate::intelligence::ExecutionContext {
                    organization_id: Uuid::new_v4(),
                    actor_id: actor,
                    initiating_actor_id: actor,
                    conversation_id: None,
                    audience: vec![actor],
                    project_id: None,
                    resource_id: None,
                    policy_revision: 0,
                    external_grant_id: None,
                    capabilities: vec![],
                },
                false,
                "system"
            )
            .await?
            .is_none()
        );
        // A chosen connection that is revoked fails; it never becomes the platform key.
        sqlx::query("UPDATE provider_connections SET state='revoked',selected=false WHERE id=$1")
            .bind(own)
            .execute(&pool)
            .await?;
        assert!(chosen(&pool).await.is_err());
        // Clearing returns to the implicit order.
        save("instance", None, true).await?;
        assert_eq!(chosen(&pool).await?, None);
        Ok(())
    }
}
