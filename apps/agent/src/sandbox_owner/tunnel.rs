//! Owner-local loopback ports bridged to one port inside an environment.
//! Each accepted connection opens its own authorized ForwardTcp stream, which
//! ends when either side ends: the gateway holds a bounded number of relays per
//! sandbox, so a closed local connection must release its stream at once.
use super::placement::{Authority, Placement};
use anyhow::Result;
use futures::StreamExt;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    task::{JoinHandle, JoinSet},
};

/// The longest `close` waits for tunnels to end.
const CLOSE_WITHIN: std::time::Duration = std::time::Duration::from_secs(1);

/// Whether the latest connection through a tunnel was declined by the gateway or
/// Access (see `backoff::refused_by_caller`). A probe that fails while it is set
/// learned nothing about the sandbox.
#[derive(Clone, Default)]
pub struct Refused(Arc<AtomicBool>);

impl Refused {
    pub fn get(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Listens on `127.0.0.1:<local>` until the returned task is aborted. The task owns the
/// connections it accepted, so they end with it: a client that keeps one open for its next
/// request would keep the stream open too, and access deletes no sandbox with an open stream.
pub async fn open(
    placement: Arc<dyn Placement>,
    authority: Authority,
    name: String,
    id: String,
    target: u16,
    local: u16,
    refused: Refused,
) -> Result<JoinHandle<()>> {
    let listener = TcpListener::bind(("127.0.0.1", local)).await?;
    Ok(tokio::spawn(async move {
        let mut connections = JoinSet::new();
        loop {
            let socket = tokio::select! {
                accepted = listener.accept() => match accepted {
                    Ok((socket, _)) => socket,
                    Err(_) => break,
                },
                // One that ended is forgotten.
                Some(_) = connections.join_next() => continue,
            };
            let placement = placement.clone();
            let (authority, name, id) = (authority.clone(), name.clone(), id.clone());
            let refused = refused.clone();
            connections.spawn(async move {
                let _ = bridge(placement, &authority, &name, &id, target, socket, &refused).await;
            });
        }
        // A port that takes no more connections leaves the open ones to end by themselves.
        drop(listener);
        while connections.join_next().await.is_some() {}
    }))
}

/// Ends tunnels with their connections and waits until their ports are free again: an aborted
/// task still listens until the runtime drops it, and a tunnel reopened before that finds its
/// port taken.
pub async fn close(tunnels: impl IntoIterator<Item = JoinHandle<()>>) {
    let tunnels: Vec<_> = tunnels.into_iter().collect();
    tunnels.iter().for_each(JoinHandle::abort);
    let _ = tokio::time::timeout(CLOSE_WITHIN, futures::future::join_all(tunnels)).await;
}

async fn bridge(
    placement: Arc<dyn Placement>,
    authority: &Authority,
    name: &str,
    id: &str,
    target: u16,
    socket: tokio::net::TcpStream,
    refused: &Refused,
) -> Result<()> {
    // Forwarded headers and bodies can arrive as separate small chunks. Send
    // each promptly instead of waiting for the peer's delayed acknowledgement.
    socket.set_nodelay(true)?;
    let (mut reader, mut writer) = socket.into_split();
    let (sender, receiver) = tokio::sync::mpsc::channel::<bytes::Bytes>(16);
    let outbound = futures::stream::unfold(receiver, |mut receiver| async move {
        receiver.recv().await.map(|chunk| (chunk, receiver))
    });
    let opened = placement
        .forward(authority, name, id, target, Box::pin(outbound))
        .await;
    refused.0.store(
        opened
            .as_ref()
            .is_err_and(super::backoff::refused_by_caller),
        Ordering::SeqCst,
    );
    let mut inbound = opened?;
    let upload = async move {
        let mut buffer = vec![0u8; 64 * 1024];
        while let Ok(read) = reader.read(&mut buffer).await {
            if read == 0
                || sender
                    .send(bytes::Bytes::copy_from_slice(&buffer[..read]))
                    .await
                    .is_err()
            {
                break;
            }
        }
    };
    let download = async {
        while let Some(Ok(chunk)) = inbound.next().await {
            if writer.write_all(&chunk).await.is_err() {
                break;
            }
        }
    };
    // Whichever side finishes first ends the connection; dropping the inbound
    // stream cancels the ForwardTcp call and frees its gateway relay.
    tokio::select! {
        () = upload => {}
        () = download => {}
    }
    drop(inbound);
    let _ = writer.shutdown().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox_owner::placement::{Create, Inbound, Sandbox};
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    /// A sandbox port that never closes its side, like a keep-alive HTTP server.
    #[derive(Default)]
    struct Silent {
        open: Arc<AtomicUsize>,
        /// Forward calls are declined as by the gateway's admission limit.
        refuse: AtomicBool,
    }

    struct Guard(Arc<AtomicUsize>);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    #[async_trait]
    impl Placement for Silent {
        async fn sandbox(&self, _: &Authority, _: &str) -> Result<Option<Sandbox>> {
            unimplemented!()
        }
        async fn admit_create(
            &self,
            _: &Authority,
            _: &Create<'_>,
        ) -> Result<crate::sandbox_owner::placement::Admitted> {
            anyhow::bail!("tunnel fixture does not support sandbox admission")
        }
        async fn create(&self, _: &Authority, _: &Create<'_>) -> Result<Sandbox> {
            unimplemented!()
        }
        async fn start(&self, _: &Authority, _: &str, _: &str) -> Result<()> {
            unimplemented!()
        }
        async fn stop(&self, _: &Authority, _: &str, _: &str) -> Result<Sandbox> {
            unimplemented!()
        }
        async fn delete(&self, _: &Authority, _: &str, _: &str) -> Result<()> {
            unimplemented!()
        }
        async fn exec(
            &self,
            _: &Authority,
            _: &str,
            _: &str,
            _: Vec<String>,
            _: Vec<u8>,
        ) -> Result<()> {
            unimplemented!()
        }
        async fn forward(
            &self,
            _: &Authority,
            _: &str,
            _: &str,
            _: u16,
            input: adam::BoxStream<'static, bytes::Bytes>,
        ) -> Result<Inbound> {
            if self.refuse.load(Ordering::SeqCst) {
                return Err(crate::openshell::rpc::status_error(
                    "OpenShell forward returned",
                    &tonic::Status::resource_exhausted("admission limit"),
                ));
            }
            self.open.fetch_add(1, Ordering::SeqCst);
            let guard = Guard(self.open.clone());
            // The port takes what the client writes for as long as the stream lives: without a
            // receiver the bridge would end the connection at the client's first write.
            Ok(Box::pin(futures::stream::unfold(
                (input, guard),
                |held| async move {
                    futures::future::pending::<()>().await;
                    Some((Ok(bytes::Bytes::new()), held))
                },
            )))
        }
    }

    #[tokio::test]
    async fn forwarded_socket_disables_nagle() {
        let placement = Arc::new(Silent::default());
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let client = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (socket, _) = listener.accept().await.unwrap();
        let inspect = socket.into_std().unwrap();
        let socket = tokio::net::TcpStream::from_std(inspect.try_clone().unwrap()).unwrap();
        let forwarding = placement.clone();
        let task = tokio::spawn(async move {
            bridge(
                forwarding,
                &Authority::default(),
                "tw-test",
                "id",
                1,
                socket,
                &Refused::default(),
            )
            .await
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            while placement.open.load(Ordering::SeqCst) == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the socket reached the forwarder");
        let nodelay = inspect.nodelay().unwrap();
        drop(client);
        task.await.unwrap().unwrap();
        assert!(nodelay, "forwarded chunks must bypass Nagle buffering");
    }

    #[tokio::test]
    async fn closed_local_connection_releases_its_forward() {
        let placement = Arc::new(Silent::default());
        let open = placement.open.clone();
        let local = crate::sandbox_owner::test_ports::free_port();
        let task = super::open(
            placement,
            Authority::default(),
            "tw-test".into(),
            "id".into(),
            1,
            local,
            Refused::default(),
        )
        .await
        .unwrap();
        let streams = |want: usize, what: &'static str| {
            let open = open.clone();
            async move {
                tokio::time::timeout(Duration::from_secs(5), async {
                    while open.load(Ordering::SeqCst) != want {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                })
                .await
                .expect(what);
            }
        };
        for _ in 0..3 {
            let mut client = tokio::net::TcpStream::connect(("127.0.0.1", local))
                .await
                .unwrap();
            client.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
            streams(1, "the connection opened a stream").await;
            drop(client);
            streams(0, "the closed connection released its forward stream").await;
        }
        task.abort();
    }

    /// Local stack, 24 Dec 2026: the owner's own HTTP client keeps the connection of its last
    /// health check open for reuse. Closing the tunnel left that one open, and access lets no
    /// delete through while a sandbox has an open stream: a stopped thread took 149 seconds.
    #[tokio::test]
    async fn closing_a_tunnel_ends_a_connection_its_client_keeps_open() {
        let placement = Arc::new(Silent::default());
        let open = placement.open.clone();
        let local = crate::sandbox_owner::test_ports::free_port();
        let task = super::open(
            placement,
            Authority::default(),
            "tm-test".into(),
            "id".into(),
            1,
            local,
            Refused::default(),
        )
        .await
        .unwrap();
        let mut client = tokio::net::TcpStream::connect(("127.0.0.1", local))
            .await
            .unwrap();
        client.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
        let streams = |want: usize, what: &'static str| {
            let open = open.clone();
            async move {
                tokio::time::timeout(Duration::from_secs(5), async {
                    while open.load(Ordering::SeqCst) != want {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                })
                .await
                .expect(what);
            }
        };
        streams(1, "the connection opened a stream").await;
        close([task]).await;
        streams(0, "closing the tunnel ended the stream").await;
        // The client did not close it: it finds it ended.
        let mut rest = Vec::new();
        let read = tokio::time::timeout(Duration::from_secs(5), client.read_to_end(&mut rest));
        assert!(read.await.is_ok(), "the client still waits");
    }

    #[tokio::test]
    async fn a_declined_connection_is_recorded_until_one_opens() {
        let placement = Arc::new(Silent::default());
        placement.refuse.store(true, Ordering::SeqCst);
        let local = crate::sandbox_owner::test_ports::free_port();
        let refused = Refused::default();
        let task = super::open(
            placement.clone(),
            Authority::default(),
            "tw-test".into(),
            "id".into(),
            1,
            local,
            refused.clone(),
        )
        .await
        .unwrap();
        let connect = || async {
            let mut client = tokio::net::TcpStream::connect(("127.0.0.1", local))
                .await
                .unwrap();
            client.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
        };
        let settled = |want: bool| {
            let refused = refused.clone();
            async move {
                tokio::time::timeout(Duration::from_secs(5), async {
                    while refused.get() != want {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                })
                .await
                .expect("the tunnel records the latest connection's outcome");
            }
        };
        connect().await;
        settled(true).await;
        placement.refuse.store(false, Ordering::SeqCst);
        connect().await;
        settled(false).await;
        task.abort();
    }
}
