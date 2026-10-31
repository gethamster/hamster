//! One HTTP request per UUID-pinned, authenticated ForwardTcp stream; no retries.
use crate::proto::openshell::v1::{
    TcpForwardFrame, TcpForwardInit, TcpRelayTarget, open_shell_client::OpenShellClient,
    tcp_forward_frame, tcp_forward_init,
};
use crate::{
    Error, Result,
    backend::{Target, forward_request},
    config::Tenant,
    policy,
};
use axum::{
    body::Body,
    http::{Request, Response, Version},
};
use futures::StreamExt;
use http_body_util::{BodyExt, Limited};
use hyper_util::rt::TokioIo;
use std::{io, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;
use tonic::transport::Channel;
use uuid::Uuid;

pub(crate) async fn forward(
    channel: Channel,
    tenant: &Tenant,
    target: &Target,
    id: Uuid,
    request: Request<Body>,
    cancel: CancellationToken,
) -> Result<Response<Body>> {
    let (local, remote) = tokio::io::duplex(65_536);
    let (read, mut write) = tokio::io::split(remote);
    let initial = TcpForwardFrame {
        payload: Some(tcp_forward_frame::Payload::Init(TcpForwardInit {
            sandbox: target.sandbox.clone(),
            workspace: tenant.workspace.clone(),
            target: Some(tcp_forward_init::Target::Tcp(TcpRelayTarget {
                host: "127.0.0.1".into(),
                port: u32::from(target.port),
            })),
            ..Default::default()
        })),
    };
    let read_cancel = cancel.clone();
    let data = futures::stream::unfold(read, move |mut read| {
        let cancel = read_cancel.clone();
        async move {
            let mut bytes = vec![0; 32_768];
            let count = tokio::select! { biased;_=cancel.cancelled()=>return None,result=read.read(&mut bytes)=>result.ok()?};
            if count == 0 {
                return None;
            }
            bytes.truncate(count);
            Some((
                TcpForwardFrame {
                    payload: Some(tcp_forward_frame::Payload::Data(bytes)),
                },
                read,
            ))
        }
    });
    let frames = futures::stream::once(async move { initial }).chain(data);
    let mut client = OpenShellClient::new(channel).max_decoding_message_size(1_048_576);
    let response = tokio::select! { biased;
        _=cancel.cancelled()=>return Err(Error::denied()),
        response=tokio::time::timeout(Duration::from_secs(30),client.forward_tcp(forward_request(tenant,target,frames,id).await?))=>
            response.map_err(|_| Error::unavailable())?.map_err(|_| Error::unavailable())?
    };
    let mut incoming = response.into_inner();
    let pump_cancel = cancel.clone();
    tokio::spawn(async move {
        let mut total = 0u64;
        loop {
            let frame = tokio::select! { biased;_=pump_cancel.cancelled()=>break,result=incoming.message()=>result};
            let bytes = match frame {
                Ok(Some(TcpForwardFrame {
                    payload: Some(tcp_forward_frame::Payload::Data(bytes)),
                })) => bytes,
                // A successful EOF must let HTTP consume its buffered final bytes.
                Ok(None) => break,
                _ => {
                    pump_cancel.cancel();
                    break;
                }
            };
            total = match total.checked_add(bytes.len() as u64) {
                Some(value) => value,
                None => {
                    pump_cancel.cancel();
                    break;
                }
            };
            if total > policy::MAX_RESPONSE + policy::MAX_HEADERS as u64 {
                pump_cancel.cancel();
                break;
            }
            let wrote = tokio::select! { biased;_=pump_cancel.cancelled()=>false,result=write.write_all(&bytes)=>result.is_ok()};
            if !wrote {
                pump_cancel.cancel();
                break;
            }
        }
        let _ = write.shutdown().await;
    });
    forward_http(local, request, cancel).await
}

async fn forward_http(
    local: tokio::io::DuplexStream,
    request: Request<Body>,
    cancel: CancellationToken,
) -> Result<Response<Body>> {
    let (mut parts, body) = request.into_parts();
    if parts.uri.scheme().is_some()
        || parts.uri.authority().is_some()
        || !policy::method_allowed(&parts.method)
    {
        return Err(Error::bad_request());
    }
    let host = policy::single(&parts.headers, "host")
        .map_err(|_| Error::bad_request())?
        .to_owned();
    parts.headers = policy::guest_headers(&parts.headers).map_err(|_| Error::bad_request())?;
    parts
        .headers
        .insert("host", host.parse().map_err(|_| Error::bad_request())?);
    parts
        .headers
        .insert("connection", "close".parse().expect("fixed header"));
    parts.version = Version::HTTP_11;
    let request = Request::from_parts(
        parts,
        Body::new(Limited::new(body, policy::MAX_REQUEST as usize)),
    );
    let (mut sender, connection) = hyper::client::conn::http1::Builder::new()
        .max_buf_size(policy::MAX_HEADERS)
        .handshake(TokioIo::new(local))
        .await
        .map_err(|_| Error::unavailable())?;
    let connection_cancel = cancel.clone();
    tokio::spawn(async move {
        tokio::select! { biased;_=connection_cancel.cancelled()=>{},_=connection=>{}}
    });
    let response = tokio::select! { biased;
        _=cancel.cancelled()=>return Err(Error::denied()),
        response=tokio::time::timeout(Duration::from_secs(30),sender.send_request(request))=>
            response.map_err(|_| Error::unavailable())?.map_err(|_| Error::unavailable())?
    };
    if response.status().is_informational() {
        return Err(Error::bad_request());
    }
    let (mut parts, body) = response.into_parts();
    parts.headers = policy::response_headers(&parts.headers).map_err(|_| Error::unavailable())?;
    let stream = futures::stream::try_unfold(
        (body, 0u64, cancel.clone(), cancel.drop_guard()),
        |(mut body, total, cancel, guard)| async move {
            loop {
                let frame = tokio::select! { biased;
                    _=cancel.cancelled()=>return Err(io::Error::other("preview access ended")),
                    frame=body.frame()=>frame,
                };
                let Some(frame) = frame else { return Ok(None) };
                let frame = frame.map_err(|_| io::Error::other("preview response failed"))?;
                if let Ok(bytes) = frame.into_data() {
                    let count = total
                        .checked_add(bytes.len() as u64)
                        .filter(|n| *n <= policy::MAX_RESPONSE)
                        .ok_or_else(|| io::Error::other("preview response limit"))?;
                    return Ok(Some((bytes, (body, count, cancel, guard))));
                }
            }
        },
    );
    Ok(Response::from_parts(parts, Body::from_stream(stream)))
}

pub(crate) fn cancelled_body(
    body: Body,
    cancel: CancellationToken,
    permits: Vec<tokio::sync::OwnedSemaphorePermit>,
) -> Body {
    let stream = futures::stream::try_unfold(
        (
            body.into_data_stream(),
            permits,
            cancel.clone(),
            cancel.drop_guard(),
        ),
        |(mut body, permits, cancel, guard)| async move {
            let next = tokio::select! { biased;_=cancel.cancelled()=>return Err(io::Error::other("preview access ended")),next=body.next()=>next};
            match next {
                Some(Ok(bytes)) => Ok(Some((bytes, (body, permits, cancel, guard)))),
                Some(Err(_)) => Err(io::Error::other("preview response failed")),
                None => Ok(None),
            }
        },
    );
    Body::from_stream(stream)
}
