//! Owner-local loopback ports bridged to one port inside an environment.
//! Each accepted connection opens its own authorized ForwardTcp stream.
use super::placement::{Authority, Placement};
use anyhow::Result;
use futures::StreamExt;
use std::sync::Arc;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    task::JoinHandle,
};

/// Listens on `127.0.0.1:<local>` until the returned task is aborted.
pub async fn open(
    placement: Arc<dyn Placement>,
    authority: Authority,
    name: String,
    id: String,
    target: u16,
    local: u16,
) -> Result<JoinHandle<()>> {
    let listener = TcpListener::bind(("127.0.0.1", local)).await?;
    Ok(tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let placement = placement.clone();
            let (authority, name, id) = (authority.clone(), name.clone(), id.clone());
            tokio::spawn(async move {
                let _ = bridge(placement, &authority, &name, &id, target, socket).await;
            });
        }
    }))
}

async fn bridge(
    placement: Arc<dyn Placement>,
    authority: &Authority,
    name: &str,
    id: &str,
    target: u16,
    socket: tokio::net::TcpStream,
) -> Result<()> {
    let (mut reader, mut writer) = socket.into_split();
    let (sender, receiver) = tokio::sync::mpsc::channel::<bytes::Bytes>(16);
    let outbound = futures::stream::unfold(receiver, |mut receiver| async move {
        receiver.recv().await.map(|chunk| (chunk, receiver))
    });
    let mut inbound = placement
        .forward(authority, name, id, target, Box::pin(outbound))
        .await?;
    let upload = tokio::spawn(async move {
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
    });
    while let Some(Ok(chunk)) = inbound.next().await {
        if writer.write_all(&chunk).await.is_err() {
            break;
        }
    }
    upload.abort();
    let _ = writer.shutdown().await;
    Ok(())
}
