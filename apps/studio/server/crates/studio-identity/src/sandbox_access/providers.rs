use super::*;
use bytes::{Buf, BufMut};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use system_provider_library::{Resolved, wire};
use tonic::codec::{Codec, DecodeBuf, Decoder, EncodeBuf, Encoder};

#[derive(Default)]
struct RawCodec;
struct RawEncoder;
struct RawDecoder;
impl Codec for RawCodec {
    type Encode = Vec<u8>;
    type Decode = Vec<u8>;
    type Encoder = RawEncoder;
    type Decoder = RawDecoder;
    fn encoder(&mut self) -> RawEncoder {
        RawEncoder
    }
    fn decoder(&mut self) -> RawDecoder {
        RawDecoder
    }
}
impl Encoder for RawEncoder {
    type Item = Vec<u8>;
    type Error = tonic::Status;
    fn encode(&mut self, item: Vec<u8>, dst: &mut EncodeBuf<'_>) -> Result<(), Self::Error> {
        dst.put_slice(&item);
        Ok(())
    }
}
impl Decoder for RawDecoder {
    type Item = Vec<u8>;
    type Error = tonic::Status;
    fn decode(&mut self, src: &mut DecodeBuf<'_>) -> Result<Option<Vec<u8>>, Self::Error> {
        if src.remaining() > 131_072 {
            return Err(tonic::Status::resource_exhausted(
                "Provider response exceeds limit",
            ));
        }
        Ok(Some(src.copy_to_bytes(src.remaining()).to_vec()))
    }
}
impl SandboxAccess {
    async fn provider_rpc(
        &self,
        method: &'static str,
        request_name: &str,
        response_name: &str,
        mut body: Value,
        nonce: &str,
        member: Uuid,
        organization: Uuid,
    ) -> Result<Value, Error> {
        let digest = Sha256::digest(format!("{nonce}:{method}"));
        let operation = Uuid::from_slice(&digest[..16]).map_err(|_| Error::NotConfigured)?;
        body["workspaceScope"] = json!({"workspace":self.workspace});
        if !matches!(method, "GetProviderProfile" | "GetProviderRefreshStatus") {
            body["requestId"] = json!(operation);
        }
        let data = wire::encode(request_name, &body).map_err(|_| Error::NotConfigured)?;
        let identity = super::service_identity(&self.identity_file)?;
        let mut request = Request::new(data);
        for (key, value) in [
            (
                "authorization",
                format!(
                    "Bearer {}",
                    identity.bearer().await.map_err(|_| Error::Unavailable)?
                ),
            ),
            ("x-studio-actor-id", member.to_string()),
            ("x-studio-organization-id", organization.to_string()),
            ("x-studio-conversation-id", organization.to_string()),
            ("x-studio-operation-id", operation.to_string()),
        ] {
            let mut value: tonic::metadata::MetadataValue<_> =
                value.parse().map_err(|_| Error::Unavailable)?;
            value.set_sensitive(true);
            request.metadata_mut().insert(key, value);
        }
        if let Some(runtime) = self.runtime {
            request.metadata_mut().insert(
                "x-openshell-runtime",
                runtime.parse().map_err(|_| Error::NotConfigured)?,
            );
        }
        let mut client = self.connected().await?;
        let path = http::uri::PathAndQuery::try_from(format!("/openshell.v1.OpenShell/{method}"))
            .map_err(|_| Error::NotConfigured)?;
        let response = client
            .unary(request, path, RawCodec)
            .await
            .map_err(|status| Error::Status(status.code()))?;
        wire::decode(response_name, &response.into_inner()).map_err(|_| Error::Unavailable)
    }

    /// Create an exact library profile, then store credentials and refresh material at the gateway.
    pub async fn connect_provider(
        &self,
        name: &str,
        resolved: &Resolved,
        credentials: BTreeMap<String, String>,
        material: BTreeMap<String, String>,
        expires_at: Option<i64>,
        revision: i64,
        member: Uuid,
        organization: Uuid,
    ) -> Result<(), Error> {
        if self.dual && self.runtime.is_none() {
            self.for_runtime("docker")
                .connect_provider_one(
                    name,
                    resolved,
                    credentials.clone(),
                    material,
                    expires_at,
                    revision,
                    member,
                    organization,
                )
                .await?;
            let standard = standard_profile(resolved)?;
            let references = credentials
                .into_keys()
                .map(|key| (key, "openshell:shared-credential".to_owned()))
                .collect();
            return self
                .for_runtime("standard")
                .connect_provider_one(
                    name,
                    &standard,
                    references,
                    BTreeMap::new(),
                    None,
                    revision,
                    member,
                    organization,
                )
                .await;
        }
        self.connect_provider_one(
            name,
            resolved,
            credentials,
            material,
            expires_at,
            revision,
            member,
            organization,
        )
        .await
    }

