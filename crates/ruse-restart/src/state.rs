use std::{
    fmt::Write as _,
    fs::{self, OpenOptions},
    io::{self, Write as _},
    net::SocketAddr,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

/// The discovery file a supervisor leaves for workers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StateFile {
    pub(crate) protocol: u32,
    pub(crate) public: SocketAddr,
    pub(crate) control: SocketAddr,
    pub(crate) token: String,
}

/// Removes the discovery file when the supervisor stops.
#[derive(Debug)]
pub(crate) struct StateGuard {
    path: PathBuf,
    token: String,
}

impl Drop for StateGuard {
    fn drop(&mut self) {
        remove_if_token(&self.path, &self.token);
    }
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
    let mut token = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut token, "{byte:02x}");
    }
    Ok(token)
}

pub(crate) fn write_state(state_dir: &Path, state: &StateFile) -> io::Result<StateGuard> {
    fs::create_dir_all(state_dir)?;
    let path = state_path(state_dir, state.public);
    let temp = state_dir.join(format!(".tmp-{}-{}", std::process::id(), state.token));
    let bytes = serde_json::to_vec(state).map_err(io::Error::other)?;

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
        if let Err(error) = fs::rename(&temp, &path) {
            // Windows does not replace an existing file with rename.
            if path.exists() {
                let _ = fs::remove_file(&path);
                fs::rename(&temp, &path)?;
            } else {
                return Err(error);
            }
        }
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    write_result?;

    Ok(StateGuard {
        path,
        token: state.token.clone(),
    })
}

pub(crate) fn read_state(path: &Path) -> io::Result<Option<StateFile>> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) fn remove_if_token(path: &Path, token: &str) {
    if let Ok(Some(state)) = read_state(path)
        && state.token == token
    {
        let _ = fs::remove_file(path);
    }
}
