//! The address of the client's TCP connection.

use std::net::SocketAddr;

/// The address of the TCP connection a request arrived on.
///
/// An adapter that accepts TCP connections inserts it into every request's
/// extensions. Read it with [`Request::peer_addr`](crate::Request::peer_addr)
/// in a handler, or with the `peer_addr` accessors on
/// [`LayerRequest`](crate::LayerRequest) and [`ServerRequest`](crate::ServerRequest)
/// in a layer. A request from a listener with no IP address, such as a Unix
/// socket, has none.
///
/// This is the peer as the socket saw it. Behind a reverse proxy it is the
/// proxy's address, not the client's. A server that trusts a proxy's
/// `X-Forwarded-For` header has to decide which of its hops to believe.
///
/// # Examples
///
/// ```
/// use std::net::SocketAddr;
///
/// use ruse::{Body, Endpoint, Input, PeerAddr, Responses, Router, response};
///
/// const WHOAMI: Endpoint<Input, response::Ok<String>> = Endpoint::get("whoami", "/whoami");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = Router::new().with(WHOAMI.handle(|req| async move {
///     let peer = req.peer_addr().map(|PeerAddr(addr)| addr.ip().to_string());
///     Ok(Responses::new(peer.unwrap_or_default()))
/// }));
///
/// // `ruse-hyper` inserts this for every TCP connection. A test inserts it by hand.
/// let mut request = http::Request::get("/whoami").body(Body::empty()).unwrap();
/// request
///     .extensions_mut()
///     .insert(PeerAddr(SocketAddr::from(([127, 0, 0, 1], 49152))));
///
/// let response = router.handle(request).await;
/// assert_eq!(response.into_body().collect().await.unwrap(), "\"127.0.0.1\"");
/// # }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PeerAddr(pub SocketAddr);
