//! Zero-downtime restarts for Ruse apps served by [`ruse_hyper`].
//!
//! No supervisor process or systemd integration is required. The active app
//! process owns the public listener directly; when a new build starts it
//! receives a duplicate of that listening socket from the old process, starts
//! serving from it, and the old process drains and exits. On Unix the listener
//! is passed with `SCM_RIGHTS` over a Unix domain socket; on Windows it is
//! duplicated with `WSADuplicateSocket`. The same code works on Linux, macOS
//! and Windows, and is easy to embed in any app binary.
//!
//! Restart support is provided as a listener source for [`ruse_hyper::serve`],
//! so `ruse-hyper`'s server builder remains the single owner of every server
//! option and graceful-shutdown behavior.
//!
//! # How a restart works
//!
//! 1. The first process binds the public listener, creates a local control
//!    endpoint, and writes a discovery file under its state directory.
//! 2. A new process validates its router, finds the active process, and asks
//!    it for a duplicate of the public listener. Until the new process reports
//!    ready, the old process keeps serving all connections; if the new process
//!    fails or crashes before ready, the old process is unaffected.
//! 3. Once ready, both processes serve from the same listening socket for the
//!    old process's handoff delay (2 seconds by default). If the new process
//!    crashes during this window, the old process stays active instead of
//!    draining.
//! 4. After the delay the old process atomically commits the handoff: the
//!    discovery file records a fenced offer, the new process claims it, and
//!    the old process stops accepting, drains its existing connections, and
//!    exits so its process memory is released. If the old process dies before
//!    commit, the new process takes ownership of the already-handed-over
//!    listener.
//!
//! Connections are served by `ruse-hyper` directly, not proxied, so streaming,
//! server-sent events, `WebSocket`s, and keep-alive behave normally. Graceful
//! shutdown itself lives in `ruse-hyper` and can be used without restarts
//! through [`ruse_hyper::serve`] and [`ruse_hyper::Serve::graceful_shutdown`].
//!
//! # Quick start
//!
//! Pass [`handoff`] as the listener to `ruse_hyper::serve` and run the app
//! normally:
//!
//! ```no_run
//! # use ruse::Router;
//! # async fn router() -> Router { Router::new() }
//! # async fn run() {
//! ruse_hyper::serve(
//!     ruse_restart::handoff("0.0.0.0:3000"),
//!     router().await,
//! )
//! .await
//! .unwrap();
//! # }
//! ```
//!
//! Start the new build while the old one is still running. The app's main
//! normally returns after the server future resolves, which ends the retired
//! process.
//!
//! # Configuration
//!
//! Restart-specific options are builder methods on [`Handoff`]. Server options
//! are unchanged builder methods on [`ruse_hyper::Serve`], so any new server
//! option is automatically available without being duplicated here:
//!
//! ```no_run
//! # use std::time::Duration;
//! # use ruse::Router;
//! # use ruse_hyper::UpgradeDrain;
//! # async fn run(router: Router) {
//! ruse_hyper::serve(
//!     ruse_restart::handoff("0.0.0.0:3000")
//!         .state_dir("/run/my-app")
//!         .handoff_delay(Duration::from_millis(500)),
//!     router,
//! )
//! .upgrades(UpgradeDrain::Immediate)
//! .connection_timeout(Duration::from_secs(10))
//! .await
//! .unwrap();
//! # }
//! ```
//!
//! Restart-specific configuration:
//!
//! - [`Handoff::state_dir`]: shared state directory for discovery files and the
//!   Unix control socket. Defaults to `ruse-restart` in `XDG_RUNTIME_DIR`,
//!   `XDG_STATE_HOME`, or `$HOME/.local/state` on Unix, under
//!   `LOCALAPPDATA` on Windows, or a per-user fallback in the system temporary
//!   directory. Both builds must use the same directory. On Unix it is
//!   restricted to the current user (0700 / 0600); on Windows it receives a
//!   protected owner-only DACL.
//! - [`Handoff::handoff_delay`]: how long a replacement stays healthy before
//!   the old process starts draining (default 2 seconds). The active old
//!   process reports its own delay in the handshake, so builds may differ.
//!
//! # Draining
//!
//! Draining is configured entirely on the [`ruse_hyper::Serve`] builder via
//! [`ruse_hyper::DrainOptions`] or its convenience methods. There are no
//! restart-specific drain options. For example:
//!
//! ```no_run
//! # use std::time::Duration;
//! # use ruse::Router;
//! # use ruse_hyper::UpgradeDrain;
//! # async fn run(router: Router) {
//! ruse_hyper::serve(ruse_restart::handoff("0.0.0.0:3000"), router)
//!     .upgrades(UpgradeDrain::Timeout(Duration::from_secs(10)))
//!     .connection_timeout(Duration::from_secs(10))
//!     .await
//!     .unwrap();
//! # }
//! ```
//!
//! The restart lifecycle triggers the server's graceful drain when a handoff
//! commits. The `ruse_hyper` builder defaults apply unless overridden:
//! `UpgradeDrain::Wait` for upgraded connections and no hard connection
//! timeout. Set a drain timeout appropriate for the app when bounded exits are
//! wanted.
//!
//! # Database locks, including SQLite
//!
//! During the handoff delay and drain the old and new processes are alive at
//! the same time, because the old process still needs its database for
//! in-flight requests while the new process starts up. Restarts handle
//! connections, not database locking.
//!
//! SQLite can be shared by both processes with WAL mode and a busy timeout:
//! both connections open the same database file, SQLite serializes writers,
//! and readers do not block writers. Set `PRAGMA journal_mode=WAL` and a
//! suitable `busy_timeout` in the app, keep write transactions short, and do
//! not hold a transaction across the handoff. If a database library instead
//! takes a process-exclusive lock on the file, the new process cannot
//! initialize until the old process exits; in that case the connection
//! handoff is still zero-downtime, but the app needs a database that supports
//! overlapping processes (or the old process must release the lock before the
//! new one starts).
//!
//! # Security
//!
//! Discovery files are validated as private to the current user on Unix and
//! Windows, control endpoints are authenticated with the recorded token/epoch
//! and peer process identity, and stale records are fenced and removed under
//! the state lock.
//!
//! # Errors
//!
//! `ruse_hyper::serve` returns [`ruse_hyper::ServeError`]: router validation
//! failures are [`ServeError::Validation`],
//! while listener/handoff failures are `ServeError::Io` (restart-specific
//! failures are wrapped as [`RestartError`] inside the I/O error source).
#![cfg_attr(not(windows), forbid(unsafe_code))]
#![cfg_attr(docsrs, feature(doc_cfg))]

mod config;
mod platform;
mod process;
mod protocol;
mod state;

use std::{fmt, io};

use ruse::ValidationError;
use ruse_hyper::ServeError;

pub use process::{Handoff, handoff};
pub use ruse_hyper::{DrainOptions, UpgradeDrain};

/// A failure from starting a restartable app.
#[derive(Debug)]
pub enum RestartError {
    /// The router did not pass [`ruse::Router::validate`], so it was never
    /// served and no handoff was attempted.
    Validation(ValidationError),
    /// A socket or discovery file operation failed.
    Io(io::Error),
    /// The handoff protocol failed or was interrupted.
    Protocol(String),
    /// The discovery file was malformed or failed security validation.
    State(String),
}

impl fmt::Display for RestartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(error) => write!(f, "the router is invalid: {error}"),
            Self::Io(error) => write!(f, "restart failed: {error}"),
            Self::Protocol(message) => write!(f, "restart handoff failed: {message}"),
            Self::State(message) => write!(f, "restart state is invalid: {message}"),
        }
    }
}

impl std::error::Error for RestartError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Validation(error) => Some(error),
            Self::Io(error) => Some(error),
            Self::Protocol(_) | Self::State(_) => None,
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
