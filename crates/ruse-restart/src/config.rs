use std::{path::PathBuf, time::Duration};

/// How long a replaced worker is given to drain before its connections are
/// closed.
pub(crate) const DEFAULT_DRAIN_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a newly ready worker must stay active before the previous worker
/// is told to drain.
pub(crate) const DEFAULT_HANDOFF_DELAY: Duration = Duration::from_secs(2);

/// What happens to existing WebSocket connections when their worker is
/// replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebSocketDrain {
    /// Close existing WebSocket connections as soon as the worker begins
    /// draining.
    Immediate,
    /// Keep existing WebSocket connections for this long after the worker
    /// begins draining, then close them.
    Timeout(Duration),
    /// Keep the replaced worker alive until all existing WebSocket connections
    /// disconnect. The supervisor's `drain_timeout` does not force them shut.
    UntilClosed,
}

/// Configuration shared by [`serve_with`](crate::serve_with) and
/// [`Supervisor::bind_with`](crate::Supervisor::bind_with).
///
/// Workers use `state_dir` and `websocket_drain`; supervisors use `state_dir`,
/// `drain_timeout` and `handoff_delay`. Passing the same configuration to both
/// is supported.
#[derive(Debug, Clone)]
pub struct Config {
    pub(crate) state_dir: Option<PathBuf>,
    pub(crate) drain_timeout: Duration,
    pub(crate) handoff_delay: Duration,
    pub(crate) websocket_drain: Option<WebSocketDrain>,
}

impl Default for Config {
    fn default() -> Self {
        Self::new()
    }
}

impl Config {
    /// Creates the default configuration.
    ///
    /// The state directory defaults to `ruse-restart` inside the platform's
    /// runtime/temporary directory (`XDG_RUNTIME_DIR` when set, otherwise the
    /// system temp directory). The drain timeout defaults to 30 seconds and
    /// the handoff delay to 2 seconds. `WebSocket`s drain under the supervisor's
    /// drain timeout unless [`Config::websocket_drain`] is set.
    pub fn new() -> Self {
        Self {
            state_dir: None,
            drain_timeout: DEFAULT_DRAIN_TIMEOUT,
            handoff_delay: DEFAULT_HANDOFF_DELAY,
            websocket_drain: None,
        }
    }

    /// Sets where the supervisor writes its control endpoint and token.
    ///
    /// The supervisor and its workers must agree on this directory. Override
    /// it when they run with different temporary directories, for example
    /// when the supervisor is a system service.
    #[must_use]
    pub fn state_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.state_dir = Some(path.into());
        self
    }

    /// Sets how long a replaced worker is allowed to drain existing
    /// connections before the supervisor closes them.
    #[must_use]
    pub fn drain_timeout(mut self, timeout: Duration) -> Self {
        self.drain_timeout = timeout;
        self
    }

    /// Sets how long a new worker must stay alive before the previous worker
    /// starts draining.
    ///
    /// While the new worker is active and the previous worker is on standby,
    /// a crash of the new worker makes the supervisor route new connections
    /// back to the previous worker instead of draining it.
    #[must_use]
    pub fn handoff_delay(mut self, delay: Duration) -> Self {
        self.handoff_delay = delay;
        self
    }

    /// Sets how existing WebSocket connections drain when their worker is
    /// replaced.
    ///
    /// When unset, `WebSocket`s are kept open until the supervisor's
    /// `drain_timeout` closes the worker's connections. Use
    /// [`WebSocketDrain::Immediate`] to close them as soon as draining starts,
    /// [`WebSocketDrain::Timeout`] to choose their own timeout, or
    /// [`WebSocketDrain::UntilClosed`] to keep the replaced worker alive until
    /// every WebSocket client disconnects.
    #[must_use]
    pub fn websocket_drain(mut self, drain: WebSocketDrain) -> Self {
        self.websocket_drain = Some(drain);
        self
    }

    pub(crate) fn state_dir_path(&self) -> PathBuf {
        self.state_dir.clone().unwrap_or_else(default_state_dir)
    }
}

fn default_state_dir() -> PathBuf {
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR")
        && !runtime.is_empty()
    {
        return PathBuf::from(runtime).join("ruse-restart");
    }
    std::env::temp_dir().join("ruse-restart")
}
