use std::{
    fmt::Write as _,
    fs::{self, OpenOptions},
    io::{self, Write as _},
    net::SocketAddr,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::platform;

/// How a process's control listener can be reached.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum ControlEndpoint {
    #[cfg(unix)]
    Unix { path: PathBuf },
    #[cfg(windows)]
    Tcp { address: SocketAddr },
}

/// The discovery file describing the active owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StateFile {
    pub(crate) protocol: u32,
    pub(crate) public: SocketAddr,
    #[serde(default)]
    pub(crate) pid: u32,
    pub(crate) control: ControlEndpoint,
    pub(crate) token: String,
    /// Monotonic fencing generation. Every adoption or restore advances the
    /// epoch so stale handoffs cannot overwrite newer state.
    pub(crate) epoch: u64,
}

pub(crate) fn prepare_state_dir(state_dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};

        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(state_dir)?;

        let metadata = fs::symlink_metadata(state_dir)?;
        if metadata.file_type().is_symlink() || !metadata.file_type().is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the state directory must be a real directory",
            ));
        }
        let uid = rustix::process::geteuid().as_raw();
        if metadata.uid() != uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "the state directory `{}` is owned by another user; set `.state_dir(...)` to a directory owned by the current user, such as `/run/my-app`",
                    state_dir.display(),
                ),
            ));
        }
        if metadata.permissions().mode() & 0o077 != 0 {
            fs::set_permissions(state_dir, fs::Permissions::from_mode(0o700))?;
        }
    }
    #[cfg(windows)]
    {
        fs::create_dir_all(state_dir)?;
        platform::ensure_private_path(state_dir)?;
    }
    #[cfg(not(any(unix, windows)))]
    fs::create_dir_all(state_dir)?;
    Ok(())
}

pub(crate) fn state_path(state_dir: &Path, address: SocketAddr) -> PathBuf {
    let mut name = String::with_capacity(address.to_string().len() * 2 + 5);
    for byte in address.to_string().as_bytes() {
        let _ = write!(&mut name, "{byte:02x}");
    }
    name.push_str(".json");
    state_dir.join(name)
}

pub(crate) fn generate_token() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
    Ok(hex_encode(&bytes))
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut encoded, "{byte:02x}");
    }
    encoded
}

#[cfg(windows)]
pub(crate) fn hex_decode(encoded: &str) -> io::Result<Vec<u8>> {
    if !encoded.len().is_multiple_of(2) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid hex payload",
        ));
    }
    let mut bytes = Vec::with_capacity(encoded.len() / 2);
    let raw = encoded.as_bytes();
    for pair in raw.as_chunks::<2>().0 {
        let high = hex_nibble(pair[0])?;
        let low = hex_nibble(pair[1])?;
        bytes.push((high << 4) | low);
    }
    Ok(bytes)
}

#[cfg(windows)]
fn hex_nibble(byte: u8) -> io::Result<u8> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid hex digit",
        )),
    }
}

fn with_lock<T>(path: &Path, f: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    let state_dir = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "state file path has no parent directory",
        )
    })?;
    let lock_path = state_dir.join(".lock");
    let _lock = platform::lock_state_file(&lock_path)?;
    f()
}

fn write_state_at_locked(path: &Path, state: &StateFile) -> io::Result<()> {
    let state_dir = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "state file path has no parent directory",
        )
    })?;
    let bytes = serde_json::to_vec(state).map_err(io::Error::other)?;

    let mut suffix = [0u8; 8];
    getrandom::fill(&mut suffix).map_err(|error| io::Error::other(error.to_string()))?;
    let temp = state_dir.join(format!(
        ".tmp-{}-{}",
        std::process::id(),
        hex_encode(&suffix)
    ));

    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let write_result = (|| {
        let mut file = options.open(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        platform::replace_file(&temp, path)
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    write_result
}

fn epoch_overflow() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "discovery file epoch cannot be advanced",
    )
}

/// Writes a fresh discovery file for a new active process.
pub(crate) fn write_state(path: &Path, state: &StateFile) -> io::Result<()> {
    with_lock(path, || write_state_at_locked(path, state))
}

/// Replaces the recorded owner only if it still matches the expected token and
/// epoch. This is the single commit point for adopting ownership.
pub(crate) fn adopt_state(
    path: &Path,
    expected_token: &str,
    expected_epoch: u64,
    new_state: &StateFile,
) -> io::Result<bool> {
    with_lock(path, || {
        let Some(current) = read_state_unlocked(path)? else {
            return Ok(false);
        };
        if current.token != expected_token || current.epoch != expected_epoch {
            return Ok(false);
        }
        write_state_at_locked(path, new_state)?;
        Ok(true)
    })
}

/// Restores the old owner if the record still matches `expected` (or is absent
/// when `expected` is `None`), advancing the epoch above both the old and
/// current records so stale handoffs stay fenced.
pub(crate) fn restore_old(
    path: &Path,
    expected: Option<(&str, u64)>,
    old: &StateFile,
) -> io::Result<Option<StateFile>> {
    with_lock(path, || {
        let current = read_state_unlocked(path)?;
        let matches = match (&current, expected) {
            (None, None) => true,
            (Some(current), Some((token, epoch))) => {
                current.token == token && current.epoch == epoch
            }
            _ => false,
        };
        if !matches {
            return Ok(None);
        }
        let old_next = old.epoch.checked_add(1).ok_or_else(epoch_overflow)?;
        let epoch = match &current {
            Some(current) => old_next.max(current.epoch.checked_add(1).ok_or_else(epoch_overflow)?),
            None => old_next,
        };
        let restored = StateFile {
            epoch,
            ..old.clone()
        };
        write_state_at_locked(path, &restored)?;
        Ok(Some(restored))
    })
}

