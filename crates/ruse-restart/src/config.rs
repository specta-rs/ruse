use std::{path::PathBuf, time::Duration};

/// How long a new process must stay healthy before the old process drains.
pub(crate) const DEFAULT_HANDOFF_DELAY: Duration = Duration::from_secs(2);

/// Upper bound accepted for a configured handoff delay.
pub(crate) const MAX_HANDOFF_DELAY: Duration = Duration::from_hours(24);

pub(crate) fn default_state_dir() -> PathBuf {
    let candidate = default_state_dir_candidate();
    crate::platform::shorten_default_state_dir(candidate)
}

fn default_state_dir_candidate() -> PathBuf {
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
