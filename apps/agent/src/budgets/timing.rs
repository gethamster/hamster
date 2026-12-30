//! Timing at the native model boundary; it records no request content. Stream readiness is
//! not a wire-byte probe. Like the budgeted path, it names earlier-turn files instead of
//! resending them (`super::earlier_files_as_names`), so both paths send the same history.
use adam::model::{
    LanguageModel, ModelRequest, ModelResult, ModelStream, ModelStreamPart, SharedModel,
};
use adam::{CancelToken, context::ContextReaderExt};
use futures::StreamExt;
use std::{sync::Arc, time::Instant};

/// The timing-only path preserves the selected adapter and performs no admission RPCs.
pub(super) fn wrap(inner: SharedModel) -> SharedModel {
    Arc::new(TimingModel { inner })
}

struct TimingModel {
    inner: SharedModel,
}

impl LanguageModel for TimingModel {
    fn provider(&self) -> &str {
        self.inner.provider()
    }
    fn model_id(&self) -> &str {
        self.inner.model_id()
    }
    fn is_mock(&self) -> bool {
        self.inner.is_mock()
    }
    fn verified_terminal_usage(&self, part: &ModelStreamPart) -> Option<adam::model::ModelUsage> {
        self.inner.verified_terminal_usage(part)
    }
    fn supports_strict_token_budget(&self) -> bool {
        self.inner.supports_strict_token_budget()
    }
    fn count_input_tokens(
        &self,
        mut request: ModelRequest,
    ) -> adam::BoxFuture<'_, ModelResult<u64>> {
        super::earlier_files_as_names(&mut request);
        super::confine_model(&mut request, self.inner.provider());
        Box::pin(async move {
            self.inner
                .count_input_tokens(request)
                .await
                .map_err(crate::model_answer::plain)
        })
    }
    fn stream(&self, mut request: ModelRequest) -> adam::BoxFuture<'_, ModelResult<ModelStream>> {
        super::earlier_files_as_names(&mut request);
        let confined = super::confine_model(&mut request, self.inner.provider());
        let stopped = super::stuck::check(&mut request);
        Box::pin(async move {
            if let Some(stopped) = stopped {
                return stopped;
            }
            let mut call = Call::start(self.provider(), self.model_id(), request.abort.clone());
            call.dispatch("model_dispatch");
            let observation =
                crate::telemetry::inference::Observation::current(self.provider(), self.model_id());
            let result = crate::model_answer::kept(self.inner.stream(request).await);
            call.open(result)
                .map(|stream| super::confined_stream(observation.stream(stream), confined))
        })
    }
    fn stream_with_output_token_ceiling(
        &self,
        mut request: ModelRequest,
        ceiling: u64,
    ) -> adam::BoxFuture<'_, ModelResult<ModelStream>> {
        super::earlier_files_as_names(&mut request);
        let confined = super::confine_model(&mut request, self.inner.provider());
        let stopped = super::stuck::check(&mut request);
        Box::pin(async move {
            if let Some(stopped) = stopped {
                return stopped;
            }
            let mut call = Call::start(self.provider(), self.model_id(), request.abort.clone());
            call.dispatch("model_dispatch");
            let observation =
                crate::telemetry::inference::Observation::current(self.provider(), self.model_id());
            let result = self
                .inner
                .stream_with_output_token_ceiling(request, ceiling)
                .await;
            call.open(crate::model_answer::kept(result))
                .map(|stream| super::confined_stream(observation.stream(stream), confined))
        })
    }
}

pub(super) struct Call {
    started: Instant,
    dispatched: Option<Instant>,
    session: String,
    turn: String,
    id: String,
    provider: String,
    model: String,
    abort: Option<CancelToken>,
    first_event: bool,
    first_output: bool,
    first_text: bool,
    ended: bool,
    #[cfg(test)]
    phases: std::sync::Arc<std::sync::Mutex<Vec<&'static str>>>,
}

impl Call {
    pub(super) fn start(provider: &str, model: &str, abort: Option<CancelToken>) -> Self {
        let (session, turn) = adam::context::load_context()
            .ok()
            .and_then(|context| {
                let guard = context.lock();
                let session = guard.get(&adam::context::keys::SESSION_KEY)?;
                Some((session.session_id.clone(), session.turn.id.clone()))
            })
            .unwrap_or_default();
        let value = Self {
            started: Instant::now(),
            dispatched: None,
            session,
            turn,
            id: uuid::Uuid::new_v4().to_string(),
            provider: provider.into(),
            model: model.into(),
            abort,
            first_event: false,
            first_output: false,
            first_text: false,
            ended: false,
            #[cfg(test)]
            phases: Default::default(),
        };
        value.emit("model_setup_started");
        value
    }

