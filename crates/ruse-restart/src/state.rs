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

/// The discovery file the active process leaves for a replacement.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StateFile {
    pub(crate) protocol: u32,
    pub(crate) public: SocketAddr,
    pub(crate) control: ControlEndpoint,
    pub(crate) token: String,
}

/// Removes the discovery file when its process stops, unless a newer process
/// has already taken it over.
#[derive(Debug)]
pub(crate) struct StateGuard {
    path: PathBuf,
    token: String,
}

impl StateGuard {
    pub(crate) fn new(path: PathBuf, token: String) -> Self {
        Self { path, token }
    }
}

impl Drop for StateGuard {
    fn drop(&mut self) {
        remove_if_token(&self.path, &self.token);
    }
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
                "the state directory is owned by another user",
            ));
        }
        if metadata.permissions().mode() & 0o077 != 0 {
            fs::set_permissions(state_dir, fs::Permissions::from_mode(0o700))?;
        }
    }
    #[cfg(not(unix))]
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
    if encoded.len() % 2 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid hex payload",
        ));
    }
    let mut bytes = Vec::with_capacity(encoded.len() / 2);
    let raw = encoded.as_bytes();
    for pair in raw.chunks_exact(2) {
        let high = hex_nibble(pair[0])?;
        let low = hex_nibble(pair[1])?;
        bytes.push((high << 4) | low);
    }
    Ok(bytes)
}

#[cfg(windows)]
pub(crate) fn hex_nibble(byte: u8) -> io::Result<u8> {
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

pub(crate) fn write_state(path: &Path, state: &StateFile) -> io::Result<StateGuard> {
    write_state_file(path, state)?;
    Ok(StateGuard::new(path.to_path_buf(), state.token.clone()))
}

pub(crate) fn write_state_file(path: &Path, state: &StateFile) -> io::Result<()> {
    let state_dir = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "state file path has no parent directory",
        )
    })?;
    prepare_state_dir(state_dir)?;
    let _lock = platform::lock_state_file(&state_dir.join(".lock"))?;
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
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

pub(crate) fn read_state(path: &Path) -> io::Result<Option<StateFile>> {
    read_state_unlocked(path)
}

/// Removes the discovery file if it still belongs to `token`.
///
/// Returns true when the file was removed.
pub(crate) fn remove_if_token(path: &Path, token: &str) -> bool {
    let Some(state_dir) = path.parent() else {
        return false;
    };
    let Ok(_lock) = platform::lock_state_file(&state_dir.join(".lock")) else {
        return false;
    };
    if let Ok(Some(state)) = read_state_unlocked(path)
        && state.token == token
    {
        return fs::remove_file(path).is_ok();
    }
    false
}
