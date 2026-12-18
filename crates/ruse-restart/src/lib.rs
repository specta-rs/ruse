//! Zero-downtime restarts for Ruse apps served by [`ruse_hyper`].
//!
//! A small supervisor process holds the public listener. App processes run as
//! workers: each binds a loopback-only listener, registers with the
//! supervisor, and lets the supervisor forward connections to it. Starting a
//! new build is a new worker; when it registers, the supervisor switches new
//! connections to it and tells the old worker to drain. Existing connections
//! finish on the old worker, which exits when they are done (or when the drain
//! timeout expires).
//!
//! Connections are forwarded as raw TCP and the supervisor never parses HTTP,
//! so streaming, server-sent events, `WebSocket`s and keep-alive behave exactly
//! as they do with [`ruse_hyper::serve`]. The same mechanism works on Unix and
//! Windows without platform-specific handle passing.
//!
//! # Quick start
//!
//! Run the supervisor once, as a service or in the background:
//!
//! ```sh
//! ruse-supervisor --listen 0.0.0.0:3000
//! ```
//!
//! Start the app normally, replacing `ruse_hyper::serve` with
//! [`ruse_restart::serve`](serve):
//!
//! ```no_run
//! # use ruse::Router;
//! # async fn router() -> Router { Router::new() }
//! # async fn run() {
//! ruse_restart::serve("0.0.0.0:3000", router().await).await.unwrap();
//! # }
//! ```
//!
//! To deploy a new build, start the new binary while the old one is still
//! running. It registers and becomes active; the old worker gets a drain
//! signal, serves its in-flight requests and keep-alive connections, and exits.
//! New connections go to the new build as soon as it registers. If the new
//! binary fails before registering, the old build keeps serving.
//!
//! # Database locks, including SQLite
//!
//! During a handoff the old and new worker are alive at the same time, because
//! the old worker still needs its database for in-flight requests while the
//! new worker starts up. The supervisor handles connections, not database
//! locking.
//!
//! SQLite can be shared by both processes with WAL mode and a busy timeout:
//! both connections open the same database file, SQLite serializes writers, and
//! readers do not block writers. Set `PRAGMA journal_mode=WAL` and a suitable
//! `busy_timeout` in the app, keep write transactions short, and do not hold a
//! transaction across the handoff. If a database library instead takes a
//! process-exclusive lock on the file, the new worker cannot initialize until
//! the old process exits; in that case the connection handoff is still
//! zero-downtime, but the app needs a database that supports overlapping
//! processes (or the old worker must release the lock before the new one
//! starts).
//!
//! # Draining
//!
//! The supervisor waits up to the configured drain timeout (30 seconds by
//! default) for existing connections to the replaced worker to close. On
//! worker drain, the HTTP/1 server stops accepting internal connections and
//! closes keep-alive connections after their current request; in-flight
//! responses, `WebSocket` handlers and SSE streams keep running until they
//! finish or the timeout closes them. Configure it with
//! [`Config::drain_timeout`] or
//! `ruse-supervisor --drain-timeout <seconds>`.
//!
//! Use [`Supervisor::bind`] to embed the supervisor in another process, or
//! run the bundled `ruse-supervisor` binary.
//!
//! # Discovery
//!
//! The supervisor stores its loopback control address and a random token in a
//! discovery file named for the public socket address under the state
//! directory ([`Config::state_dir`] or `ruse-restart` in the runtime/temp
//! directory). The supervisor and workers must use the same state directory.
#![forbid(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]

mod config;
mod protocol;
mod state;
mod supervisor;
mod worker;

use std::{fmt, io, net::SocketAddr};

use ruse::ValidationError;
use ruse_hyper::ServeError;

pub use config::Config;
pub use supervisor::Supervisor;
pub use worker::{serve, serve_with};

/// A failure from starting a restartable worker or supervisor.
#[derive(Debug)]
pub enum RestartError {
    /// The router did not pass [`ruse::Router::validate`], so it was never
    /// served and no supervisor was contacted.
    Validation(ValidationError),
    /// A socket, discovery file or control connection failed.
    Io(io::Error),
    /// The supervisor and worker could not complete their control protocol.
    Protocol(String),
    /// No running supervisor was found for the requested public address.
    NoSupervisor {
        /// The resolved addresses that were checked.
        addresses: Vec<SocketAddr>,
    },
}

impl fmt::Display for RestartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(error) => write!(f, "the router is invalid: {error}"),
            Self::Io(error) => write!(f, "restart failed: {error}"),
            Self::Protocol(message) => write!(f, "restart control failed: {message}"),
            Self::NoSupervisor { addresses } => write!(
                f,
                "no ruse-supervisor is running for {addresses:?}; start ruse-supervisor --listen <address> first"
            ),
        }
    }
}

impl std::error::Error for RestartError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Validation(error) => Some(error),
            Self::Io(error) => Some(error),
            Self::Protocol(_) | Self::NoSupervisor { .. } => None,
        }
    }
}

impl From<ValidationError> for RestartError {
    fn from(error: ValidationError) -> Self {
        Self::Validation(error)
    }
}

impl From<io::Error> for RestartError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<ServeError> for RestartError {
    fn from(error: ServeError) -> Self {
        match error {
            ServeError::Validation(error) => Self::Validation(error),
            ServeError::Io(error) => Self::Io(error),
        }
    }
}
