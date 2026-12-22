//! Brotli-compressed assets embedded in the binary.
//!
//! Compressing an asset at build time keeps it small in the binary. A client
//! that accepts `br` gets the embedded bytes as they are, with
//! `Content-Encoding: br`; any other client gets the bytes decompressed in
//! memory, once, on its first request.
//!
//! [`StaticAssets`](crate::StaticAssets) does this for [`BrotliFile`]s, which
//! [`bundled!`](crate::bundled) generates in release builds when
//! `ruse-static-build`'s `brotli` feature is enabled.
//!
//! Requires the `brotli` feature.
//! [`Precompressed`] and [`accepts_brotli`] are public so other crates that
//! embed a large asset (such as `ruse-openapi`'s documentation UIs) can serve
//! it the same way.

use std::{io::Read, sync::OnceLock};

use http::{HeaderMap, header::ACCEPT_ENCODING};
use ruse::bytes::Bytes;

/// One Brotli-compressed file compiled into the binary, for
/// [`StaticAssets::embedded_with_brotli`](crate::StaticAssets::embedded_with_brotli).
///
/// [`bundled!`](crate::bundled) generates these in release builds for files
/// that Brotli shrinks, so the binary holds the compressed bytes. Clients that
/// accept `br` are sent them as they are; others get them decompressed in
/// memory on first use.
///
/// The `ETag` and length describe the decompressed file, so the site can
/// answer requests (including `HEAD` and `304`s) without decompressing it.
///
/// # Examples
///
/// ```
/// use ruse_static::BrotliFile;
///
/// static FILES: &[BrotliFile] = &[BrotliFile {
///     path: "app.js",
///     // `printf 'console.log(1)' | brotli -q 11`
///     bytes: &[
///         0x8f, 0x06, 0x80, 0x63, 0x6f, 0x6e, 0x73, 0x6f, 0x6c, 0x65, 0x2e, 0x6c,
///         0x6f, 0x67, 0x28, 0x31, 0x29, 0x03,
///     ],
///     etag: "\"0a286891c11c056e1ab5bfc25bf5d6b2f5b06d38eac10944f678fd8a2e70c393\"",
///     len: 14,
/// }];
/// # assert_eq!(FILES[0].etag, ruse_static::etag(b"console.log(1)"));
/// ```
#[derive(Clone, Copy, Debug)]
pub struct BrotliFile {
    /// The file's path relative to the site root, using forward slashes.
    ///
    /// Matched the same way as [`EmbeddedFile::path`](crate::EmbeddedFile::path).
    pub path: &'static str,
    /// The file's contents, compressed with Brotli.
    pub bytes: &'static [u8],
    /// The strong `ETag` of the decompressed contents, including its quotes,
    /// as [`etag`](crate::etag) returns.
    ///
    /// The Brotli representation is sent with this tag plus a `-br` suffix
    /// inside the quotes, so the two representations never share a tag.
    pub etag: &'static str,
    /// The length of the decompressed contents, in bytes.
    pub len: u64,
}

/// A Brotli-compressed asset that is decompressed in memory at most once.
///
/// [`new`](Self::new) is `const`, so an asset can live in a `static` and share
/// its decompressed copy across the whole process:
///
/// ```
/// use ruse_static::precompressed::{Precompressed, accepts_brotli};
///
/// // `printf hello | brotli -q 11`
/// static HELLO: Precompressed =
///     Precompressed::new(&[0x0f, 0x02, 0x80, 0x68, 0x65, 0x6c, 0x6c, 0x6f, 0x03]);
///
/// let mut headers = http::HeaderMap::new();
/// assert!(!accepts_brotli(&headers));
/// assert_eq!(&HELLO.decompressed().unwrap()[..], b"hello");
///
/// headers.insert("accept-encoding", "gzip, br".parse().unwrap());
/// assert!(accepts_brotli(&headers));
/// assert_eq!(HELLO.brotli().len(), 9);
/// ```
#[derive(Debug)]
pub struct Precompressed {
    brotli: &'static [u8],
    decompressed: OnceLock<Option<Bytes>>,
}

impl Precompressed {
    /// Wraps Brotli-compressed `brotli` bytes.
    ///
    /// Nothing is decompressed until [`decompressed`](Self::decompressed) is
    /// first called.
    pub const fn new(brotli: &'static [u8]) -> Self {
        Self {
            brotli,
            decompressed: OnceLock::new(),
        }
    }

    /// The compressed bytes, to send with `Content-Encoding: br`.
    pub fn brotli(&self) -> &'static [u8] {
        self.brotli
    }

    /// The decompressed bytes.
    ///
    /// The first call decompresses the asset and keeps the result for the
    /// life of the value, so later calls only clone a reference-counted
    /// handle. Returns `None` when the bytes are not a valid Brotli stream;
    /// that result is kept too.
    pub fn decompressed(&self) -> Option<Bytes> {
        self.decompressed_with_len(0)
    }

    /// Like [`decompressed`](Self::decompressed), reserving `len` bytes up
    /// front when the decompressed size is known.
    pub(crate) fn decompressed_with_len(&self, len: u64) -> Option<Bytes> {
        self.decompressed
            .get_or_init(|| decompress(self.brotli, len))
            .clone()
    }
}