    fn emit(&self, phase: &'static str) {
        tracing::info!(target: "system_timing",
            session_id = %self.session, turn_id = %self.turn, model_call_id = %self.id,
            provider = %self.provider, model_id = %self.model, phase,
            elapsed_ms = self.started.elapsed().as_secs_f64() * 1000.0,
            request_elapsed_ms = self.dispatched.map(|at| at.elapsed().as_secs_f64() * 1000.0),
            "model timing");
        #[cfg(test)]
        self.phases.lock().unwrap().push(phase);
    }

    pub(super) fn dispatch(&mut self, phase: &'static str) {
        self.dispatched = Some(Instant::now());
        self.emit(phase);
    }

    pub(super) fn finish(&mut self, phase: &'static str) {
        if !self.ended {
            self.ended = true;
            self.emit(phase);
        }
    }

    fn observe(&mut self, part: &ModelResult<ModelStreamPart>) {
        if !self.first_event {
            self.first_event = true;
            self.emit("first_model_event");
        }
        match part {
            Ok(ModelStreamPart::TextDelta { delta, .. }) if !delta.is_empty() => {
                if !self.first_output {
                    self.first_output = true;
                    self.emit("first_output");
                }
                if !self.first_text {
                    self.first_text = true;
                    self.emit("first_text");
                }
            }
            Ok(ModelStreamPart::ReasoningDelta { delta, .. }) if !delta.is_empty() => {
                if !self.first_output {
                    self.first_output = true;
                    self.emit("first_output");
                }
            }
            Ok(ModelStreamPart::Finish { finish_reason, .. }) => {
                self.finish(if *finish_reason == adam::model::FinishReason::Error {
                    "model_failed"
                } else {
                    "model_completed"
                })
            }
            Ok(ModelStreamPart::Error { .. }) => self.emit("model_error_event"),
            Err(adam::model::ModelError::Aborted) => self.finish("model_cancelled"),
            Err(_) => self.finish("model_failed"),
            _ => {}
        }
    }

