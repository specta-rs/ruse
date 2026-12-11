//! Test helpers.
//!
//! The test client calls a [`Router`] in memory, so a test
//! exercises the same decoding, routing and encoding the server does without
//! opening a socket:
//!
//! ```ignore
//! let client = ruse::test::client(router);
//! let user = GET_USER.call(&client, Args::new(UserPath { id: 1 }, (), (), ruse::NoPayload)).await?;
//! ```
//!
//! Every other crate in this module is the same client the real transports
//! use, so a test and production share one encoding.

use std::fmt;

use crate::{
    Body, Router,
    client::{Client, Routes, Transport, TransportFuture},
};

/// A [`Transport`] that calls a [`Router`] in memory.
///
/// Build a client for it with [`client`].
pub struct RouterTransport {
    router: Router,
}

impl RouterTransport {
    /// Wraps a router.
    ///
    /// The router isn't validated here; [`client`] validates it, and
    /// [`Router::handle`](crate::Router::handle) answers an invalid router
    /// where it can rather than panicking.
    pub fn new(router: Router) -> Self {
        Self { router }
    }

    /// The router the transport calls.
    pub fn router(&self) -> &Router {
        &self.router
    }
}

impl Transport for RouterTransport {
    fn send(&self, request: http::Request<Body>) -> TransportFuture<'_> {
        Box::pin(async move { Ok(self.router.handle(request).await) })
    }
}

impl fmt::Debug for RouterTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RouterTransport").finish_non_exhaustive()
    }
}

/// A typed client that calls `router` in memory.
///
/// This is the same [`Client`] a real transport uses, with [`Routes`] set
/// from the router so group and `nest` prefixes are applied.
///
/// # Panics
///
/// Panics when the router is invalid, with the
/// [`ValidationError`](crate::ValidationError) as the message. Tests should
/// fail loudly rather than send requests to a router the server would refuse.
pub fn client(router: Router) -> Client<RouterTransport> {
    if let Err(error) = router.validate() {
        panic!("the router is invalid: {error}");
    }
    let table = Routes::of(&router);
    Client::new(RouterTransport::new(router)).routes(table)
}
