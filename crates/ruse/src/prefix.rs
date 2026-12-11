//! Prefix validation and joining.

/// Whether `prefix` is a valid prefix.
///
/// A prefix starts with `/` and never ends with `/`, so joining it with a
/// path is plain concatenation.
pub(crate) fn is_valid(prefix: &str) -> bool {
    prefix.starts_with('/') && !prefix.ends_with('/')
}

/// Joins a prefix and a path.
///
/// A path of `/` (or an empty path) becomes the prefix itself, so an
/// endpoint's root path doesn't create a trailing slash.
pub(crate) fn join(prefix: &str, path: &str) -> String {
    if path == "/" || path.is_empty() {
        prefix.to_owned()
    } else {
        format!("{prefix}{path}")
    }
}
