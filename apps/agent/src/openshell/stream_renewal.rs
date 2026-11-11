//! Keeps an open `ForwardTcp` stream's token current.
//!
//! Sandbox access rechecks an open stream with the stream's token. A token lives 300
//! seconds at most, so a stream that must stay open longer presents a newer one in a
//! renewal frame. Only a sandbox access that offers this in its response headers gets
//! the frame: an older one ends the stream on it.
use super::wire;
use futures::{Stream, StreamExt};
use tokio::sync::mpsc;

/// Whether sandbox access said in its response headers that this stream takes a renewal
/// frame.
pub(super) fn offered(metadata: &tonic::metadata::MetadataMap) -> bool {
    metadata
        .get(system_identity::STREAM_RENEWAL_HEADER)
        .and_then(|value| value.to_str().ok())
        == Some(system_identity::STREAM_RENEWAL_VERSION)
}

/// The stream's frames after its first: a data frame for each chunk of `input`, and a
/// renewal frame for each token from `renewals`. It ends when `input` ends, whether or
/// not `renewals` is still open.
pub(super) fn frames(
    input: adam::BoxStream<'static, bytes::Bytes>,
    renewals: mpsc::Receiver<String>,
) -> impl Stream<Item = wire::ForwardFrame> + Send + 'static {
    futures::stream::unfold(
        (input, Some(renewals)),
        |(mut input, mut renewals)| async move {
            loop {
                let renewal = async {
                    match renewals.as_mut() {
                        Some(renewals) => renewals.recv().await,
                        None => std::future::pending().await,
                    }
                };
                let payload = tokio::select! {
                    biased;
                    token = renewal => token.map(wire::forward::Payload::Renew),
                    bytes = input.next() => {
                        let bytes = bytes?;
                        Some(wire::forward::Payload::Data(bytes.to_vec()))
                    }
                };
                match payload {
                    Some(payload) => {
                        let frame = wire::ForwardFrame {
                            payload: Some(payload),
                        };
                        return Some((frame, (input, renewals)));
                    }
                    // No more renewals will come; the stream keeps the token it has.
                    None => renewals = None,
                }
            }
        },
    )
}

