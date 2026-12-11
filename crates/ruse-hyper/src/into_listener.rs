//! Listener types [`serve`](crate::serve) can bind.

use std::{
    future::Future,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
};

use tokio::net::TcpListener;

/// A listener [`serve`](crate::serve) can bind.
///
/// Implemented for `&str` and `String` socket addresses, for `(Ipv4Addr, u16)`,
/// `(Ipv6Addr, u16)` and `(IpAddr, u16)` pairs, and for an already-bound
/// [`TcpListener`].
pub trait IntoListener {
    /// Binds the listener.
    fn into_listener(self) -> impl Future<Output = io::Result<TcpListener>> + Send;
}

impl IntoListener for &str {
    async fn into_listener(self) -> io::Result<TcpListener> {
        TcpListener::bind(self).await
    }
}

impl IntoListener for String {
    async fn into_listener(self) -> io::Result<TcpListener> {
        TcpListener::bind(self).await
    }
}

impl IntoListener for (Ipv4Addr, u16) {
    async fn into_listener(self) -> io::Result<TcpListener> {
        TcpListener::bind(self).await
    }
}

impl IntoListener for (Ipv6Addr, u16) {
    async fn into_listener(self) -> io::Result<TcpListener> {
        TcpListener::bind(self).await
    }
}

impl IntoListener for (IpAddr, u16) {
    async fn into_listener(self) -> io::Result<TcpListener> {
        TcpListener::bind(self).await
    }
}

impl IntoListener for SocketAddr {
    async fn into_listener(self) -> io::Result<TcpListener> {
        TcpListener::bind(self).await
    }
}

impl IntoListener for TcpListener {
    fn into_listener(self) -> impl Future<Output = io::Result<TcpListener>> + Send {
        std::future::ready(Ok(self))
    }
}