fn decompress(brotli: &[u8], len: u64) -> Option<Bytes> {
    let capacity = match usize::try_from(len) {
        Ok(0) | Err(_) => brotli.len().saturating_mul(4),
        Ok(len) => len,
    };
    let mut out = Vec::with_capacity(capacity);
    brotli_decompressor::Decompressor::new(brotli, 64 * 1024)
        .read_to_end(&mut out)
        .ok()?;
    Some(Bytes::from(out))
}

/// Whether the request's `Accept-Encoding` lets the server send `br`.
///
/// `br` (or `*`) must have a non-zero weight that is at least the weight of
/// `identity`, the same order `ruse`'s compression layer uses. A malformed
/// header accepts only `identity`, so it returns `false`.
///
/// # Examples
///
/// ```
/// use http::{HeaderMap, HeaderValue, header::ACCEPT_ENCODING};
/// use ruse_static::precompressed::accepts_brotli;
///
/// let accepts = |value: &'static str| {
///     let mut headers = HeaderMap::new();
///     headers.insert(ACCEPT_ENCODING, HeaderValue::from_static(value));
///     accepts_brotli(&headers)
/// };
///
/// assert!(accepts("gzip, deflate, br"));
/// assert!(accepts("br;q=0.8, gzip"));
/// assert!(accepts("*"));
/// assert!(!accepts("gzip"));
/// assert!(!accepts("br;q=0"));
/// assert!(!accepts("br;q=0.5, identity"));
/// assert!(!accepts("br;q=bad"));
/// ```
pub fn accepts_brotli(headers: &HeaderMap) -> bool {
    let mut values = Vec::new();
    for value in headers.get_all(ACCEPT_ENCODING) {
        let Ok(value) = value.to_str() else {
            return false;
        };
        values.push(value);
    }
    accepts_brotli_values(values)
}

/// [`accepts_brotli`] for `Accept-Encoding` field lines that were already
/// decoded, such as a typed endpoint's `Option<Vec<String>>` header input.
///
/// # Examples
///
/// ```
/// use ruse_static::precompressed::accepts_brotli_values;
///
/// assert!(accepts_brotli_values(["gzip", "br"]));
/// assert!(!accepts_brotli_values(["gzip, deflate"]));
/// assert!(!accepts_brotli_values([]));
/// ```
pub fn accepts_brotli_values<'a>(values: impl IntoIterator<Item = &'a str>) -> bool {
    let mut brotli = None;
    let mut identity = None;
    let mut wildcard = None;
    for value in values {
        for member in value.split(',') {
            let member = member.trim();
            if member.is_empty() {
                continue;
            }
            let Some((coding, quality)) = parse_member(member) else {
                return false;
            };
            if coding.eq_ignore_ascii_case("br") {
                brotli = Some(quality);
            } else if coding.eq_ignore_ascii_case("identity") {
                identity = Some(quality);
            } else if coding == "*" {
                wildcard = Some(quality);
            }
        }
    }
    let Some(brotli) = brotli.or(wildcard) else {
        return false;
    };
    let identity = identity.or(wildcard);
    brotli > 0.0 && identity.is_none_or(|identity| brotli >= identity)
}

/// Parses one `coding [ ";" "q=" qvalue ]` member of `Accept-Encoding`.
fn parse_member(member: &str) -> Option<(&str, f32)> {
    let (coding, weight) = match member.split_once(';') {
        Some((coding, weight)) => (coding.trim(), Some(weight.trim())),
        None => (member, None),
    };
    if coding.is_empty() {
        return None;
    }
    let Some(weight) = weight else {
        return Some((coding, 1.0));
    };
    let value = weight
        .strip_prefix("q=")
        .or_else(|| weight.strip_prefix("Q="))?;
    // RFC 9110 `qvalue`: `0[.ddd]` or `1[.000]`.
    let valid = match value.as_bytes() {
        [b'0' | b'1'] => true,
        [b'0', b'.', rest @ ..] => rest.len() <= 3 && rest.iter().all(u8::is_ascii_digit),
        [b'1', b'.', rest @ ..] => rest.len() <= 3 && rest.iter().all(|&byte| byte == b'0'),
        _ => false,
    };
    if !valid {
        return None;
    }
    Some((coding, value.parse().ok()?))
}

/// The `ETag` of a file's Brotli representation: `etag` with `-br` added
/// inside the quotes.
pub(crate) fn brotli_etag(etag: &str) -> String {
    match etag.strip_suffix('"') {
        Some(stem) => format!("{stem}-br\""),
        None => format!("{etag}-br"),
    }
}
