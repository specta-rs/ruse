use std::{path::PathBuf, time::Duration};

/// How long a replaced process is given to drain non-upgraded connections
/// before they are closed.
pub(crate) const DEFAULT_DRAIN_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a new process must stay healthy before the old process drains.
pub(crate) const DEFAULT_HANDOFF_DELAY: Duration = Duration::from_secs(2);
/// Upper bound accepted for a configured handoff delay.
pub(crate) const MAX_HANDOFF_DELAY: Duration = Duration::from_hours(24);

/// What happens to existing WebSocket connections when their process is
/// replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebSocketDrain {
    /// Close existing WebSocket connections as soon as the replaced process
    /// begins draining.
    Immediate,
    /// Keep existing WebSocket connections for this long after draining
    /// begins, then close them.
    Timeout(Duration),
    /// Keep the replaced process alive until all existing WebSocket
    /// connections disconnect. Non-WebSocket connections still respect
    /// [`Config::drain_timeout`].
    UntilClosed,
}

/// Configuration for [`serve_with`](crate::serve_with).
#[derive(Debug, Clone)]
pub struct Config {
    pub(crate) state_dir: Option<PathBuf>,
    pub(crate) drain_timeout: Duration,
    pub(crate) handoff_delay: Duration,
    pub(crate) websocket_drain: Option<WebSocketDrain>,
    pub(crate) websocket_close_grace: Option<Duration>,
}

impl Default for Config {
    fn default() -> Self {
        Self::new()
    }
}

impl Config {
    /// Creates the default configuration.
    ///
    /// The state directory defaults to `ruse-restart` inside
    /// `XDG_RUNTIME_DIR`, `XDG_STATE_HOME`, or `$HOME/.local/state` on Unix,
    /// under `LOCALAPPDATA` on Windows, and falls back to a per-user
    /// `ruse-restart-<id>` directory under the system temporary directory.
    /// The drain timeout defaults to 30 seconds, the handoff delay to 2
    /// seconds, and `WebSocket`s follow the drain timeout unless
    /// [`Config::websocket_drain`] is set.
    pub fn new() -> Self {
        Self {
            state_dir: None,
            drain_timeout: DEFAULT_DRAIN_TIMEOUT,
            handoff_delay: DEFAULT_HANDOFF_DELAY,
            websocket_drain: None,
            websocket_close_grace: None,
        }
    }

    /// Sets where the active process writes its discovery file and control
    /// endpoint.
    ///
    /// Old and new builds must use the same directory. Override it when the
    /// default temporary directory is not shared or is too long for a Unix
    /// socket path. The directory is restricted to the current user: on Unix
    /// permissions are enforced (0700 for the directory, 0600 for files) and
    /// on Windows the directory receives a protected owner-only DACL.
    #[must_use]
    pub fn state_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.state_dir = Some(path.into());
        self
    }

    /// Sets how long non-WebSocket connections may drain after replacement
    /// before they are force-closed. Also the default WebSocket timeout when
    /// [`Config::websocket_drain`] is unset.
    #[must_use]
    pub fn drain_timeout(mut self, timeout: Duration) -> Self {
        self.drain_timeout = timeout;
        self
    }

    /// Sets how long a new process must stay connected after becoming ready
    /// before the old process starts draining.
    ///
    /// During this window both processes serve from the same listening socket;
    /// if the new process crashes or exits, the old process stays active as
    /// the sole owner instead of draining.
    #[must_use]
    pub fn handoff_delay(mut self, delay: Duration) -> Self {
        self.handoff_delay = delay.min(MAX_HANDOFF_DELAY);
        self
    }

    /// Sets how existing WebSocket connections drain when their process is
    /// replaced.
    ///
    /// When unset, `WebSocket`s follow [`Config::drain_timeout`]. Use
    /// [`WebSocketDrain::Immediate`] to close them as soon as draining starts,
    /// [`WebSocketDrain::Timeout`] for a WebSocket-specific timeout, or
    /// [`WebSocketDrain::UntilClosed`] to keep the replaced process alive
    /// until every WebSocket client disconnects.
    #[must_use]
    pub fn websocket_drain(mut self, drain: WebSocketDrain) -> Self {
        self.websocket_drain = Some(drain);
        self
    }

    /// Sets how long a draining WebSocket handler may take to flush a close
    /// frame and finish after its drain timeout before it is cancelled.
    ///
    /// Defaults to 250 milliseconds.
    #[must_use]
    pub fn websocket_close_grace(mut self, grace: Duration) -> Self {
        self.websocket_close_grace = Some(grace);
        self
    }

    pub(crate) fn state_dir_path(&self) -> PathBuf {
        self.state_dir.clone().unwrap_or_else(default_state_dir)
    }
}

fn default_state_dir() -> PathBuf {
    #[cfg(unix)]
    {
        if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR")
            && !runtime.is_empty()
        {
            return PathBuf::from(runtime).join("ruse-restart");
        }
        if let Some(state) = std::env::var_os("XDG_STATE_HOME")
            && !state.is_empty()
        {
            return PathBuf::from(state).join("ruse-restart");
        }
        if let Some(home) = std::env::var_os("HOME")
            && !home.is_empty()
        {
            return PathBuf::from(home).join(".local/state/ruse-restart");
        }
    }
    #[cfg(windows)]
    if let Some(local) = std::env::var_os("LOCALAPPDATA")
        && !local.is_empty()
    {
        return PathBuf::from(local).join("ruse-restart");
    }
    let suffix = format!("ruse-restart-{}", crate::platform::state_dir_user_suffix());
    std::env::temp_dir().join(suffix)
}
