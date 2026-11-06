//! One HTTP request or WebSocket per UUID-pinned, authenticated ForwardTcp stream; no retries.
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
    http::{Request, Response, StatusCode, Version},
};
use futures::{StreamExt, future::BoxFuture};
use http_body_util::{BodyExt, Limited};
use hyper_util::rt::TokioIo;
use std::{
    io,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_util::sync::CancellationToken;
use tonic::transport::Channel;
use uuid::Uuid;

pub(crate) trait Io: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Io for T {}

/// The guest's upgraded connection once its 101 answer completes.
pub(crate) type Opening = BoxFuture<'static, io::Result<Box<dyn Io>>>;

/// The guest's side of an accepted WebSocket handshake, carried on the 101
/// response and taken once by the guest route.
#[derive(Clone)]
pub(crate) struct Tunnel(Arc<Mutex<Option<Opening>>>);
impl Tunnel {
    pub fn new(opening: Opening) -> Self {
        Self(Arc::new(Mutex::new(Some(opening))))
    }
    pub fn take(&self) -> Option<Opening> {
        self.0.lock().ok()?.take()
    }
}

/// Relays an upgraded browser connection and the guest until either side ends,
/// a direction passes its byte cap, or access ends.
pub(crate) async fn bridge(browser: impl Io, guest: Box<dyn Io>, cancel: CancellationToken) {
    let (mut browser_read, mut browser_write) = tokio::io::split(browser);
    let (mut guest_read, mut guest_write) = tokio::io::split(guest);
    tokio::select! { biased;
        _=cancel.cancelled()=>{},
        _=relay(&mut browser_read,&mut guest_write,policy::MAX_REQUEST)=>{},
        _=relay(&mut guest_read,&mut browser_write,policy::MAX_RESPONSE)=>{},
    }
}

async fn relay(
    read: &mut (impl AsyncRead + Unpin),
    write: &mut (impl AsyncWrite + Unpin),
    limit: u64,
) -> io::Result<()> {
    let mut buffer = vec![0; 32_768];
    let mut total = 0u64;
    loop {
        let count = read.read(&mut buffer).await?;
        if count == 0 {
            return write.shutdown().await;
        }
        total += count as u64;
        if total > limit {
            return Err(io::Error::other("preview stream limit"));
        }
        write.write_all(&buffer[..count]).await?;
    }
}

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
    let websocket = parts.extensions.get::<policy::WebSocket>().is_some();
    parts.headers = policy::guest_headers(&parts.headers).map_err(|_| Error::bad_request())?;
    parts
        .headers
        .insert("host", host.parse().map_err(|_| Error::bad_request())?);
    if websocket {
        parts
            .headers
            .insert("connection", "upgrade".parse().expect("fixed header"));
        parts
            .headers
            .insert("upgrade", "websocket".parse().expect("fixed header"));
    } else {
        parts
            .headers
            .insert("connection", "close".parse().expect("fixed header"));
    }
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
        tokio::select! { biased;_=connection_cancel.cancelled()=>{},_=connection.with_upgrades()=>{}}
    });
    let mut response = tokio::select! { biased;
        _=cancel.cancelled()=>return Err(Error::denied()),
        response=tokio::time::timeout(Duration::from_secs(30),sender.send_request(request))=>
            response.map_err(|_| Error::unavailable())?.map_err(|_| Error::unavailable())?
    };
    if websocket && response.status() == StatusCode::SWITCHING_PROTOCOLS {
        let headers =
            policy::websocket_response(response.headers()).map_err(|_| Error::unavailable())?;
        let upgraded = hyper::upgrade::on(&mut response);
        let mut accepted = Response::new(Body::empty());
        *accepted.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
        *accepted.headers_mut() = headers;
        accepted
            .extensions_mut()
            .insert(Tunnel::new(Box::pin(async move {
                upgraded
                    .await
                    .map(|io| Box::new(TokioIo::new(io)) as Box<dyn Io>)
                    .map_err(io::Error::other)
            })));
        return Ok(accepted);
    }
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
