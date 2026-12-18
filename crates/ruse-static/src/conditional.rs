//! Shared `ETag` handling for endpoints serving a fixed representation.
//!
//! [`StaticAssets`](crate::StaticAssets) uses these internally. They are public
//! so a typed endpoint that always returns the same bytes (a generated
//! document, a configuration blob, an embedded file) can support
//! `If-None-Match` revalidation the same way:
//!
//! 1. Compute the representation's [`etag`] once.
//! 2. Take [`ConditionalHeaders`] as the endpoint's
//!    headers input, `Input<(), (), H>`.
//! 3. Declare a `200` and a `304` response, both carrying [`EntityHeaders`].
//! 4. Return the `304` when [`EntityHeaders::matches`] is true.
//!
//! # Examples
//!
//! ```
//! use http::{Request, StatusCode};
//! use ruse::{Body, Endpoint, Responses, Router, WithHeaders, response, Input};
//! use ruse_static::conditional::{self, ConditionalHeaders, EntityHeaders};
//!
//! const GET_MOTD: Endpoint<
//!     Input<(), (), ConditionalHeaders>,
//!     (
//!         response::Ok<String, EntityHeaders>,
//!         response::NotModified<(), EntityHeaders>,
//!     ),
//! > = Endpoint::get("getMotd", "/motd");
//!
//! const MOTD: &str = "Welcome!";
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() {
//! let router = Router::new().with(GET_MOTD.handle(|request| async move {
//!     let headers = EntityHeaders::new(conditional::etag(MOTD.as_bytes()));
//!     if headers.matches(&request.headers) {
//!         return Ok(Responses::new(WithHeaders((), headers)));
//!     }
//!     Ok(Responses::new(WithHeaders(MOTD.to_owned(), headers)))
//! }));
//!
//! let first = router.handle(Request::get("/motd").body(Body::empty()).unwrap()).await;
//! assert_eq!(first.status(), StatusCode::OK);
//! let etag = first.headers()["etag"].clone();
//!
//! let again = Request::get("/motd").header("if-none-match", etag).body(Body::empty()).unwrap();
//! let second = router.handle(again).await;
//! assert_eq!(second.status(), StatusCode::NOT_MODIFIED);
//! assert!(second.into_body().collect().await.unwrap().is_empty());
//! # }
//! ```

use std::{fmt::Write, io::Read};

use http::{HeaderMap, HeaderValue, header::IF_NONE_MATCH};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use specta::Type;

/// The request headers used to revalidate a cached representation.
///
/// Use it as an endpoint's input through [`Input<(), (), ConditionalHeaders>`](ruse::Input)
/// and check it with [`EntityHeaders::matches`]. The header is optional, so
/// requests without it decode with `if_none_match: None`. See the
/// [module docs](self) for a complete endpoint.
#[derive(Debug, Deserialize, Type)]
pub struct ConditionalHeaders {
    /// Every `If-None-Match` field line.
    ///
    /// RFC 9110 combines repeated field lines into one comma-separated list,
    /// which is why this is a list rather than one string. Each line may
    /// itself hold several comma-separated tags.
    #[serde(rename = "if-none-match")]
    pub if_none_match: Option<Vec<String>>,
}

/// The headers every representation response carries.
///
/// Use it as the headers type of both the `200` and the `304` response, so
/// clients always learn the current `ETag`:
/// `response::Ok<T, EntityHeaders>` and `response::NotModified<(), EntityHeaders>`
/// (see [`ruse::response`]). It serialises as a single `etag` response header.
#[derive(Debug, Serialize, Type)]
pub struct EntityHeaders {
    /// The strong `ETag` for the representation, including its quotes, as
    /// returned by [`etag`].
    pub etag: String,
}

impl EntityHeaders {
    /// Creates the headers for a representation with `etag`.
    ///
    /// `etag` must be a quoted entity tag such as the one [`etag`] returns;
    /// it is sent as-is.
    pub fn new(etag: String) -> Self {
        Self { etag }
    }

    /// Whether an `If-None-Match` request header matches this strong `ETag`.
    ///
    /// Returns `true` when any listed tag equals this one, ignoring a `W/`
    /// weak prefix (`If-None-Match` uses weak comparison), or when any value
    /// is `*`. Returns `false` when the header is absent. A `true` result
    /// means the client's copy is current: answer `304 Not Modified`.
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse_static::{ConditionalHeaders, EntityHeaders, etag};
    ///
    /// let current = EntityHeaders::new(etag(b"hello"));
    /// let request = |values: &[&str]| ConditionalHeaders {
    ///     if_none_match: Some(values.iter().map(|value| (*value).to_owned()).collect()),
    /// };
    ///
    /// assert!(current.matches(&request(&[&current.etag])));
    /// assert!(current.matches(&request(&[&format!("\"stale\", W/{}", current.etag)])));
    /// assert!(current.matches(&request(&["*"])));
    /// assert!(!current.matches(&request(&["\"stale\""])));
    /// assert!(!current.matches(&ConditionalHeaders { if_none_match: None }));
    /// ```
    pub fn matches(&self, headers: &ConditionalHeaders) -> bool {
        headers
            .if_none_match
            .as_deref()
            .is_some_and(|values| values.iter().any(|value| etag_matches(value, &self.etag)))
    }

    /// Whether the `If-None-Match` values in `headers` match this strong `ETag`.
    ///
    /// This is the raw-header form for handlers that do not use the typed
    /// request headers, such as a router fallback serving static files. It
    /// checks every `If-None-Match` field line with the same rules as
    /// [`matches`](Self::matches); values that are not visible ASCII are
    /// skipped.
    ///
    /// # Examples
    ///
    /// ```
    /// use http::{HeaderMap, HeaderValue, header::IF_NONE_MATCH};
    /// use ruse_static::{EntityHeaders, etag};
    ///
    /// let current = EntityHeaders::new(etag(b"hello"));
    /// let mut headers = HeaderMap::new();
    /// assert!(!current.matches_headers(&headers));
    ///
    /// headers.append(IF_NONE_MATCH, HeaderValue::from_static("\"stale\""));
    /// headers.append(IF_NONE_MATCH, HeaderValue::from_str(&current.etag).unwrap());
    /// assert!(current.matches_headers(&headers));
    /// ```
    pub fn matches_headers(&self, headers: &HeaderMap) -> bool {
        headers.get_all(IF_NONE_MATCH).iter().any(|value| {
            value
                .to_str()
                .is_ok_and(|value| etag_matches(value, &self.etag))
        })
    }
}

/// A strong `ETag` for the exact bytes of a representation.
///
/// The tag is the lowercase hex SHA-256 of `bytes`, in double quotes, ready to
/// send as an `ETag` header value. Equal bytes always give the same tag, across
/// processes and builds, so caches stay valid across deploys that do not change
/// the content. Hashing reads every byte, so compute it once for fixed content
/// rather than per request.
///
/// # Examples
///
/// ```
/// let tag = ruse_static::etag(b"hello");
/// assert_eq!(
///     tag,
///     "\"2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824\"",
/// );
/// ```
pub fn etag(bytes: &[u8]) -> String {
    format!("\"{}\"", hex(&Sha256::digest(bytes)))
}

/// Computes a strong `ETag` while reading, without holding the whole stream.
pub(crate) fn etag_reader(reader: &mut impl Read) -> std::io::Result<(String, u64)> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                hasher.update(&buffer[..read]);
                total = total
                    .checked_add(read as u64)
                    .ok_or_else(|| std::io::Error::other("the file is too large to hash"))?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok((format!("\"{}\"", hex(&hasher.finalize())), total))
}

/// Whether any `If-None-Match` header matches `etag`.
pub(crate) fn etag_matches_headers(headers: &HeaderMap, etag: &HeaderValue) -> bool {
    let Ok(etag) = etag.to_str() else {
        return false;
    };
    headers
        .get_all(IF_NONE_MATCH)
        .iter()
        .any(|value| value.to_str().is_ok_and(|value| etag_matches(value, etag)))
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
