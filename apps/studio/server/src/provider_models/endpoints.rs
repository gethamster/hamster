//! Hosted endpoint exposure requires the operator's complete-runtime rollout and the broker.
use super::*;

pub(crate) fn enabled() -> bool {
    studio_core::env::var("STUDIO_OPENAI_COMPATIBLE_ENDPOINTS").as_deref() == Ok("1")
}

pub(crate) async fn available() -> bool {
    if !hosted_transport().unwrap_or(true) {
        return true;
    }
    if !enabled() {
        return false;
    }
    if !credentials::endpoint_export_available().await {
        return false;
    }
    let Ok(request) = crate::model_access::sessions::broker("/capabilities") else {
        return false;
    };
    let Ok(response) = request
        .timeout(std::time::Duration::from_secs(2))
        .send()
        .await
    else {
        return false;
    };
    if !response.status().is_success() {
        return false;
    }
    let Ok(value) = response.json::<Value>().await else {
        return false;
    };
    value["openaiCompatible"]["credentialGrants"] == true
        && value["openaiCompatible"]["transports"]
            .as_array()
            .is_some_and(|items| {
                items.contains(&json!("chat")) && items.contains(&json!("responses"))
            })
}

pub(crate) async fn require() -> AppResult<()> {
    if available().await {
        Ok(())
    } else {
        Err(invalid(
            "This instance cannot use compatible endpoints yet. Choose another provider.",
        ))
    }
}

pub(crate) fn transport(config: &Value) -> AppResult<&str> {
    match config["transport"].as_str().unwrap_or("chat") {
        "chat" => Ok("chat"),
        "responses" => Ok("responses"),
        _ => Err(invalid("Choose Chat Completions or Responses.")),
    }
}

pub(crate) fn configured_models(config: &Value) -> AppResult<Vec<Value>> {
    let text = config["models"].as_str().unwrap_or_default();
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<_> = text.split(',').map(str::trim).collect();
    if ids.len() > 500 || ids.iter().any(|id| !valid_model(id)) {
        return Err(invalid(
            "Enter up to 500 exact model IDs, separated by commas.",
        ));
    }
    Ok(ids
        .into_iter()
        .map(|id| json!({"id":id,"name":id}))
        .collect())
}

pub(super) async fn models(state: &AppState, user: Uuid, row: &PgRow) -> AppResult<Vec<Value>> {
    require().await?;
    let config: Value = row.get("public_config");
    let configured = configured_models(&config)?;
    if !configured.is_empty() {
        return Ok(configured);
    }
    let endpoint = config["endpoint"].as_str().unwrap_or_default();
    if !hosted_transport()? {
        return catalog::local_compatible(endpoint).await;
    }
    let key = credentials::for_catalog(state, user, row).await?;
    let response = crate::model_access::sessions::broker("/endpoints/models")?
        .json(&json!({"base_url":endpoint,"credential_grant":key.as_str()}))
        .send()
        .await
        .map_err(|_| unavailable())?;
    if !response.status().is_success() {
        return Err(unavailable());
    }
    let value: Value = response.json().await.map_err(|_| unavailable())?;
    value["models"].as_array().cloned().ok_or_else(unavailable)
}

fn unavailable() -> AppError {
    AppError::Unavailable("The endpoint did not return its models. Check the connection or enter its model IDs in provider settings.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn configured_endpoint_models_and_transport_are_bounded() {
        assert_eq!(transport(&json!({})).unwrap(), "chat");
        assert_eq!(
            transport(&json!({"transport":"responses"})).unwrap(),
            "responses"
        );
        assert!(transport(&json!({"transport":"other"})).is_err());
        assert_eq!(
            configured_models(&json!({"models":"qwen:7b, org/model"}))
                .unwrap()
                .len(),
            2
        );
        assert!(configured_models(&json!({"models":"../metadata"})).is_err());
        assert!(configured_models(&json!({"models":"a,,b"})).is_err());
    }
}
