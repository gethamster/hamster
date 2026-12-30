//! A thread's own Git sign-in on a Git request. It reads its one repository and pushes the
//! thread's branch there; Studio forwards the request with the delivery credential.
use super::*;
use crate::agent_access::{THREAD_GIT_TOKEN_PREFIX, ThreadGit};

pub(super) fn presented(headers: &HeaderMap) -> Option<Result<String, StatusCode>> {
    member::presented_with(headers, THREAD_GIT_TOKEN_PREFIX)
}

/// The sign-in of `token`, for its own repository only.
pub(super) async fn authenticate(
    state: &AppState,
    token: &str,
    target: &Target,
) -> Result<ThreadGit, StatusCode> {
    let thread = crate::agent_access::authenticate_thread_git_token(&state.pool, token)
        .await
        .map_err(unavailable)?
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if target.access == Access::Admin || target.repository.as_ref() != Some(&thread.repository) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(thread)
}