/// Sends the stream a newer token each time the one it presents is due for renewal,
/// until the stream ends (its side of `renew` is dropped).
pub(super) async fn keep_current(
    identity: system_identity::ServiceClient,
    mut current: system_identity::Token,
    renew: mpsc::Sender<String>,
) {
    loop {
        let next = tokio::select! {
            () = renew.closed() => return,
            next = identity.next_stream_token(&current) => next,
        };
        if renew.send(next.expose().to_owned()).await.is_err() {
            return;
        }
        current = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::openshell::{
        config::{Config, Context},
        rpc::Rpc,
    };
    use std::{
        future::Future,
        pin::Pin,
        sync::{Arc, Mutex},
        task::{Context as PollContext, Poll},
        time::Duration,
    };
    use tonic::{Request, Response, Status};

    fn data(bytes: &'static [u8]) -> wire::ForwardFrame {
        wire::ForwardFrame {
            payload: Some(wire::forward::Payload::Data(bytes.to_vec())),
        }
    }

    #[test]
    fn only_the_known_header_value_offers_renewal() {
        let with = |value: Option<&'static str>| {
            let mut metadata = tonic::metadata::MetadataMap::new();
            if let Some(value) = value {
                metadata.insert("x-system-stream-renewal", value.parse().unwrap());
            }
            offered(&metadata)
        };
        assert!(with(Some("1")));
        // An older sandbox access sends no header; a later format is not this one.
        assert!(!with(None));
        assert!(!with(Some("2")));
        assert!(!with(Some("")));
    }

    #[tokio::test]
    async fn renewal_frames_join_the_data_and_the_stream_ends_with_its_input() {
        let (chunks, input) = mpsc::channel::<bytes::Bytes>(4);
        let (renew, renewals) = mpsc::channel(1);
        let input = futures::stream::unfold(input, |mut input| async move {
            input.recv().await.map(|chunk| (chunk, input))
        });
        let mut frames = Box::pin(frames(Box::pin(input), renewals));
        chunks
            .send(bytes::Bytes::from_static(b"one"))
            .await
            .unwrap();
        assert_eq!(frames.next().await, Some(data(b"one")));
        renew.send("newer".into()).await.unwrap();
        assert_eq!(
            frames.next().await,
            Some(wire::ForwardFrame {
                payload: Some(wire::forward::Payload::Renew("newer".into())),
            })
        );
        chunks
            .send(bytes::Bytes::from_static(b"two"))
            .await
            .unwrap();
        assert_eq!(frames.next().await, Some(data(b"two")));
        // The input ends while the renewal side is still open.
        drop(chunks);
        assert_eq!(frames.next().await, None);
        drop(frames);
        assert!(renew.is_closed(), "the ended stream releases its renewals");
    }

    #[tokio::test]
    async fn a_stream_without_renewals_still_carries_its_data() {
        let (renew, renewals) = mpsc::channel::<String>(1);
        // What `Rpc::forward` does when sandbox access offered no renewal.
        drop(renew);
        let input = futures::stream::iter([
            bytes::Bytes::from_static(b"one"),
            bytes::Bytes::from_static(b"two"),
        ]);
        let frames: Vec<_> = frames(Box::pin(input), renewals).collect().await;
        assert_eq!(frames, [data(b"one"), data(b"two")]);
    }

    /// What one fixture stream received after its first frame, in order.
    #[derive(Clone, Default)]
    struct Seen(Arc<Mutex<Vec<wire::forward::Payload>>>);
    impl Seen {
        fn renewals(&self) -> Vec<String> {
            self.all()
                .into_iter()
                .filter_map(|payload| match payload {
                    wire::forward::Payload::Renew(token) => Some(token),
                    _ => None,
                })
                .collect()
        }
        fn all(&self) -> Vec<wire::forward::Payload> {
            self.0.lock().unwrap().clone()
        }
    }

    /// A sandbox access that records a `ForwardTcp` stream's frames and never answers.
    #[derive(Clone)]
    struct Access {
        /// Offers renewal in its response headers, as a current sandbox access does.
        offers: bool,
        seen: Seen,
        /// The token that opened the stream.
        opened_with: Arc<Mutex<Option<String>>>,
    }
    impl tonic::server::NamedService for Access {
        const NAME: &'static str = "openshell.v1.OpenShell";
    }
    impl tower::Service<http::Request<tonic::body::Body>> for Access {
        type Response = http::Response<tonic::body::Body>;
        type Error = std::convert::Infallible;
        type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;
        fn poll_ready(&mut self, _: &mut PollContext<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }
        fn call(&mut self, request: http::Request<tonic::body::Body>) -> Self::Future {
            let access = self.clone();
            Box::pin(async move {
                let mut grpc = tonic::server::Grpc::new(tonic_prost::ProstCodec::default());
                Ok(grpc.streaming(access, request).await)
            })
        }
    }
    impl tonic::server::StreamingService<wire::ForwardFrame> for Access {
        type Response = wire::ForwardFrame;
        type ResponseStream =
            Pin<Box<dyn Stream<Item = Result<wire::ForwardFrame, Status>> + Send>>;
        type Future =
            Pin<Box<dyn Future<Output = Result<Response<Self::ResponseStream>, Status>> + Send>>;
        fn call(&mut self, request: Request<tonic::Streaming<wire::ForwardFrame>>) -> Self::Future {
            let access = self.clone();
            Box::pin(async move {
                let bearer = request
                    .metadata()
                    .get("authorization")
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.strip_prefix("Bearer "))
                    .map(str::to_owned);
                *access.opened_with.lock().unwrap() = bearer;
                let mut frames = request.into_inner();
                let first = frames.message().await?;
                if !matches!(
                    first.and_then(|frame| frame.payload),
                    Some(wire::forward::Payload::Init(_))
                ) {
                    return Err(Status::invalid_argument("initial frame required"));
                }
                let seen = access.seen.clone();
                tokio::spawn(async move {
                    while let Ok(Some(frame)) = frames.message().await {
                        seen.0.lock().unwrap().extend(frame.payload);
                    }
                });
                let mut response =
                    Response::new(Box::pin(futures::stream::pending()) as Self::ResponseStream);
                if access.offers {
                    response.metadata_mut().insert(
                        system_identity::STREAM_RENEWAL_HEADER,
                        system_identity::STREAM_RENEWAL_VERSION.parse().unwrap(),
                    );
                }
                Ok(response)
            })
        }
    }

    /// A client whose tokens live six seconds, so a renewal is due two seconds after a
    /// stream opens, and the sandbox access it talks to.
    async fn client(offers: bool) -> (Rpc, Access, Vec<tokio::task::JoinHandle<()>>) {
        let access = Access {
            offers,
            seen: Seen::default(),
            opened_with: Arc::default(),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let incoming = futures::stream::unfold(listener, |listener| async move {
            Some((listener.accept().await.map(|accepted| accepted.0), listener))
        });
        let identity =
            crate::openshell::identity_fixture::IdentityFixture::start_with_lifetime(6).await;
        let mut config = Config::fixture();
        config.identity_file = identity.path.clone();
        config.endpoint = format!("http://{address}");
        let service = access.clone();
        let server = tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(service)
                .serve_with_incoming(incoming)
                .await
                .unwrap();
        });
        let issuer = tokio::spawn(async move {
            let _identity = identity;
            std::future::pending::<()>().await;
        });
        let context = Context {
            actor_id: "00000000-0000-4000-8000-000000000001".into(),
            organization_id: "00000000-0000-4000-8000-000000000002".into(),
            conversation_id: "00000000-0000-4000-8000-000000000003".into(),
            project_id: "chief".into(),
            external_grant_id: None,
        };
        let mut rpc = Rpc::connect(Arc::new(config), context).await.unwrap();
        rpc.sandbox_id = Some("00000000-0000-4000-8000-000000000099".into());
        (rpc, access, vec![server, issuer])
    }

    async fn until(what: &str, done: impl Fn() -> bool) {
        tokio::time::timeout(Duration::from_secs(8), async {
            while !done() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{what}"));
    }

    #[tokio::test]
    async fn an_open_stream_presents_a_newer_token_before_its_own_expires() {
        let (rpc, access, tasks) = client(true).await;
        let (chunks, input) = mpsc::channel::<bytes::Bytes>(4);
        let input = futures::stream::unfold(input, |mut input| async move {
            input.recv().await.map(|chunk| (chunk, input))
        });
        let opened = std::time::Instant::now();
        let _inbound = rpc
            .forward("system-test", 8080, Box::pin(input))
            .await
            .unwrap();
        chunks
            .send(bytes::Bytes::from_static(b"before"))
            .await
            .unwrap();
        until("a renewal frame arrives", || {
            !access.seen.renewals().is_empty()
        })
        .await;
        assert!(
            opened.elapsed() < Duration::from_secs(6),
            "the newer token arrives while the opening one is still valid"
        );
        let opening = access.opened_with.lock().unwrap().clone().expect("bearer");
        let renewals = access.seen.renewals();
        assert_ne!(renewals[0], opening, "the renewal carries another token");
        // Data on both sides of the renewal arrives untouched and in order.
        chunks
            .send(bytes::Bytes::from_static(b"after"))
            .await
            .unwrap();
        until("the later data arrives", || {
            access.seen.all().last() == Some(&wire::forward::Payload::Data(b"after".to_vec()))
        })
        .await;
        assert_eq!(
            access.seen.all().first(),
            Some(&wire::forward::Payload::Data(b"before".to_vec()))
        );
        for task in tasks {
            task.abort();
        }
    }

    /// New client, old sandbox access: no response header, so no renewal frame, which
    /// the old sandbox access would end the stream on.
    #[tokio::test]
    async fn an_older_sandbox_access_is_sent_no_renewal_frame() {
        let (rpc, access, tasks) = client(false).await;
        let (chunks, input) = mpsc::channel::<bytes::Bytes>(4);
        let input = futures::stream::unfold(input, |mut input| async move {
            input.recv().await.map(|chunk| (chunk, input))
        });
        let _inbound = rpc
            .forward("system-test", 8080, Box::pin(input))
            .await
            .unwrap();
        // A renewal would be due two seconds in.
        tokio::time::sleep(Duration::from_secs(4)).await;
        chunks
            .send(bytes::Bytes::from_static(b"late"))
            .await
            .unwrap();
        until("the data arrives", || !access.seen.all().is_empty()).await;
        assert_eq!(
            access.seen.all(),
            [wire::forward::Payload::Data(b"late".to_vec())]
        );
        for task in tasks {
            task.abort();
        }
    }
}
