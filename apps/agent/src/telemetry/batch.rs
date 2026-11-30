//! Bounded asynchronous batching and graceful drain for native telemetry callbacks.
use crate::client::{CapabilityError, StudioClient};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc as std_mpsc,
    },
    time::Duration,
};
use tokio::sync::mpsc;

type ScopeKey = (String, String, String, String, Option<String>);

enum Message {
    Span { client: StudioClient, span: Value },
    Flush { ack: std_mpsc::SyncSender<()> },
}

#[derive(Clone, Copy, Debug)]
pub(super) struct BatchConfig {
    pub(super) capability: &'static str,
    pub(super) capacity: usize,
    pub(super) max_batch_size: usize,
    pub(super) flush_interval: Duration,
    pub(super) request_timeout: Duration,
}

pub(super) struct TelemetryBatcher {
    capability: &'static str,
    sender: mpsc::Sender<Message>,
    pending: Arc<AtomicUsize>,
}

impl TelemetryBatcher {
    pub(super) fn spawn(
        handle: &tokio::runtime::Handle,
        config: BatchConfig,
    ) -> Self {
        let (sender, receiver) = mpsc::channel::<Message>(config.capacity);
        let pending = Arc::new(AtomicUsize::new(0));
        let worker_pending = pending.clone();
        handle.spawn(run_worker(receiver, worker_pending, config));
        Self {
            capability: config.capability,
            sender,
            pending,
        }
    }

    /// Enqueue a span without ever blocking the caller. Returns `false` if dropped.
    pub(super) fn enqueue(&self, client: StudioClient, span: Value) -> bool {
        self.pending.fetch_add(1, Ordering::AcqRel);
        if self
            .sender
            .try_send(Message::Span { client, span })
            .is_err()
        {
            self.pending.fetch_sub(1, Ordering::AcqRel);
            tracing::warn!(
                capability = self.capability,
                "Native telemetry queue full; span dropped"
            );
            return false;
        }
        true
    }

    pub(super) fn pending(&self) -> usize {
        self.pending.load(Ordering::Acquire)
    }

    /// Ask the background worker to flush all buffered spans and wait up to `timeout`.
    #[cfg(test)]
    pub(super) async fn flush_async(&self, timeout: Duration) -> bool {
        let (ack_tx, ack_rx) = std_mpsc::sync_channel::<()>(1);
        if tokio::time::timeout(timeout, self.sender.send(Message::Flush { ack: ack_tx }))
            .await
            .is_err()
        {
            return false;
        }
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            match ack_rx.try_recv() {
                Ok(()) => return true,
                Err(std_mpsc::TryRecvError::Disconnected) => return true,
                Err(std_mpsc::TryRecvError::Empty) => {
                    if tokio::time::Instant::now() >= deadline {
                        return false;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
        }
    }

    /// Synchronous flush for `SpanProcessor::force_flush` / `shutdown_with_timeout`.
    /// Avoids blocking a `CurrentThread` Tokio runtime; uses `block_in_place` on
    /// multi-thread runtimes so the background worker can make progress.
    pub(super) fn flush_blocking(&self, timeout: Duration) -> bool {
        if self.pending() == 0 {
            return true;
        }
        let (ack_tx, ack_rx) = std_mpsc::sync_channel::<()>(1);
        if self
            .sender
            .try_send(Message::Flush { ack: ack_tx })
            .is_err()
        {
            return false;
        }
        let wait = || ack_rx.recv_timeout(timeout).is_ok();
        match tokio::runtime::Handle::try_current() {
            Ok(handle)
                if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread =>
            {
                tokio::task::block_in_place(wait)
            }
            Ok(_) => self.pending() == 0,
            Err(_) => wait(),
        }
    }
}

struct PendingBatch {
    client: StudioClient,
    spans: Vec<Value>,
}

struct BatchBuffer {
    entries: HashMap<ScopeKey, PendingBatch>,
    order: VecDeque<ScopeKey>,
    count: usize,
}

impl BatchBuffer {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            count: 0,
        }
    }

    fn is_empty(&self) -> bool {
        self.count == 0
    }

    fn push(&mut self, client: StudioClient, span: Value) -> ScopeKey {
        let key = client.telemetry_scope_key();
        if let Some(batch) = self.entries.get_mut(&key) {
            batch.spans.push(span);
        } else {
            self.order.push_back(key.clone());
            self.entries.insert(
                key.clone(),
                PendingBatch {
                    client,
                    spans: vec![span],
                },
            );
        }
        self.count += 1;
        key
    }

