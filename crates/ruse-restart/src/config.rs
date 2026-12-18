use std::{path::PathBuf, time::Duration};

/// How long a replaced worker is given to drain before its connections are
/// closed.
pub(crate) const DEFAULT_DRAIN_TIMEOUT: Duration = Duration::from_secs(30);

/// Configuration shared by [`serve_with`](crate::serve_with) and
/// [`Supervisor::bind_with`](crate::Supervisor::bind_with).
#[derive(Debug, Clone)]
pub struct Config {
    pub(crate) state_dir: Option<PathBuf>,
    pub(crate) drain_timeout: Duration,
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
    /// system temp directory). The drain timeout defaults to 30 seconds.
    pub fn new() -> Self {
        Self {
            state_dir: None,
            drain_timeout: DEFAULT_DRAIN_TIMEOUT,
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
