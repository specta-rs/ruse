//! Shared `ETag` handling for endpoints serving a fixed representation.

use std::fmt::Write;

use http::{HeaderMap, header::IF_NONE_MATCH};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use specta::Type;

/// The request headers used to revalidate a cached representation.
#[derive(Debug, Deserialize, Type)]
pub struct ConditionalHeaders {
    /// Every `If-None-Match` field line.
    ///
    /// RFC 9110 combines repeated field lines into one comma-separated list,
    /// which is why this is a list rather than one string.
    #[serde(rename = "if-none-match")]
    pub if_none_match: Option<Vec<String>>,
}

/// The headers every representation response carries.
#[derive(Debug, Serialize, Type)]
pub struct EntityHeaders {
    /// The strong `ETag` for the representation.
    pub etag: String,
}

impl EntityHeaders {
    /// Creates the headers for a representation with `etag`.
    pub fn new(etag: String) -> Self {
        Self { etag }
    }

    /// Whether an `If-None-Match` request header matches this strong `ETag`.
    pub fn matches(&self, headers: &ConditionalHeaders) -> bool {
        headers
            .if_none_match
            .as_deref()
            .is_some_and(|values| values.iter().any(|value| etag_matches(value, &self.etag)))
    }

    /// Whether the `If-None-Match` values in `headers` match this strong `ETag`.
    ///
    /// This is the raw-header form for handlers that do not use the typed
    /// request headers, such as a router fallback serving static files.
    pub fn matches_headers(&self, headers: &HeaderMap) -> bool {
        headers.get_all(IF_NONE_MATCH).iter().any(|value| {
            value
                .to_str()
                .is_ok_and(|value| etag_matches(value, &self.etag))
        })
    }
}

/// A strong `ETag` for the exact bytes of a representation.
pub fn etag(bytes: &[u8]) -> String {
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