    fn len_for(&self, key: &ScopeKey) -> usize {
        self.entries.get(key).map_or(0, |b| b.spans.len())
    }

    fn take_key(&mut self, key: &ScopeKey) -> Option<PendingBatch> {
        let batch = self.entries.remove(key)?;
        self.count = self.count.saturating_sub(batch.spans.len());
        self.order.retain(|k| k != key);
        Some(batch)
    }

    fn drain_all(&mut self) -> Vec<PendingBatch> {
        let mut out = Vec::with_capacity(self.entries.len());
        while let Some(key) = self.order.pop_front() {
            if let Some(batch) = self.entries.remove(&key) {
                self.count = self.count.saturating_sub(batch.spans.len());
                out.push(batch);
            }
        }
        out
    }
}

async fn run_worker(
    mut receiver: mpsc::Receiver<Message>,
    pending: Arc<AtomicUsize>,
    config: BatchConfig,
) {
    let mut buffer = BatchBuffer::new();
    let mut batch_supported = true;

    loop {
        let next = if buffer.is_empty() {
            receiver.recv().await
        } else {
            match tokio::time::timeout(config.flush_interval, receiver.recv()).await {
                Ok(msg) => msg,
                Err(_) => {
                    flush_batches(
                        buffer.drain_all(),
                        &pending,
                        config,
                        &mut batch_supported,
                    )
                    .await;
                    continue;
                }
            }
        };

        match next {
            Some(Message::Span { client, span }) => {
                let key = buffer.push(client, span);
                if buffer.len_for(&key) >= config.max_batch_size
                    && let Some(batch) = buffer.take_key(&key)
                {
                    flush_one(batch, &pending, config, &mut batch_supported).await;
                }
                // Coalesce any additional spans already queued in the channel without waiting.
                loop {
                    match receiver.try_recv() {
                        Ok(Message::Span { client, span }) => {
                            let key = buffer.push(client, span);
                            if buffer.len_for(&key) >= config.max_batch_size
                                && let Some(batch) = buffer.take_key(&key)
                            {
                                flush_one(batch, &pending, config, &mut batch_supported).await;
                            }
                        }
                        Ok(Message::Flush { ack }) => {
                            flush_batches(
                                buffer.drain_all(),
                                &pending,
                                config,
                                &mut batch_supported,
                            )
                            .await;
                            let _ = ack.try_send(());
                        }
                        Err(_) => break,
                    }
                }
            }
            Some(Message::Flush { ack }) => {
                while let Ok(msg) = receiver.try_recv() {
                    match msg {
                        Message::Span { client, span } => {
                            buffer.push(client, span);
                        }
                        Message::Flush { ack: extra } => {
                            flush_batches(
                                buffer.drain_all(),
                                &pending,
                                config,
                                &mut batch_supported,
                            )
                            .await;
                            let _ = extra.try_send(());
                        }
                    }
                }
                flush_batches(
                    buffer.drain_all(),
                    &pending,
                    config,
                    &mut batch_supported,
                )
                .await;
                let _ = ack.try_send(());
            }
            None => {
                flush_batches(
                    buffer.drain_all(),
                    &pending,
                    config,
                    &mut batch_supported,
                )
                .await;
                break;
            }
        }
    }
}

async fn flush_batches(
    batches: Vec<PendingBatch>,
    pending: &Arc<AtomicUsize>,
    config: BatchConfig,
    batch_supported: &mut bool,
) {
    for batch in batches {
        flush_one(batch, pending, config, batch_supported).await;
    }
}

async fn flush_one(
    mut batch: PendingBatch,
    pending: &Arc<AtomicUsize>,
    config: BatchConfig,
    batch_supported: &mut bool,
) {
    let total = batch.spans.len();
    if total == 0 {
        return;
    }
    if total == 1 {
        let span = batch.spans.pop().expect("non-empty batch");
        send_single(&batch.client, config, span).await;
        pending.fetch_sub(1, Ordering::AcqRel);
        return;
    }

    if *batch_supported {
        let payload = json!({"spans": batch.spans});
        match tokio::time::timeout(
            config.request_timeout,
            batch.client.execute(config.capability, payload),
        )
        .await
        {
            Ok(Ok(_)) => {
                pending.fetch_sub(total, Ordering::AcqRel);
                return;
            }
            Ok(Err(error))
                if error
                    .downcast_ref::<CapabilityError>()
                    .is_some_and(|e| e.status == reqwest::StatusCode::FORBIDDEN) =>
            {
                // Older Studio (studio-agent-api < 26) only accepts single-span payloads.
                // Downgrade to single-span delivery for this process and replay these spans.
                *batch_supported = false;
                tracing::info!(
                    capability = config.capability,
                    "Studio rejected batched telemetry with 403; falling back to single-span delivery"
                );
            }
            Ok(Err(_)) | Err(_) => {
                tracing::warn!(
                    capability = config.capability,
                    count = total,
                    "Native telemetry batch callback failed"
                );
                pending.fetch_sub(total, Ordering::AcqRel);
                return;
            }
        }
    }

    for span in batch.spans {
        send_single(&batch.client, config, span).await;
        pending.fetch_sub(1, Ordering::AcqRel);
    }
}

