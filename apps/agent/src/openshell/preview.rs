use super::{
    config::{Config, Context, session_options},
    rpc::Rpc,
};
use adam::{BoxError, BoxStream, SandboxSessionContext};
use bytes::Bytes;
use std::sync::Arc;

/// Identifies a port in the admitted sandbox, never a caller-supplied host.
#[derive(Clone, Debug)]
pub struct Preview {
    /// Canonical OpenShell sandbox name.
    pub name: String,
    /// Immutable gateway-issued sandbox UUID.
    pub sandbox_id: String,
    /// Guest loopback port to forward through the authenticated access service.
    pub port: u16,
}

/// Opens a preview through OpenShell after binding it to the current Studio identity.
/// Callers must drop the returned stream if their local input transport fails.
///
/// # Errors
/// Rejects unauthenticated callers, replaced sandboxes, unsupported templates,
/// invalid ports, failed access checks, and failed protocol exchanges.
pub async fn forward_preview(
    context: &SandboxSessionContext,
    preview: Preview,
    input: BoxStream<'static, Bytes>,
) -> Result<BoxStream<'static, Result<Bytes, BoxError>>, BoxError> {
    if preview.port == 0
        || uuid::Uuid::parse_str(&preview.sandbox_id).is_err()
        || preview.name.is_empty()
        || preview.name.len() > 63
        || !preview
            .name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err("invalid OpenShell preview identity".into());
    }
    let identity = Context::parse(&session_options(context)?)?;
    let mut rpc = Rpc::connect(Arc::new(Config::from_env()?), identity).await?;
    // The access service resolves the durable name binding; a preview cannot choose a runtime.
    rpc.runtime = None;
    let sandbox = rpc
        .find(&preview.name)
        .await?
        .ok_or("OpenShell preview sandbox is absent")?;
    if sandbox
        .spec
        .as_ref()
        .and_then(|spec| spec.template.as_ref())
        .is_some_and(|template| template.image != rpc.config.image)
    {
        rpc.config = Arc::new(rpc.config.for_runtime(super::runtime::Runtime::Docker)?);
    }
    rpc.verify(&sandbox, &preview.name, Some(&preview.sandbox_id))?;
    rpc.sandbox_id = Some(preview.sandbox_id);
    rpc.forward(&preview.name, preview.port, input)
        .await
        .map_err(Into::into)
}
