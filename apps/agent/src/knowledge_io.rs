//! Many knowledge files written to or read from the sandbox at once.
//!
//! Every sandbox file call is its own command in the sandbox: on OpenShell a readiness
//! check, then a process started over the gateway. Chief's first `knowledge_files` call in
//! a conversation wrote each published file twice (the draft tree and `published/`) and
//! read each draft back, one call after another. On Foundry, about 500 files, that took
//! 10.7 s (15 December 2026). The calls are independent, so they run [`CONCURRENCY`] at
//! a time.
use adam::RuntimeSandboxSession;
use bytes::Bytes;
use futures::{StreamExt, TryStreamExt, stream};

/// Sandbox file calls in flight at once: enough to hide the gateway's round trips, few
/// enough that a sandbox never runs more than this many helper processes for one tool call.
pub(crate) const CONCURRENCY: usize = 16;

/// Writes every `(path, text)`; the first failure is returned once the calls in flight end.
pub(crate) async fn write_all(
    sandbox: &dyn RuntimeSandboxSession,
    files: impl IntoIterator<Item = (String, String)>,
) -> anyhow::Result<()> {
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