    pub(super) fn open(mut self, result: ModelResult<ModelStream>) -> ModelResult<ModelStream> {
        let stream = match result {
            Ok(stream) => stream,
            Err(error) => {
                self.finish(if matches!(error, adam::model::ModelError::Aborted) {
                    "model_cancelled"
                } else {
                    "model_failed"
                });
                return Err(error);
            }
        };
        self.emit("stream_ready");
        Ok(Box::pin(futures::stream::unfold(
            (stream, self),
            |(mut stream, mut timing)| async move {
                match stream.next().await {
                    Some(part) => {
                        timing.observe(&part);
                        Some((part, (stream, timing)))
                    }
                    None => {
                        timing.finish("model_incomplete");
                        None
                    }
                }
            },
        )))
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        let phase = if self.abort.as_ref().is_some_and(CancelToken::is_cancelled) {
            "model_cancelled"
        } else if self.dispatched.is_some() {
            "model_incomplete"
        } else {
            "model_setup_failed"
        };
        self.finish(phase);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn timing_only_forwards_calls_and_strict_methods_without_budget_authority() {
        use std::sync::atomic::{AtomicU64, Ordering};
        struct Fixture(Arc<AtomicU64>);
        impl LanguageModel for Fixture {
            fn provider(&self) -> &str {
                "no-authority-fixture"
            }
            fn model_id(&self) -> &str {
                "unchanged"
            }
            fn is_mock(&self) -> bool {
                true
            }
            fn supports_strict_token_budget(&self) -> bool {
                true
            }
            fn count_input_tokens(&self, _: ModelRequest) -> adam::BoxFuture<'_, ModelResult<u64>> {
                Box::pin(async { Ok(42) })
            }
            fn verified_terminal_usage(
                &self,
                _: &ModelStreamPart,
            ) -> Option<adam::model::ModelUsage> {
                Some(adam::model::ModelUsage {
                    input_tokens: 42,
                    ..Default::default()
                })
            }
            fn stream(
                &self,
                request: ModelRequest,
            ) -> adam::BoxFuture<'_, ModelResult<ModelStream>> {
                assert_eq!(request.max_output_tokens, Some(17));
                self.0.fetch_add(1, Ordering::SeqCst);
                Box::pin(async {
                    Ok(Box::pin(futures::stream::iter([Ok(ModelStreamPart::Finish {
                        finish_reason: adam::model::FinishReason::Stop,
                        usage: Default::default(),
                        provider_metadata: None,
                    })])) as ModelStream)
                })
            }
            fn stream_with_output_token_ceiling(
                &self,
                request: ModelRequest,
                ceiling: u64,
            ) -> adam::BoxFuture<'_, ModelResult<ModelStream>> {
                assert_eq!(ceiling, 9);
                self.stream(request)
            }
        }
        let calls = Arc::new(AtomicU64::new(0));
        let model = wrap(Arc::new(Fixture(calls.clone())));
        assert_eq!(model.provider(), "no-authority-fixture");
        assert_eq!(model.model_id(), "unchanged");
        assert!(model.is_mock());
        assert!(model.supports_strict_token_budget());
        let mut request = ModelRequest::new(vec![]);
        request.max_output_tokens = Some(17);
        assert_eq!(model.count_input_tokens(request.clone()).await.unwrap(), 42);
        let output = model
            .stream(request.clone())
            .await
            .unwrap()
            .collect::<Vec<_>>()
            .await;
        assert_eq!(
            model
                .verified_terminal_usage(output[0].as_ref().unwrap())
                .unwrap()
                .input_tokens,
            42
        );
        assert_eq!(
            model
                .stream_with_output_token_ceiling(request, 9)
                .await
                .unwrap()
                .collect::<Vec<_>>()
                .await
                .len(),
            1
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn records_actual_stream_phases_once_without_changing_parts() {
        let mut call = Call::start("openrouter.chat", "model", None);
        let phases = call.phases.clone();
        call.dispatch("model_dispatch");
        let parts = vec![
            Ok(ModelStreamPart::StreamStart { warnings: vec![] }),
            Ok(ModelStreamPart::TextDelta {
                id: "1".into(),
                delta: "hello".into(),
            }),
            Ok(ModelStreamPart::TextDelta {
                id: "1".into(),
                delta: " again".into(),
            }),
            Ok(ModelStreamPart::Finish {
                finish_reason: adam::model::FinishReason::Stop,
                usage: Default::default(),
                provider_metadata: None,
            }),
        ];
        let output: Vec<_> = call
            .open(Ok(Box::pin(futures::stream::iter(parts))))
            .unwrap()
            .collect()
            .await;
        assert_eq!(output.len(), 4);
        assert_eq!(
            *phases.lock().unwrap(),
            [
                "model_setup_started",
                "model_dispatch",
                "stream_ready",
                "first_model_event",
                "first_output",
                "first_text",
                "model_completed"
            ]
        );
    }

    #[tokio::test]
    async fn dropped_and_failed_streams_never_report_success() {
        let token = CancelToken::new();
        let mut call = Call::start("test", "model", Some(token.clone()));
        let phases = call.phases.clone();
        call.dispatch("model_dispatch");
        let stream = call.open(Ok(Box::pin(futures::stream::pending()))).unwrap();
        token.cancel();
        drop(stream);
        assert_eq!(phases.lock().unwrap().last(), Some(&"model_cancelled"));

        let mut call = Call::start("test", "model", None);
        let phases = call.phases.clone();
        call.dispatch("model_dispatch");
        let output: Vec<_> = call
            .open(Ok(Box::pin(futures::stream::iter([Err(
                adam::model::ModelError::config("synthetic private detail"),
            )]))))
            .unwrap()
            .collect()
            .await;
        assert!(output[0].is_err());
        assert_eq!(phases.lock().unwrap().last(), Some(&"model_failed"));
        assert!(!phases.lock().unwrap().contains(&"model_completed"));

        let mut call = Call::start("test", "model", None);
        let phases = call.phases.clone();
        call.dispatch("broker_dispatch");
        let _: Vec<_> = call
            .open(Ok(Box::pin(futures::stream::empty())))
            .unwrap()
            .collect()
            .await;
        assert_eq!(phases.lock().unwrap().last(), Some(&"model_incomplete"));
    }
}
