//! Standard OTLP/gRPC on Studio's origin; producer authentication stays in Signals.
use crate::AppState;
use axum::Router;
use opentelemetry_proto::tonic::collector::{
    logs::v1 as logs, metrics::v1 as metrics, trace::v1 as traces,
};
use std::time::Duration;
use tonic::{
    Request, Response, Status,
    transport::{Channel, Endpoint},
};

#[derive(Clone)]
struct Forwarder(Channel);
fn authenticated<T>(request: Request<T>) -> Result<Request<T>, Status> {
    let auth = request
        .metadata()
        .get("authorization")
        .cloned()
        .ok_or_else(|| Status::unauthenticated("Telemetry credential required"))?;
    if !auth.to_str().is_ok_and(|v| v.starts_with("Bearer ")) {
        return Err(Status::unauthenticated("Telemetry credential required"));
    }
    let mut downstream = Request::new(request.into_inner());
    downstream.metadata_mut().insert("authorization", auth);
    Ok(downstream)
}
#[tonic::async_trait]
impl logs::logs_service_server::LogsService for Forwarder {
    async fn export(
        &self,
        r: Request<logs::ExportLogsServiceRequest>,
    ) -> Result<Response<logs::ExportLogsServiceResponse>, Status> {
        logs::logs_service_client::LogsServiceClient::new(self.0.clone())
            .export(authenticated(r)?)
            .await
            .map_err(|e| Status::new(e.code(), "Telemetry export unavailable"))
    }
}
#[tonic::async_trait]
impl traces::trace_service_server::TraceService for Forwarder {
    async fn export(
        &self,
        r: Request<traces::ExportTraceServiceRequest>,
    ) -> Result<Response<traces::ExportTraceServiceResponse>, Status> {
        traces::trace_service_client::TraceServiceClient::new(self.0.clone())
            .export(authenticated(r)?)
            .await
            .map_err(|e| Status::new(e.code(), "Telemetry export unavailable"))
    }
}
#[tonic::async_trait]
impl metrics::metrics_service_server::MetricsService for Forwarder {
    async fn export(
        &self,
        r: Request<metrics::ExportMetricsServiceRequest>,
    ) -> Result<Response<metrics::ExportMetricsServiceResponse>, Status> {
        metrics::metrics_service_client::MetricsServiceClient::new(self.0.clone())
            .export(authenticated(r)?)
            .await
            .map_err(|e| Status::new(e.code(), "Telemetry export unavailable"))
    }
}
pub fn router() -> Router<AppState> {
    let configured = || -> Option<Forwarder> {
        let base = studio_core::env::var("STUDIO_SIGNALS_URL").ok()?;
        let url = url::Url::parse(&base).ok()?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return None;
        }
        let endpoint = Endpoint::from_shared(base)
            .ok()?
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15));
        Some(Forwarder(endpoint.connect_lazy()))
    };
    let Some(proxy) = configured() else {
        return Router::new();
    };
    Router::new()
        .route_service(
            "/opentelemetry.proto.collector.logs.v1.LogsService/Export",
            logs::logs_service_server::LogsServiceServer::new(proxy.clone())
                .max_decoding_message_size(4 * 1024 * 1024),
        )
        .route_service(
            "/opentelemetry.proto.collector.trace.v1.TraceService/Export",
            traces::trace_service_server::TraceServiceServer::new(proxy.clone())
                .max_decoding_message_size(4 * 1024 * 1024),
        )
        .route_service(
            "/opentelemetry.proto.collector.metrics.v1.MetricsService/Export",
            metrics::metrics_service_server::MetricsServiceServer::new(proxy)
                .max_decoding_message_size(4 * 1024 * 1024),
        )
}