    /// Bring a stored model profile to its current library recipe while leaving its
    /// credential in place. It never imports a profile and never changes a current one.
    pub async fn ensure_current_model_profile(
        &self,
        resolved: &Resolved,
        actor: Uuid,
        organization: Uuid,
    ) -> Result<(), Error> {
        let library = resolved.profile["annotations"]["system.library"]
            .as_str()
            .ok_or(Error::NotConfigured)?;
        if !system_provider_library::FIXED_MODEL_HOSTS.contains(&library) {
            return Err(Error::NotConfigured);
        }
        let id = resolved.profile["id"]
            .as_str()
            .ok_or(Error::NotConfigured)?;
        self.ensure_stored_profile(
            resolved,
            &format!("{id}:current-recipe"),
            actor,
            organization,
        )
        .await
    }

    /// Update the repository's environment alias while leaving its credential in place.
    pub async fn ensure_our_git_profile(
        &self,
        resolved: &Resolved,
        actor: Uuid,
        organization: Uuid,
    ) -> Result<(), Error> {
        if resolved.profile["annotations"]["system.library"] != "our-git" {
            return Err(Error::NotConfigured);
        }
        let id = resolved.profile["id"]
            .as_str()
            .ok_or(Error::NotConfigured)?;
        let nonce = format!("{id}:our-git-environment-alias");
        self.ensure_stored_profile(resolved, &nonce, actor, organization)
            .await
    }

    /// Check an existing profile on every runtime this installation serves.
    async fn ensure_stored_profile(
        &self,
        resolved: &Resolved,
        nonce: &str,
        actor: Uuid,
        organization: Uuid,
    ) -> Result<(), Error> {
        if self.dual && self.runtime.is_none() {
            self.for_runtime("docker")
                .ensure_library_profile(resolved, nonce, actor, organization, false)
                .await?;
            let standard = standard_profile(resolved)?;
            return self
                .for_runtime("standard")
                .ensure_library_profile(&standard, nonce, actor, organization, false)
                .await;
        }
        self.ensure_library_profile(resolved, nonce, actor, organization, false)
            .await
    }