async fn send_single(client: &StudioClient, config: BatchConfig, span: Value) {
    if !matches!(
        tokio::time::timeout(
            config.request_timeout,
            client.execute(config.capability, span),
        )
        .await,
        Ok(Ok(_))
    ) {
        tracing::warn!(
            capability = config.capability,
            "Native telemetry callback failed"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use wiremock::{
        Mock, MockServer, Request, Respond, ResponseTemplate,
        matchers::{method, path},
    };

    const OPS_PATH: &str = "/internal/agent/conversations/conversation/operations";

    /// `StudioEnvironment::start` mutates process-wide env vars; serialize tests that use it.
    static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[tokio::test]
    async fn batches_burst_of_spans_off_critical_path_and_flushes_cleanly() {
        let _guard = ENV_LOCK.lock().await;
        let studio = MockServer::start().await;
        let http_calls = Arc::new(AtomicUsize::new(0));
        let received_spans = Arc::new(AtomicUsize::new(0));
        let calls_ref = http_calls.clone();
        let spans_ref = received_spans.clone();

        struct BatchResponder {
            calls: Arc<AtomicUsize>,
            spans: Arc<AtomicUsize>,
        }
        impl Respond for BatchResponder {
            fn respond(&self, request: &Request) -> ResponseTemplate {
                self.calls.fetch_add(1, Ordering::AcqRel);
                let body: Value = serde_json::from_slice(&request.body).unwrap();
                assert_eq!(body["capability"], "telemetry.agent");
                let count = body["arguments"]["spans"]
                    .as_array()
                    .map_or(1, Vec::len);
                self.spans.fetch_add(count, Ordering::AcqRel);
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(15))
                    .set_body_json(json!({"accepted": true}))
            }
        }

        Mock::given(method("POST"))
            .and(path(OPS_PATH))
            .respond_with(BatchResponder {
                calls: calls_ref,
                spans: spans_ref,
            })
            .mount(&studio)
            .await;

        let _env = crate::budgets::smoke::StudioEnvironment::start(&studio.uri()).await;
        let client = StudioClient::for_tests_at(&format!("{}/", studio.uri()));
        let batcher = TelemetryBatcher::spawn(
            &tokio::runtime::Handle::current(),
            BatchConfig {
                capability: "telemetry.agent",
                capacity: 256,
                max_batch_size: 32,
                flush_interval: Duration::from_millis(50),
                request_timeout: Duration::from_secs(5),
            },
        );

        let enqueue_start = std::time::Instant::now();
        for i in 0..64 {
            assert!(batcher.enqueue(client.clone(), json!({"name": format!("span-{i}")})));
        }
        let enqueue_elapsed = enqueue_start.elapsed();
        assert!(
            enqueue_elapsed < Duration::from_millis(50),
            "enqueue must stay off the critical path, took {enqueue_elapsed:?}"
        );

        let flush_start = std::time::Instant::now();
        assert!(batcher.flush_async(Duration::from_secs(5)).await);
        let flush_elapsed = flush_start.elapsed();
        assert_eq!(batcher.pending(), 0);
        assert_eq!(received_spans.load(Ordering::Acquire), 64);
        let after_calls = http_calls.load(Ordering::Acquire);
        assert!(
            after_calls <= 4,
            "64 spans should coalesce into <=4 HTTP batches (target 2), got {after_calls}"
        );

        // Baseline (before): 64 unbatched sequential StudioClient::execute calls to the same HTTP endpoint.
        http_calls.store(0, Ordering::Release);
        received_spans.store(0, Ordering::Release);
        let before_start = std::time::Instant::now();
        for i in 0..64 {
            client
                .execute("telemetry.agent", json!({"name": format!("span-{i}")}))
                .await
                .unwrap();
        }
        let before_elapsed = before_start.elapsed();
        let before_calls = http_calls.load(Ordering::Acquire);
        assert_eq!(before_calls, 64);
        assert_eq!(received_spans.load(Ordering::Acquire), 64);
        assert!(
            flush_elapsed < before_elapsed,
            "batched flush ({flush_elapsed:?}) should be faster than sequential ({before_elapsed:?})"
        );
    }

    #[tokio::test]
    async fn falls_back_to_single_span_when_older_studio_returns_403() {
        let _guard = ENV_LOCK.lock().await;
        let studio = MockServer::start().await;
        let accepted = Arc::new(AtomicUsize::new(0));
        let rejected_batches = Arc::new(AtomicUsize::new(0));

        struct OldStudioResponder {
            accepted: Arc<AtomicUsize>,
            rejected_batches: Arc<AtomicUsize>,
        }
        impl Respond for OldStudioResponder {
            fn respond(&self, request: &Request) -> ResponseTemplate {
                let body: Value = serde_json::from_slice(&request.body).unwrap();
                if body["arguments"].get("spans").is_some() {
                    self.rejected_batches.fetch_add(1, Ordering::AcqRel);
                    return ResponseTemplate::new(403)
                        .set_body_json(json!({"error": "Forbidden"}));
                }
                self.accepted.fetch_add(1, Ordering::AcqRel);
                ResponseTemplate::new(200).set_body_json(json!({"accepted": true}))
            }
        }

        Mock::given(method("POST"))
            .and(path(OPS_PATH))
            .respond_with(OldStudioResponder {
                accepted: accepted.clone(),
                rejected_batches: rejected_batches.clone(),
            })
            .mount(&studio)
            .await;

        let _env = crate::budgets::smoke::StudioEnvironment::start(&studio.uri()).await;
        let client = StudioClient::for_tests_at(&format!("{}/", studio.uri()));
        let batcher = TelemetryBatcher::spawn(
            &tokio::runtime::Handle::current(),
            BatchConfig {
                capability: "telemetry.agent",
                capacity: 64,
                max_batch_size: 16,
                flush_interval: Duration::from_millis(20),
                request_timeout: Duration::from_secs(5),
            },
        );

        for i in 0..3 {
            assert!(batcher.enqueue(client.clone(), json!({"name": format!("s-{i}")})));
        }
        assert!(batcher.flush_async(Duration::from_secs(5)).await);
        // Second burst should go straight to single-span without retrying batch.
        for i in 3..5 {
            assert!(batcher.enqueue(client.clone(), json!({"name": format!("s-{i}")})));
        }
        assert!(batcher.flush_async(Duration::from_secs(5)).await);

        assert_eq!(accepted.load(Ordering::Acquire), 5);
        assert_eq!(rejected_batches.load(Ordering::Acquire), 1);
    }

    #[tokio::test]
    async fn studio_503_unreached_fails_fast_without_ride_through_wait() {
        let _guard = ENV_LOCK.lock().await;
        let studio = MockServer::start().await;
        let http_calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = http_calls.clone();

        Mock::given(method("POST"))
            .and(path(OPS_PATH))
            .respond_with(move |_req: &Request| {
                calls_ref.fetch_add(1, Ordering::AcqRel);
                ResponseTemplate::new(503).set_body_json(json!({
                    "error": "Studio is restarting",
                    "code": system_service_lifecycle::wait::UNREACHED_CODE
                }))
            })
            .mount(&studio)
            .await;

        let _env = crate::budgets::smoke::StudioEnvironment::start(&studio.uri()).await;
        let client = StudioClient::for_tests_at(&format!("{}/", studio.uri()));
        let batcher = TelemetryBatcher::spawn(
            &tokio::runtime::Handle::current(),
            BatchConfig {
                capability: "telemetry.inference",
                capacity: 32,
                max_batch_size: 16,
                flush_interval: Duration::from_millis(20),
                request_timeout: Duration::from_secs(5),
            },
        );

        assert!(batcher.enqueue(client.clone(), json!({"name": "inf-1"})));
        assert!(batcher.enqueue(client, json!({"name": "inf-2"})));
        let started = std::time::Instant::now();
        assert!(batcher.flush_async(Duration::from_secs(2)).await);
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(500),
            "503 unreached must fail fast without ride_through, took {elapsed:?}"
        );
        assert_eq!(batcher.pending(), 0);
        assert_eq!(http_calls.load(Ordering::Acquire), 1);
    }
}
