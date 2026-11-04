use super::*;
use axum::{body::Body, response::Response};
use futures::stream;
use std::io;

pub(super) async fn download(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, build, digest)): Path<(Uuid, Uuid, String, String)>,
) -> AppResult<Response> {
    if [&build, &digest]
        .iter()
        .any(|value| value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        return Err(AppError::NotFound);
    }
    let client = client_for(&state, &user, org, project)
        .await?
        .ok_or_else(|| {
            AppError::Unavailable("Managed Releases is not configured for this project.".into())
        })?;
    let (upstream, size) = client.artifact(&build, &digest).await?;
    let body = stream::try_unfold((upstream, size), |(mut response, remaining)| async move {
        let chunk = response
            .chunk()
            .await
            .map_err(|_| io::Error::other("Artifact transfer interrupted"))?;
        match chunk {
            Some(chunk) if chunk.len() as u64 <= remaining => {
                let left = remaining - chunk.len() as u64;
                Ok(Some((chunk, (response, left))))
            }
            None if remaining == 0 => Ok(None),
            _ => Err(io::Error::other("Artifact transfer size changed")),
        }
    });
    Response::builder()
        .header("content-type", "application/octet-stream")
        .header("content-length", size)
        .header("x-content-sha256", digest)
        .header("content-disposition", "attachment")
        .header("cache-control", "private, no-store")
        .header("x-content-type-options", "nosniff")
        .body(Body::from_stream(body))
        .map_err(|error| AppError::Internal(error.into()))
}