    async fn ensure_library_profile(
        &self,
        resolved: &Resolved,
        nonce: &str,
        member: Uuid,
        organization: Uuid,
        allow_import: bool,
    ) -> Result<(), Error> {
        let profile = resolved.profile["id"]
            .as_str()
            .ok_or(Error::NotConfigured)?;
        match self
            .provider_rpc(
                "GetProviderProfile",
                "GetProviderProfileRequest",
                "ProviderProfileResponse",
                json!({"id":profile}),
                nonce,
                member,
                organization,
            )
            .await
        {
            Ok(mut existing) => {
                let version = existing["profile"]["resourceVersion"].as_u64().or_else(|| {
                    existing["profile"]["resourceVersion"]
                        .as_str()?
                        .parse()
                        .ok()
                });
                if let Some(object) = existing["profile"].as_object_mut() {
                    for key in ["resourceVersion", "source", "scope"] {
                        object.remove(key);
                    }
                }
                let bytes = wire::encode("ProviderProfile", &existing["profile"])
                    .map_err(|_| Error::Unavailable)?;
                if existing["profile"]["annotations"]["system.provider-execution-scope"]
                    .as_str()
                    .unwrap_or("process")
                    != resolved.execution_scope.as_str()
                {
                    return Err(Error::ExecutionScopeMismatch);
                }
                let repository_refresh =
                    !allow_import && resolved.profile["annotations"]["system.library"] == "our-git";
                let configuration_changed = repository_refresh
                    && existing["profile"]["annotations"]["system.config"]
                        != resolved.profile["annotations"]["system.config"];
                let mut existing_annotations = existing["profile"]["annotations"].clone();
                let mut desired_annotations = resolved.profile["annotations"].clone();
                if repository_refresh {
                    // Access checks the desired configuration against Studio's
                    // current enrollment before forwarding the versioned update.
                    // Keep every other identity and execution-scope annotation.
                    for annotations in [&mut existing_annotations, &mut desired_annotations] {
                        if let Some(annotations) = annotations.as_object_mut() {
                            annotations.remove("system.config");
                        }
                    }
                }
                if existing["profile"]["id"] != profile
                    || existing_annotations != desired_annotations
                {
                    return Err(Error::NotConfigured);
                }
                if wire::is_previous_profile(&bytes, resolved.execution_scope)
                    .map_err(|_| Error::Unavailable)?
                    || configuration_changed
                {
                    let version = version
                        .filter(|version| *version > 0)
                        .ok_or(Error::Unavailable)?;
                    let result = self.provider_rpc(
                        "UpdateProviderProfiles", "UpdateProviderProfilesRequest",
                        "UpdateProviderProfilesResponse",
                        json!({"id":profile,"expectedResourceVersion":version,"profile":{"profile":resolved.profile}}),
                        &format!("{nonce}:{version}"), member, organization,
                    ).await?;
                    if result["updated"] != true {
                        return Err(Error::Unavailable);
                    }
                    if !allow_import
                        && resolved.profile["annotations"]["system.library"] == "our-git"
                    {
                        // The approved system lookup rekeys the retained token inside Access.
                        self.provider_rpc(
                            "GetProviderProfile",
                            "GetProviderProfileRequest",
                            "ProviderProfileResponse",
                            json!({"id":profile}),
                            nonce,
                            member,
                            organization,
                        )
                        .await?;
                    }
                } else {
                    wire::validate_profile_for_reach(
                        &bytes,
                        resolved.execution_scope,
                        resolved.endpoint_reach,
                    )
                    .map_err(|_| Error::Unavailable)?;
                }
            }
            Err(Error::Status(tonic::Code::NotFound)) if allow_import => {
                let result = self
                    .provider_rpc(
                        "ImportProviderProfiles",
                        "ImportProviderProfilesRequest",
                        "ImportProviderProfilesResponse",
                        json!({"profiles":[{"profile":resolved.profile}]}),
                        nonce,
                        member,
                        organization,
                    )
                    .await?;
                if result["imported"] != true {
                    return self
                        .confirm_refused_import(resolved, &result, nonce, member, organization)
                        .await;
                }
            }
            Err(error) => return Err(error),
        }
        Ok(())
    }

    /// The gateway answered an import without `imported`. It refuses an id it
    /// already stores with a diagnostic, so a profile that is now visible (for
    /// example one a concurrent save imported) is success. Otherwise log the
    /// gateway's diagnostics, which name the reason, and report the refusal.
    async fn confirm_refused_import(
        &self,
        resolved: &Resolved,
        result: &Value,
        nonce: &str,
        member: Uuid,
        organization: Uuid,
    ) -> Result<(), Error> {
        let profile = resolved.profile["id"]
            .as_str()
            .ok_or(Error::NotConfigured)?;
        let stored = match self
            .provider_rpc(
                "GetProviderProfile",
                "GetProviderProfileRequest",
                "ProviderProfileResponse",
                json!({"id":profile}),
                nonce,
                member,
                organization,
            )
            .await
        {
            Ok(existing) => Some(existing),
            Err(Error::Status(tonic::Code::NotFound)) => None,
            Err(error) => return Err(error),
        };
        refused_import_outcome(
            profile,
            resolved.execution_scope.as_str(),
            result,
            stored.as_ref(),
        )
    }

