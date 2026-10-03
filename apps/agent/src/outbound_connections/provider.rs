use super::*;
use adam::{
    BoxFuture, CompleteAuthorizationRequest, InteractiveAuthorization, StartedAuthorization,
};

pub(super) struct GatedProvider {
    pub client: FoundryClient,
    pub binding_id: String,
    pub scope: String,
    pub owner: String,
    pub ownership: Ownership,
    pub inner: Arc<dyn Authorization>,
}
impl GatedProvider {
    async fn guard(&self, phase: &str) -> Result<Value, ConnectionAuthError> {
        let value = self
            .client
            .execute(
                "outbound.guard",
                json!({"bindingId":self.binding_id,"phase":phase}),
            )
            .await
            .map_err(|_| {
                ConnectionAuthError::failed(
                    self.scope.clone(),
                    Some("This connection's owning permission is no longer available.".into()),
                    Some(false),
                )
            })?;
        if phase == "use" && value["state"] != "approved" {
            return Err(ConnectionAuthError::failed(
                self.scope.clone(),
                Some("The owning connection is not approved.".into()),
                Some(false),
            ));
        }
        Ok(value)
    }
    fn principal(&self, principal: &adam::ConnectionPrincipal) -> Result<(), ConnectionAuthError> {
        match (self.ownership, principal) {
            (Ownership::Personal, adam::ConnectionPrincipal::User { id, issuer, .. })
                if id == &self.owner && issuer.as_deref() == Some("foundry") =>
            {
                Ok(())
            }
            (Ownership::Organization, adam::ConnectionPrincipal::App) => Ok(()),
            _ => Err(ConnectionAuthError::failed(
                self.scope.clone(),
                Some("The credential owner changed.".into()),
                Some(false),
            )),
        }
    }
}
impl Authorization for GatedProvider {
    fn credential_owner(&self) -> CredentialOwner {
        match self.ownership {
            Ownership::Personal => CredentialOwner::User,
            Ownership::Organization => CredentialOwner::App,
        }
    }
    fn get_token(
        &self,
        request: TokenRequest,
    ) -> BoxFuture<'_, Result<TokenResult, ConnectionAuthError>> {
        Box::pin(async move {
            self.principal(&request.principal)?;
            self.guard("use").await?;
            let token = self
                .inner
                .get_token(request)
                .await
                .map_err(|error| safe_broker_error(&self.scope, error))?;
            self.guard("use").await?;
            Ok(token)
        })
    }
    fn evict(&self, request: TokenRequest) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            if self.principal(&request.principal).is_ok() {
                self.inner.evict(request).await;
            }
        })
    }
    fn interactive(&self) -> Option<&dyn InteractiveAuthorization> {
        Some(self)
    }
}
impl InteractiveAuthorization for GatedProvider {
    fn start_authorization(
        &self,
        request: TokenRequest,
        callback_url: String,
    ) -> BoxFuture<'_, Result<StartedAuthorization, ConnectionAuthError>> {
        Box::pin(async move {
            self.principal(&request.principal)?;
            self.guard("prepare").await?;
            let mut started = self
                .inner
                .interactive()
                .ok_or_else(|| ConnectionAuthError::Other("Native OAuth is unavailable.".into()))?
                .start_authorization(request, callback_url.clone())
                .await
                .map_err(|error| safe_broker_error(&self.scope, error))?;
            let original = started.challenge.url.as_deref().ok_or_else(|| {
                ConnectionAuthError::Other(
                    "Native OAuth did not provide its authorization URL.".into(),
                )
            })?;
            let receipt=self.client.execute("outbound.challenge",json!({"bindingId":self.binding_id,"authorizationUrl":original,"callbackUrl":callback_url})).await.map_err(|_|ConnectionAuthError::Other("The owning sign-in challenge could not be captured.".into()))?;
            let gate = receipt["challengeUrl"].as_str().ok_or_else(|| {
                ConnectionAuthError::Other("The owning sign-in action is unavailable.".into())
            })?;
            started.challenge.url = Some(gate.into());
            Ok(started)
        })
    }
    fn complete_authorization(
        &self,
        request: CompleteAuthorizationRequest,
    ) -> BoxFuture<'_, Result<TokenResult, ConnectionAuthError>> {
        Box::pin(async move {
            self.principal(&request.principal)?;
            self.guard("use").await?;
            // Bind callback state exactly to the native journaled attempt before exchange.
            let expected = request
                .resume
                .as_ref()
                .and_then(|r| r["state"].as_str())
                .filter(|s| !s.is_empty());
            if expected.is_none()
                || expected != request.callback.params.get("state").map(String::as_str)
            {
                return Err(ConnectionAuthError::failed(
                    self.scope.clone(),
                    Some("The OAuth callback does not match its pending attempt.".into()),
                    Some(false),
                ));
            }
            let eviction = TokenRequest {
                principal: request.principal.clone(),
                connection: request.connection.clone(),
            };
            let token = self
                .inner
                .interactive()
                .ok_or_else(|| ConnectionAuthError::Other("Native OAuth is unavailable.".into()))?
                .complete_authorization(request)
                .await
                .map_err(|error| safe_broker_error(&self.scope, error))?;
            if let Err(error) = self.guard("use").await {
                self.inner.evict(eviction).await;
                return Err(error);
            }
            Ok(token)
        })
    }
}

// Provider bodies, OAuth state/codes and exchange URLs must not become model-visible errors.
pub(super) fn safe_broker_error(scope: &str, error: ConnectionAuthError) -> ConnectionAuthError {
    match error {
        ConnectionAuthError::Required(_) => ConnectionAuthError::required(scope),
        ConnectionAuthError::Failed(failure) => {
            let reason = failure
                .reason
                .as_deref()
                .filter(|reason| {
                    matches!(
                        *reason,
                        "discovery_failed"
                            | "registration_failed"
                            | "invalid_grant"
                            | "unknown_state"
                            | "authorization_expired"
                            | "provider_error"
                            | "vault_error"
                            | "authorization_pending"
                            | "access_denied"
                            | "authorization_failed"
                    )
                })
                .unwrap_or("authorization_failed");
            ConnectionAuthError::failed(scope, Some(reason.into()), Some(failure.retryable))
        }
        ConnectionAuthError::Other(_) => {
            ConnectionAuthError::failed(scope, Some("authorization_failed".into()), Some(false))
        }
    }
}
