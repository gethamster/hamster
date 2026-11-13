//! A listener that the next instance of the same service can share.
use std::net::SocketAddr;

/// Binds `address` so that a replacement process can bind the same port before this one
/// stops. The kernel spreads new connections over both listeners; when the old process
/// closes its listener, the new one receives them all.
///
/// Linux shares a `SO_REUSEPORT` port only between sockets of the same user, so another
/// account cannot take over the service's traffic.
pub fn bind_shared(address: SocketAddr) -> std::io::Result<tokio::net::TcpListener> {
    let socket = if address.is_ipv4() {
        tokio::net::TcpSocket::new_v4()?
    } else {
        tokio::net::TcpSocket::new_v6()?
    };
    socket.set_reuseaddr(true)?;
    #[cfg(unix)]
    socket.set_reuseport(true)?;
    socket.bind(address)?;
    socket.listen(1024)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_second_listener_binds_the_serving_port() {
        let first = bind_shared("127.0.0.1:0".parse().unwrap()).unwrap();
        let address = first.local_addr().unwrap();
        let second = bind_shared(address).unwrap();
        assert_eq!(second.local_addr().unwrap(), address);
        // After the first stops, the port still answers.
        drop(first);
        let connect = tokio::net::TcpStream::connect(address);
        let (accepted, connected) = tokio::join!(second.accept(), connect);
        accepted.unwrap();
        connected.unwrap();
    }
}