    async fn connect_provider_one(
        &self,
        name: &str,
        resolved: &Resolved,
        credentials: BTreeMap<String, String>,
        material: BTreeMap<String, String>,
        expires_at: Option<i64>,
        revision: i64,
        member: Uuid,
        organization: Uuid,
    ) -> Result<(), Error> {
        let fingerprint = Sha256::digest(
            serde_json::to_vec(&(&resolved.profile, &resolved.config, &credentials, &material))
                .map_err(|_| Error::NotConfigured)?,
        );
        let nonce = format!("{name}:{revision}:{}", hex::encode(fingerprint));
        self.ensure_library_profile(resolved, &nonce, member, organization, true)
            .await?;
        let profile = resolved.profile["id"]
            .as_str()
            .ok_or(Error::NotConfigured)?;
        let unmanaged_expiry = material.is_empty().then_some(expires_at).flatten();
        if unmanaged_expiry.is_some()
            && let Some(refresh) = &resolved.refresh
        {
            match self
                .provider_rpc(
                    "DeleteProviderRefresh",
                    "DeleteProviderRefreshRequest",
                    "DeleteProviderRefreshResponse",
                    json!({"provider":name,"credentialKey":refresh.credential,"allowMissing":true}),
                    &nonce,
                    member,
                    organization,
                )
                .await
            {
                Ok(_) | Err(Error::Status(tonic::Code::NotFound)) => {}
                Err(error) => return Err(error),
            }
        }
        let expirations = unmanaged_expiry
            .map(|expiry| {
                let timestamp = chrono::DateTime::from_timestamp(expiry, 0)
                    .ok_or(Error::NotConfigured)?
                    .to_rfc3339();
                Ok::<_, Error>(
                    credentials
                        .keys()
                        .map(|key| (key.clone(), json!(timestamp)))
                        .collect::<serde_json::Map<_, _>>(),
                )
            })
            .transpose()?;
        let provider = json!({"metadata":{"name":name},"type":profile,"profileWorkspace":self.workspace,"credentials":credentials,"config":resolved.config});
        let update = |mut provider: Value| {
            provider["type"] = json!("");
            let mut body = json!({"provider":provider});
            if let Some(expirations) = &expirations {
                body["credentialExpirationTimes"] = json!(expirations);
            }
            body
        };
        match self
            .provider_rpc(
                "CreateProvider",
                "CreateProviderRequest",
                "ProviderResponse",
                json!({"provider":provider}),
                &nonce,
                member,
                organization,
            )
            .await
        {
            Ok(_) => {
                if expirations.is_some() {
                    self.provider_rpc(
                        "UpdateProvider",
                        "UpdateProviderRequest",
                        "ProviderResponse",
                        update(provider.clone()),
                        &nonce,
                        member,
                        organization,
                    )
                    .await?;
                }
            }
            Err(Error::Status(tonic::Code::AlreadyExists)) => {
                self.provider_rpc(
                    "UpdateProvider",
                    "UpdateProviderRequest",
                    "ProviderResponse",
                    update(provider),
                    &nonce,
                    member,
                    organization,
                )
                .await?;
            }
            Err(error) => return Err(error),
        }
        if let Some(refresh) = resolved.refresh.as_ref().filter(|_| !material.is_empty()) {
            let mut input = json!({"provider":name,"credentialKey":refresh.credential,"strategy":refresh.strategy,"material":material,"secretMaterialKeys":refresh.material});
            if let Some(expiry) = expires_at {
                input["expirationTime"] = json!(
                    chrono::DateTime::from_timestamp(expiry, 0)
                        .ok_or(Error::NotConfigured)?
                        .to_rfc3339()
                );
            }
            self.provider_rpc(
                "ConfigureProviderRefresh",
                "ConfigureProviderRefreshRequest",
                "ConfigureProviderRefreshResponse",
                input,
                &nonce,
                member,
                organization,
            )
            .await?;
            if expires_at.is_none_or(|expiry| expiry <= chrono::Utc::now().timestamp()) {
                self.provider_rpc(
                    "RotateProviderCredential",
                    "RotateProviderCredentialRequest",
                    "RotateProviderCredentialResponse",
                    json!({"provider":name,"credentialKey":refresh.credential}),
                    &nonce,
                    member,
                    organization,
                )
                .await?;
            }
        }
        Ok(())
    }

    pub async fn revoke_provider(
        &self,
        name: &str,
        profile: &str,
        revision: i64,
        member: Uuid,
        organization: Uuid,
    ) -> Result<(), Error> {
        if self.dual && self.runtime.is_none() {
            // The normal gateway holds only a reference that resolves through the
            // primary. Remove it first: while a normal sandbox still holds it, OpenShell
            // refuses, and the primary keeps the credential that sandbox needs to start.
            // Hosted, 27 Nov 2026: the primary went first, and a team workspace could
            // not start for four days.
            self.for_runtime("standard")
                .revoke_provider_one(name, profile, revision, member, organization)
                .await?;
            return self
                .for_runtime("docker")
                .revoke_provider_one(name, profile, revision, member, organization)
                .await;
        }
        self.revoke_provider_one(name, profile, revision, member, organization)
            .await
    }

    async fn revoke_provider_one(
        &self,
        name: &str,
        profile: &str,
        revision: i64,
        member: Uuid,
        organization: Uuid,
    ) -> Result<(), Error> {
        let nonce = format!("{name}:{revision}:revoke");
        self.delete(name, member, organization).await?;
        self.provider_rpc(
            "DeleteProviderProfile",
            "DeleteProviderProfileRequest",
            "DeleteProviderProfileResponse",
            json!({"id":profile,"allowMissing":true}),
            &nonce,
            member,
            organization,
        )
        .await?;
        Ok(())
    }
}

