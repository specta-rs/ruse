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

/// The discovery file describing the current (or offered) owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StateFile {
    pub(crate) protocol: u32,
    pub(crate) public: SocketAddr,
    pub(crate) control: ControlEndpoint,
    pub(crate) token: String,
    /// Monotonic fencing generation. Every offer, claim, restore, or takeover
    /// advances the epoch so stale handoffs cannot overwrite newer state.
    pub(crate) epoch: u64,
    /// True once the process named by this record has accepted ownership.
    pub(crate) accepted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClaimResult {
    Claimed,
    AlreadyAccepted,
    Aborted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OfferCheck {
    NewAccepted(StateFile),
    RestoredOld(StateFile),
    OldStillOwner(StateFile),
    Superseded(StateFile),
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
    #[cfg(windows)]
    {
        fs::create_dir_all(state_dir)?;
        platform::secure_private_path(state_dir)?;
        platform::validate_private_path(state_dir)?;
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

fn state_lock_path(path: &Path) -> io::Result<PathBuf> {
    let state_dir = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "state file path has no parent directory",
        )
    })?;
    prepare_state_dir(state_dir)?;
    Ok(state_dir.join(".lock"))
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

/// Writes a fresh discovery file for a new active process.
pub(crate) fn write_state(path: &Path, state: &StateFile) -> io::Result<()> {
    let lock_path = state_lock_path(path)?;
    let _lock = platform::lock_state_file(&lock_path)?;
    write_state_at_locked(path, state)
}

/// Atomically replaces the old owner's state with an offered new owner.
pub(crate) fn offer_state(
    path: &Path,
    expected_token: &str,
    expected_epoch: u64,
    offered: &StateFile,
) -> io::Result<bool> {
    let lock_path = state_lock_path(path)?;
    let _lock = platform::lock_state_file(&lock_path)?;
    let Some(current) = read_state_unlocked(path)? else {
        return Ok(false);
    };
    if current.token != expected_token || current.epoch != expected_epoch || !current.accepted {
        return Ok(false);
    }
    write_state_at_locked(path, offered)?;
    Ok(true)
}

/// Claims an offered state for the new owner.
pub(crate) fn claim_state(path: &Path, new_token: &str, new_epoch: u64) -> io::Result<ClaimResult> {
    let lock_path = state_lock_path(path)?;
    let _lock = platform::lock_state_file(&lock_path)?;
    let Some(mut current) = read_state_unlocked(path)? else {
        return Ok(ClaimResult::Aborted);
    };
    if current.token != new_token || current.epoch != new_epoch {
        return Ok(ClaimResult::Aborted);
    }
    if current.accepted {
        return Ok(ClaimResult::AlreadyAccepted);
    }
    current.accepted = true;
    write_state_at_locked(path, &current)?;
    Ok(ClaimResult::Claimed)
}

/// Takes over ownership when the previous owner is gone and its state is still
/// recorded.
pub(crate) fn takeover_if_old(
    path: &Path,
    old_token: &str,
    old_epoch: u64,
    new_state: &StateFile,
) -> io::Result<bool> {
    let lock_path = state_lock_path(path)?;
    let _lock = platform::lock_state_file(&lock_path)?;
    let Some(current) = read_state_unlocked(path)? else {
        return Ok(false);
    };
    if current.token != old_token || current.epoch != old_epoch || !current.accepted {
        return Ok(false);
    }
    write_state_at_locked(path, new_state)?;
    Ok(true)
}

/// Resolves an offered handoff after the old process stops waiting for
/// `Committed`: if the new owner accepted, the offer stands; otherwise the old
/// process restores itself with a bumped epoch.
pub(crate) fn finalize_offer(
    path: &Path,
    new_token: &str,
    new_epoch: u64,
    old_restored: &StateFile,
) -> io::Result<OfferCheck> {
    let lock_path = state_lock_path(path)?;
    let _lock = platform::lock_state_file(&lock_path)?;
    let Some(current) = read_state_unlocked(path)? else {
        write_state_at_locked(path, old_restored)?;
        return Ok(OfferCheck::RestoredOld(old_restored.clone()));
    };
    if current.token == new_token {
        if current.epoch == new_epoch {
            if current.accepted {
                return Ok(OfferCheck::NewAccepted(current));
            }
            write_state_at_locked(path, old_restored)?;
            return Ok(OfferCheck::RestoredOld(old_restored.clone()));
        }
        return Ok(OfferCheck::Superseded(current));
    }
    if current.token == old_restored.token {
        if current.epoch >= old_restored.epoch {
            return Ok(OfferCheck::RestoredOld(current));
        }
        return Ok(OfferCheck::OldStillOwner(current));
    }
    Ok(OfferCheck::Superseded(current))
}

pub(crate) fn commit_accepted(path: &Path, new_token: &str, new_epoch: u64) -> io::Result<bool> {
    let lock_path = state_lock_path(path)?;
    let _lock = platform::lock_state_file(&lock_path)?;
    let Some(current) = read_state_unlocked(path)? else {
        return Ok(false);
    };
    Ok(current.token == new_token && current.epoch == new_epoch && current.accepted)
}

/// Restores the old owner while the discovery file still describes the
/// expected token and epoch, assigning the old owner an epoch strictly above the
/// current record so abandoned offers and takeovers stay fenced.
pub(crate) fn restore_old_fenced(
    path: &Path,
    expected_token: &str,
    expected_epoch: u64,
    expected_accepted: Option<bool>,
    old_template: &StateFile,
) -> io::Result<Option<StateFile>> {
    let lock_path = state_lock_path(path)?;
    let _lock = platform::lock_state_file(&lock_path)?;
    let Some(current) = read_state_unlocked(path)? else {
        return Ok(None);
    };
    if current.token != expected_token
        || current.epoch != expected_epoch
        || expected_accepted.is_some_and(|accepted| current.accepted != accepted)
    {
        return Ok(None);
    }
    let next_epoch = current.epoch.checked_add(1).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "discovery file epoch cannot be advanced",
        )
    })?;
    let epoch = old_template.epoch.max(next_epoch);
    if epoch > u64::MAX - 4 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "discovery file epoch cannot be advanced",
        ));
    }
    let restored = StateFile {
        epoch,
        accepted: true,
        ..old_template.clone()
    };
    write_state_at_locked(path, &restored)?;
    Ok(Some(restored))
}

