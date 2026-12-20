//! Batch reads and writes for conversation-private drafts only.
use adam::RuntimeSandboxSession;
use bytes::Bytes;
use futures::{StreamExt, TryStreamExt, stream};

/// Sandbox file calls in flight at once: enough to hide the gateway's round trips, few
/// enough that a sandbox never runs more than this many helper processes for one tool call.
/// Started low; raise it only with a Foundry measurement after release.
pub(crate) const CONCURRENCY: usize = 8;

/// Writes every `(path, text)`; each path once.
///
/// The first failure is returned at once and the writes still in flight are dropped, so on
/// error the tree can be partly written. Draft restoration saves the working copy's state file
/// only after this succeeds, so a retry rewrites every restored file.
pub(crate) async fn write_all(
    sandbox: &dyn RuntimeSandboxSession,
    files: impl IntoIterator<Item = (String, String)>,
) -> anyhow::Result<()> {
    let files: Vec<(String, String)> = files.into_iter().collect();
    debug_assert!(
        files
            .iter()
            .map(|(path, _)| path)
            .collect::<std::collections::HashSet<_>>()
            .len()
            == files.len(),
        "write_all writes each path once; two writes to one path race"
    );
    // Built before the stream, so no closure that borrows the sandbox is held across an
    // await: the tool's future must stay `Send` for every lifetime.
    let calls: Vec<_> = files
        .into_iter()
        .map(|(path, text)| async move {
            sandbox
                .write_text_file(&path, text)
                .await
                .map_err(|e| anyhow::anyhow!(e.to_string()))
        })
        .collect();
    stream::iter(calls)
        .buffer_unordered(CONCURRENCY)
        .try_collect::<()>()
        .await
}

/// Reads every path, in the order given; `None` for a file that does not exist.
pub(crate) async fn read_all(
    sandbox: &dyn RuntimeSandboxSession,
    paths: impl IntoIterator<Item = String>,
) -> anyhow::Result<Vec<Option<Bytes>>> {
    let calls: Vec<_> = paths
        .into_iter()
        .map(|path| async move {
            sandbox
                .read_binary_file(&path)
                .await
                .map_err(|e| anyhow::anyhow!(e.to_string()))
        })
        .collect();
    stream::iter(calls)
        .buffered(CONCURRENCY)
        .try_collect()
        .await
}