fn standard_profile(resolved: &Resolved) -> Result<Resolved, Error> {
    let annotations = &resolved.profile["annotations"];
    let library = annotations["system.library"]
        .as_str()
        .ok_or(Error::NotConfigured)?;
    let method = annotations["system.method"]
        .as_str()
        .ok_or(Error::NotConfigured)?;
    let public = serde_json::from_str(
        annotations["system.config"]
            .as_str()
            .ok_or(Error::NotConfigured)?,
    )
    .map_err(|_| Error::NotConfigured)?;
    let connection = resolved.profile["id"]
        .as_str()
        .and_then(system_provider_library::profile_id)
        .ok_or(Error::NotConfigured)?;
    system_provider_library::resolve_for_reach(
        library,
        method,
        connection,
        &public,
        system_provider_library::ExecutionScope::Process,
        resolved.endpoint_reach,
    )
    .map_err(|_| Error::NotConfigured)
}

/// Decides a refused import from the profile the gateway shows afterwards.
fn refused_import_outcome(
    profile: &str,
    scope: &str,
    result: &Value,
    stored: Option<&Value>,
) -> Result<(), Error> {
    match stored {
        Some(existing) if existing["profile"]["id"] == profile => {
            let stored_scope =
                existing["profile"]["annotations"]["system.provider-execution-scope"]
                    .as_str()
                    .unwrap_or("process");
            if stored_scope == scope {
                Ok(())
            } else {
                Err(Error::ExecutionScopeMismatch)
            }
        }
        _ => {
            // Diagnostics describe the profile definition, never credentials.
            tracing::warn!(
                %profile,
                diagnostics = %result["diagnostics"],
                "sandbox gateway refused the provider profile"
            );
            Err(Error::ProfileRefused)
        }
    }
}

#[cfg(test)]
#[path = "dual_tests.rs"]
mod dual_tests;

#[cfg(test)]
mod refused_import_tests {
    use super::*;

    const ID: &str = "connection-0123456789abcdef0123456789abcdef";

    fn stored(scope: Option<&str>) -> Value {
        let mut annotations = json!({});
        if let Some(scope) = scope {
            annotations["system.provider-execution-scope"] = json!(scope);
        }
        json!({"profile":{"id":ID,"annotations":annotations}})
    }

    #[test]
    fn a_profile_the_gateway_already_stores_is_success() {
        let refused = json!({"diagnostics":[{"message":"already exists"}]});
        assert!(refused_import_outcome(ID, "process", &refused, Some(&stored(None))).is_ok());
        assert!(
            refused_import_outcome(ID, "sandbox", &refused, Some(&stored(Some("sandbox")))).is_ok()
        );
    }

    #[test]
    fn a_stored_profile_in_another_scope_is_a_mismatch() {
        let outcome = refused_import_outcome(ID, "sandbox", &json!({}), Some(&stored(None)));
        assert!(matches!(outcome, Err(Error::ExecutionScopeMismatch)));
    }

    #[test]
    fn a_missing_profile_is_a_refusal_not_an_outage() {
        let outcome = refused_import_outcome(ID, "process", &json!({}), None);
        assert!(matches!(outcome, Err(Error::ProfileRefused)));
        let other = json!({"profile":{"id":"connection-other"}});
        let outcome = refused_import_outcome(ID, "process", &json!({}), Some(&other));
        assert!(matches!(outcome, Err(Error::ProfileRefused)));
    }
}

#[cfg(test)]
mod runtime_tests {
    use super::*;

    #[test]
    fn standard_profiles_restore_process_scoped_binary_permissions() {
        let id = "0123456789abcdef0123456789abcdef";
        let source = system_provider_library::resolve_for_scope(
            "openai",
            "api-key",
            id,
            &BTreeMap::new(),
            system_provider_library::ExecutionScope::Sandbox,
        )
        .expect("source recipe");
        let normal = standard_profile(&source).expect("normal recipe");
        assert_eq!(
            normal.execution_scope,
            system_provider_library::ExecutionScope::Process
        );
        assert_eq!(
            normal.profile["binaries"],
            json!([{"path":"/usr/local/bin/system-agent"}])
        );
        assert_eq!(normal.profile["id"], source.profile["id"]);
        assert_eq!(normal.credentials, source.credentials);
        assert!(
            normal.profile["annotations"]
                .get("system.provider-execution-scope")
                .is_none()
        );
    }
}
