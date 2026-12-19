//! Listener types [`serve`](crate::serve) can bind.

use std::{
    future::Future,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    pin::Pin,
};

use tokio::net::TcpListener;

/// A listener [`serve`](crate::serve) can bind.
///
/// Implemented for:
///
/// - `&str` and `String` socket addresses, such as `"0.0.0.0:3000"` or
///   `"localhost:3000"` (resolved as [`TcpListener::bind`] does);
/// - `(Ipv4Addr, u16)`, `(Ipv6Addr, u16)` and `(IpAddr, u16)` pairs;
/// - a [`SocketAddr`];
/// - an already-bound [`TcpListener`], used as it is. Bind one yourself to
///   set socket options or to read the port the OS picked for port `0`.
///
/// ```no_run
/// use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
/// # use ruse::Router;
/// # async fn run(router: fn() -> Router) {
///
/// ruse_hyper::serve("0.0.0.0:3000", router()).await.unwrap();
/// ruse_hyper::serve((Ipv4Addr::LOCALHOST, 3000), router()).await.unwrap();
/// ruse_hyper::serve((Ipv6Addr::LOCALHOST, 3000), router()).await.unwrap();
/// ruse_hyper::serve((IpAddr::from(Ipv4Addr::LOCALHOST), 3000), router()).await.unwrap();
/// ruse_hyper::serve(SocketAddr::from(([127, 0, 0, 1], 3000)), router()).await.unwrap();
///
/// let listener = tokio::net::TcpListener::bind("0.0.0.0:3000").await.unwrap();
/// ruse_hyper::serve(listener, router()).await.unwrap();
/// # }
/// ```
pub trait IntoListener {
    /// Binds the listener, or returns it as is if it is already bound.
    ///
    /// # Errors
    ///
    /// Returns the I/O error from binding, for example when the address is
    /// already in use. [`serve`](crate::serve) reports it as
    /// [`ServeError::Io`](crate::ServeError::Io).
    fn into_listener(self) -> Pin<Box<dyn Future<Output = io::Result<TcpListener>> + Send>>;
}

impl IntoListener for &str {
    fn into_listener(self) -> Pin<Box<dyn Future<Output = io::Result<TcpListener>> + Send>> {
        let address = self.to_owned();
        Box::pin(async move { TcpListener::bind(address).await })
    }
}

impl IntoListener for String {
    fn into_listener(self) -> Pin<Box<dyn Future<Output = io::Result<TcpListener>> + Send>> {
        Box::pin(async move { TcpListener::bind(self).await })
    }
}

impl IntoListener for (Ipv4Addr, u16) {
    fn into_listener(self) -> Pin<Box<dyn Future<Output = io::Result<TcpListener>> + Send>> {
        Box::pin(async move { TcpListener::bind(self).await })
    }
}

impl IntoListener for (Ipv6Addr, u16) {
    fn into_listener(self) -> Pin<Box<dyn Future<Output = io::Result<TcpListener>> + Send>> {
        Box::pin(async move { TcpListener::bind(self).await })
    }
}

impl IntoListener for (IpAddr, u16) {
    fn into_listener(self) -> Pin<Box<dyn Future<Output = io::Result<TcpListener>> + Send>> {
        Box::pin(async move { TcpListener::bind(self).await })
    }
}

impl IntoListener for SocketAddr {
    fn into_listener(self) -> Pin<Box<dyn Future<Output = io::Result<TcpListener>> + Send>> {
        Box::pin(async move { TcpListener::bind(self).await })
    }
}

impl IntoListener for TcpListener {
    fn into_listener(self) -> Pin<Box<dyn Future<Output = io::Result<TcpListener>> + Send>> {
        Box::pin(std::future::ready(Ok(self)))
    }
}
