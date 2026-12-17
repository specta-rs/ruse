//! Shared `ETag` handling for endpoints serving a fixed representation.

use std::fmt::Write;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use specta::Type;

/// The request headers used to revalidate a cached representation.
#[derive(Deserialize, Type)]
pub(crate) struct ConditionalHeaders {
    /// Every `If-None-Match` field line.
    ///
    /// RFC 9110 combines repeated field lines into one comma-separated list,
    /// which is why this is a list rather than one string.
    #[serde(rename = "if-none-match")]
    pub(crate) if_none_match: Option<Vec<String>>,
}

/// The headers every representation response carries.
#[derive(Serialize, Type)]
pub(crate) struct EntityHeaders {
    pub(crate) etag: String,
}

impl EntityHeaders {
    pub(crate) fn new(etag: String) -> Self {
        Self { etag }
    }

    /// Whether an `If-None-Match` header matches this strong `ETag`.
    pub(crate) fn matches(&self, headers: &ConditionalHeaders) -> bool {
        headers
            .if_none_match
            .as_deref()
            .is_some_and(|values| values.iter().any(|value| etag_matches(value, &self.etag)))
    }
}

/// A strong `ETag` for the exact bytes of a representation.
pub(crate) fn etag(bytes: &[u8]) -> String {
    format!("\"{}\"", hex(&Sha256::digest(bytes)))
}

/// Whether an `If-None-Match` value matches the current strong `ETag`.
fn etag_matches(if_none_match: &str, etag: &str) -> bool {
    if_none_match.split(',').any(|candidate| {
        let candidate = candidate.trim();
        candidate == "*" || candidate.strip_prefix("W/").unwrap_or(candidate) == etag
    })
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(&mut out, "{byte:02x}").expect("writing to a String cannot fail");
    }
    out
}