pub(crate) fn is_owner(path: &Path, token: &str, epoch: u64) -> io::Result<bool> {
    with_lock(path, || {
        let Some(current) = read_state_unlocked(path)? else {
            return Ok(false);
        };
        Ok(current.token == token && current.epoch == epoch)
    })
}

fn remove_if_locked(path: &Path, matches: impl FnOnce(&StateFile) -> bool) -> io::Result<bool> {
    with_lock(path, || {
        let Some(current) = read_state_unlocked(path)? else {
            return Ok(false);
        };
        if !matches(&current) {
            return Ok(false);
        }
        match fs::remove_file(path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    })
}

/// Removes a discovery record only if it still matches the stale snapshot.
pub(crate) fn remove_stale_if_matches(
    path: &Path,
    expected_token: &str,
    expected_epoch: u64,
) -> io::Result<bool> {
    remove_if_locked(path, |current| {
        current.token == expected_token && current.epoch == expected_epoch
    })
}

pub(crate) fn remove_if_token(path: &Path, token: &str) -> bool {
    remove_if_locked(path, |current| current.token == token).unwrap_or(false)
}

pub(crate) fn read_state(path: &Path) -> io::Result<Option<StateFile>> {
    read_state_unlocked(path)
}

fn read_state_unlocked(path: &Path) -> io::Result<Option<StateFile>> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the discovery file must be a regular file",
            ));
        }
        if metadata.uid() != rustix::process::geteuid().as_raw() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the discovery file is owned by another user",
            ));
        }
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the discovery file is accessible by other users",
            ));
        }
    }
    #[cfg(windows)]
    match fs::symlink_metadata(path) {
        Ok(_) => platform::validate_private_path(path)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}
#[cfg(all(test, unix))]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static NEXT: AtomicU64 = AtomicU64::new(1);

    fn temp_dir() -> PathBuf {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("ruse-state-test-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn state(dir: &Path, token_byte: u8, epoch: u64) -> StateFile {
        let token = char::from(token_byte).to_string().repeat(64);
        StateFile {
            protocol: 7,
            public: "127.0.0.1:3000".parse().unwrap(),
            pid: std::process::id(),
            control: ControlEndpoint::Unix {
                path: dir.join(format!("s-{}.sock", &token[..16])),
            },
            token,
            epoch,
        }
    }

    #[test]
    fn state_transitions_are_fenced() {
        let dir = temp_dir();
        prepare_state_dir(&dir).unwrap();
        let address = "127.0.0.1:3000".parse().unwrap();
        let path = state_path(&dir, address);
        let old = state(&dir, b'a', 1);
        let new = state(&dir, b'b', 2);
        let third = state(&dir, b'c', 3);
        write_state(&path, &old).unwrap();

        assert!(!adopt_state(&path, &new.token, new.epoch, &new).unwrap());
        assert_eq!(read_state(&path).unwrap().unwrap(), old);
        assert!(adopt_state(&path, &old.token, old.epoch, &new).unwrap());
        assert_eq!(read_state(&path).unwrap().unwrap(), new);
        assert!(!adopt_state(&path, &old.token, old.epoch, &third).unwrap());
        assert!(adopt_state(&path, &new.token, new.epoch, &third).unwrap());
        assert!(is_owner(&path, &third.token, third.epoch).unwrap());
        assert!(!is_owner(&path, &old.token, old.epoch).unwrap());

        let restored = restore_old(&path, Some((&third.token, third.epoch)), &old)
            .unwrap()
            .expect("the old owner is restored above the superseding epoch");
        assert_eq!(restored.epoch, 4);
        assert_eq!(restored.token, old.token);
        assert_eq!(read_state(&path).unwrap().unwrap(), restored);
        assert!(
            restore_old(&path, Some((&third.token, third.epoch)), &old)
                .unwrap()
                .is_none()
        );

        fs::remove_file(&path).unwrap();
        let restored = restore_old(&path, None, &old).unwrap().unwrap();
        assert_eq!(restored.epoch, 2);
        assert!(restore_old(&path, None, &old).unwrap().is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_cleanup_does_not_remove_a_replaced_record() {
        let dir = temp_dir();
        prepare_state_dir(&dir).unwrap();
        let address = "127.0.0.1:3000".parse().unwrap();
        let path = state_path(&dir, address);
        let stale = state(&dir, b'a', 1);
        write_state(&path, &stale).unwrap();
        let fresh = state(&dir, b'b', 2);
        write_state(&path, &fresh).unwrap();
        assert!(
            !remove_stale_if_matches(&path, &stale.token, stale.epoch).unwrap(),
            "cleanup must not unlink a newer state that replaced the stale snapshot"
        );
        assert_eq!(read_state(&path).unwrap().unwrap(), fresh);
        assert!(remove_stale_if_matches(&path, &fresh.token, fresh.epoch).unwrap());
        assert!(read_state(&path).unwrap().is_none());
        let _ = fs::remove_dir_all(&dir);
    }
}