/// Writes a discovery file only if no record currently exists.
pub(crate) fn write_if_absent(path: &Path, state: &StateFile) -> io::Result<bool> {
    let lock_path = state_lock_path(path)?;
    let _lock = platform::lock_state_file(&lock_path)?;
    if read_state_unlocked(path)?.is_some() {
        return Ok(false);
    }
    write_state_at_locked(path, state)?;
    Ok(true)
}

/// Removes a discovery record only if it still matches the stale snapshot.
pub(crate) fn remove_stale_if_matches(
    path: &Path,
    expected_token: &str,
    expected_epoch: u64,
) -> io::Result<bool> {
    let lock_path = state_lock_path(path)?;
    let _lock = platform::lock_state_file(&lock_path)?;
    let Some(current) = read_state_unlocked(path)? else {
        return Ok(false);
    };
    if current.token != expected_token || current.epoch != expected_epoch {
        return Ok(false);
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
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

pub(crate) fn remove_if_token(path: &Path, token: &str) -> bool {
    let Ok(lock_path) = state_lock_path(path) else {
        return false;
    };
    let Ok(_lock) = platform::lock_state_file(&lock_path) else {
        return false;
    };
    if let Ok(Some(state)) = read_state_unlocked(path)
        && state.token == token
    {
        return fs::remove_file(path).is_ok();
    }
    false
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

    fn state(dir: &Path, token_byte: u8, epoch: u64, accepted: bool) -> StateFile {
        let token = char::from(token_byte).to_string().repeat(64);
        StateFile {
            protocol: 3,
            public: "127.0.0.1:3000".parse().unwrap(),
            control: ControlEndpoint::Unix {
                path: dir.join(format!("s-{}.sock", &token[..16])),
            },
            token,
            epoch,
            accepted,
        }
    }

    #[test]
    fn superseded_records_do_not_count_as_committed_and_can_be_fenced() {
        let dir = temp_dir();
        prepare_state_dir(&dir).unwrap();
        let address = "127.0.0.1:3000".parse().unwrap();
        let path = state_path(&dir, address);
        let old = state(&dir, b'a', 1, true);
        write_state(&path, &old).unwrap();
        let offered = state(&dir, b'b', 2, false);
        assert!(offer_state(&path, &old.token, old.epoch, &offered).unwrap());
        let old_restored = StateFile {
            epoch: 3,
            accepted: true,
            ..old.clone()
        };
        let superseding = state(&dir, b'c', 3, false);
        write_state(&path, &superseding).unwrap();

        let check = finalize_offer(&path, &offered.token, offered.epoch, &old_restored).unwrap();
        assert!(
            matches!(check, OfferCheck::Superseded(current) if !current.accepted && current.epoch > offered.epoch)
        );

        let restored = restore_old_fenced(
            &path,
            &superseding.token,
            superseding.epoch,
            Some(false),
            &old_restored,
        )
        .unwrap()
        .expect("the old owner is restored above the superseding epoch");
        assert_eq!(restored.epoch, 4);
        assert_eq!(restored.token, old.token);
        assert_eq!(read_state(&path).unwrap().unwrap(), restored);
        assert!(
            restore_old_fenced(
                &path,
                &superseding.token,
                superseding.epoch,
                Some(false),
                &old_restored,
            )
            .unwrap()
            .is_none()
        );

        let accepted = StateFile {
            accepted: true,
            ..superseding.clone()
        };
        write_state(&path, &accepted).unwrap();
        let check = finalize_offer(&path, &offered.token, offered.epoch, &old_restored).unwrap();
        assert!(matches!(check, OfferCheck::Superseded(current) if current.accepted));
        let restored = restore_old_fenced(
            &path,
            &accepted.token,
            accepted.epoch,
            Some(true),
            &old_restored,
        )
        .unwrap()
        .expect("an unreachable accepted owner can still be fenced by the old owner");
        assert_eq!(restored.epoch, 4);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_cleanup_does_not_remove_a_replaced_record() {
        let dir = temp_dir();
        prepare_state_dir(&dir).unwrap();
        let address = "127.0.0.1:3000".parse().unwrap();
        let path = state_path(&dir, address);
        let stale = state(&dir, b'a', 1, true);
        write_state(&path, &stale).unwrap();
        let fresh = state(&dir, b'b', 2, true);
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
