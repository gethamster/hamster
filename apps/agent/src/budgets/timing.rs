//! Content-free timing at the native model boundary. Stream readiness is not a wire-byte probe.
use adam::model::{ModelResult, ModelStream, ModelStreamPart};
use adam::{CancelToken, context::ContextReaderExt};
use futures::StreamExt;
use std::time::Instant;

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
