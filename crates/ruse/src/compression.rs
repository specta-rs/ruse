//! Response compression as a [`ServerLayer`].
//!
//! [`Compression`] negotiates Brotli (`br`) or gzip from the request's
//! `Accept-Encoding` header and compresses buffered responses whose
//! `Content-Type` is text or structured data. It is opt-in: enable the crate's
//! `compression` feature and add the layer with
//! [`Router::layer`](crate::Router::layer):
//!
//! ```
//! use ruse::{Compression, Router};
//!
//! let router = Router::new().layer(Compression::new());
//! # let _ = router;
//! ```
//!
//! Streamed bodies, already encoded responses, incompressible media types and
//! responses smaller than [`Compression::min_size`] are sent without
//! encoding. Compressible responses get `Vary: Accept-Encoding`. When an
//! encoding is negotiated, compressible responses get a weak `ETag` and have
//! integrity headers describing the uncompressed bytes removed, whether or not
//! the body ends up encoded, so a later `304` carries the same validators as
//! the `200` it revalidates. Compressed responses additionally get
//! `Content-Encoding` and an updated `Content-Length`. Responses for requests
//! that negotiated no encoding keep their validators. The layer respects
//! `Cache-Control: no-transform`, `Range` requests and `Content-Range`
//! responses. A malformed `Accept-Encoding` header, including any weight
//! outside RFC 9110's `qvalue` grammar, is treated as absent. When `identity` is excluded, a compressible response is
//! encoded whatever its size, and a successful response that still can't be
//! sent in an acceptable coding becomes `406 Not Acceptable`; errors,
//! redirects and empty responses keep their status. `304 Not Modified` responses derive
//! `Vary` from their `Content-Type` (or a
//! [`NotModifiedContentType`](crate::NotModifiedContentType) response
//! extension, which `ruse-static` sets instead of the header) and the
//! negotiated encoding; a `304`
//! whose `Content-Type` is compressible and whose request negotiated an
//! encoding also gets a weak `ETag` and has integrity headers removed. A
//! `304` without a `Content-Type` gets `Vary` but keeps its validators.
//!
//! Encoding runs synchronously in the response future, so a large buffered
//! response occupies the executor thread while it is compressed. Use
//! [`Compression::min_size`] to avoid paying that cost for small bodies, and
//! prefer streamed bodies for very large responses, which pass through
//! uncompressed. A `HEAD` response from a handler that returns the buffered
//! body still encodes it so its `Content-Encoding` and `Content-Length` match
//! the `GET` response before the router discards the body. Handlers that
//! return an empty body for `HEAD` are not compressed, so their headers may
//! differ from `GET`; when the client refuses `identity`, such a `HEAD`
//! response becomes `406` unless it sets `Content-Length: 0` for an empty
//! representation. `Compression` reports that it reads `HEAD` bodies with
//! a compressible `Content-Type` when the request negotiated an encoding and
//! allows transforming the response (see [`ServerLayer::reads_head_body`]),
//! so `ruse-static` returns those bodies through the router, which discards
//! them after encoding, and skips reading files for other `HEAD` requests.
//!
//! Each thread that encodes responses keeps a reusable gzip stream (about
//! 256 KiB of window and hash tables), up to 4 MiB of Brotli buffers and an
//! output buffer of up to 512 KiB, so encoding a response allocates little
//! beyond the encoded body. No
//! encoded output is cached: every response is encoded again, including the
//! same static file on every request.
//! `ruse-static` buffers files up to 256 KiB, so each `GET` of such a file
//! pays the encoding cost, and streams larger files, which are never
//! compressed. For busy static sites, put a caching proxy or CDN in front of
//! the server so it stores the encoded responses.

use http::{HeaderMap, HeaderName, HeaderValue, Response as HttpResponse, StatusCode, header};

use crate::body::Body;
use crate::handler::ErasedEndpoint;
use crate::layer::{NotModifiedContentType, ServerFuture, ServerLayer, ServerRequest};

/// The default smallest body, in bytes, that `Compression` encodes.
const DEFAULT_MIN_SIZE: usize = 1024;
const DEFAULT_BROTLI_QUALITY: u32 = 4;
const BROTLI_WINDOW: u32 = 22;
const DEFAULT_GZIP_LEVEL: u32 = 6;

/// A [`ServerLayer`] that encodes responses with Brotli or gzip.
///
/// Add it with [`Router::layer`](crate::Router::layer) on servers that should
/// compress responses. It is not enabled by default, and requires the
/// `compression` crate feature.
///
/// Brotli is preferred when the client accepts both. A response is only
/// encoded when it is a single buffered body, has a compressible
/// `Content-Type`, is at least [`min_size`](Self::min_size) bytes (unless the
/// client refuses `identity`) and does not already have a `Content-Encoding`
/// or `Content-Range`. Negotiating an
/// encoding still weakens the validators of compressible responses, even
/// when the body is left unencoded, so `304` responses stay consistent with
/// the `200` they revalidate. Compression failures leave the response
/// without `Content-Encoding`, though compressible responses still carry
/// the layer's `Vary` header and weakened validators.
///
/// Weak `ETag`s only match under weak comparison. `If-None-Match` still
/// works, but `If-Match` and `If-Range` use strong comparison, so a client
/// that sends back the weakened `ETag` there never matches. Handlers that
/// check `If-Match` for optimistic concurrency behind this layer should strip
/// a leading `W/` before comparing, or send `Cache-Control: no-transform`
/// to keep their `ETag` strong.
///
/// # Examples
///
/// ```
/// use ruse::{Compression, Endpoint, Input, Responses, Router, response};
///
/// const HELLO: Endpoint<Input, response::Ok<String>> = Endpoint::get("hello", "/hello");
///
/// let router = Router::new()
///     .with(HELLO.handle(|_req| async { Ok(Responses::new("hello".to_owned())) }))
///     .layer(Compression::new());
/// # let _ = router;
/// ```
#[derive(Clone, Debug)]
pub struct Compression {
    min_size: usize,
    brotli_quality: u32,
    gzip_level: u32,
}

impl Default for Compression {
    fn default() -> Self {
        Self::new()
    }
}

impl Compression {
    /// Creates a compression layer with the default minimum size of 1024 bytes.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            min_size: DEFAULT_MIN_SIZE,
            brotli_quality: DEFAULT_BROTLI_QUALITY,
            gzip_level: DEFAULT_GZIP_LEVEL,
        }
    }

    /// Sets the smallest response body, in bytes, that is compressed.
    ///
    /// Defaults to 1024. Bodies smaller than this are sent unchanged so tiny
    /// responses do not pay encoding overhead for no meaningful saving.
    #[must_use]
    pub const fn min_size(mut self, bytes: usize) -> Self {
        self.min_size = bytes;
        self
    }

    /// Sets the Brotli quality, from 0 (fastest) to 11 (smallest output).
    ///
    /// Defaults to 4, which encodes about as fast as gzip's default level
    /// while usually producing smaller output. Each step up costs noticeably
    /// more time per response; 10 and 11 are meant for compressing ahead of
    /// time, not per request.
    ///
    /// # Panics
    ///
    /// If `quality` is above 11.
    #[must_use]
    pub const fn brotli_quality(mut self, quality: u32) -> Self {
        assert!(quality <= 11, "Brotli quality must be from 0 to 11");
        self.brotli_quality = quality;
        self
    }

    /// Sets the gzip compression level, from 1 (fastest) to 9 (smallest
    /// output).
    ///
    /// Defaults to 6, zlib's default. Level 0 stores the body without
    /// compressing it, so it never shrinks and is only sent to clients that
    /// refuse `identity`.
    ///
    /// # Panics
    ///
    /// If `level` is above 9.
    #[must_use]
    pub const fn gzip_level(mut self, level: u32) -> Self {
        assert!(level <= 9, "gzip level must be from 0 to 9");
        self.gzip_level = level;
        self
    }
}

impl ServerLayer for Compression {
    fn reads_head_body(&self, request: &ServerRequest, content_type: &str) -> bool {
        // The body only changes the response when it may be encoded. Without
        // an encoding, a `406` is decided from `Content-Length` instead.
        is_compressible(content_type)
            && !skips_request(request)
            && negotiated_encoding(request).encoding.is_some()
    }

    fn wrap(
        &self,
        _endpoint: Option<&ErasedEndpoint>,
        request: &ServerRequest,
        next: ServerFuture,
    ) -> ServerFuture {
        let negotiation = negotiated_encoding(request);
        let head = request.method() == http::Method::HEAD;
        let skip = skips_request(request);
        let settings = self.clone();
        Box::pin(async move {
            let response = next.await;
            if skip {
                if unacceptable(&negotiation, &response, head) {
                    return not_acceptable();
                }
                let mut response = response;
                if response.status() == StatusCode::NOT_MODIFIED {
                    if not_modified_is_compressible(&response) {
                        append_vary(response.headers_mut());
                    }
                    return response;
                }
                if response_can_have_body(response.status()) && should_add_vary(response.headers())
                {
                    append_vary(response.headers_mut());
                }
                return response;
            }
            // A client that refuses identity gets an encoded body whenever the
            // layer can produce one, even if it is small or doesn't shrink.
            let required = !negotiation.identity_acceptable();
            let response = compress_response(response, negotiation.encoding, &settings, required);
            if unacceptable(&negotiation, &response, head) {
                return not_acceptable();
            }
            response
        })
    }
}

/// Whether the request rules out transforming the response.
fn skips_request(request: &ServerRequest) -> bool {
    request.header_values(&header::RANGE).next().is_some()
        || has_directive(
            request.header_values(&header::CACHE_CONTROL),
            "no-transform",
        )
}

#[derive(Clone, Copy, Debug)]
enum Encoding {
    Brotli,
    Gzip,
}

impl Encoding {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Brotli => "br",
            Self::Gzip => "gzip",
        }
    }
}

fn compress_response(
    mut response: HttpResponse<Body>,
    encoding: Option<Encoding>,
    settings: &Compression,
    required: bool,
) -> HttpResponse<Body> {
    if response.status() == StatusCode::NOT_MODIFIED {
        return handle_not_modified(response, encoding);
    }
    if response.status() == StatusCode::PARTIAL_CONTENT {
        if should_add_vary(response.headers()) {
            append_vary(response.headers_mut());
        }
        return response;
    }
    if !compressible_response(&response) {
        return response;
    }
    append_vary(response.headers_mut());
    if encoding.is_some() {
        weaken_etag(response.headers_mut());
        remove_integrity_headers(response.headers_mut());
    }
    let (mut parts, body) = response.into_parts();
    let bytes = match body.try_into_full() {
        Ok(bytes) => bytes,
        Err(body) => return HttpResponse::from_parts(parts, body),
    };
    let Some(encoding) = encoding else {
        return HttpResponse::from_parts(parts, Body::from(bytes));
    };
    if bytes.is_empty() || (!required && bytes.len() < settings.min_size) {
        return HttpResponse::from_parts(parts, Body::from(bytes));
    }
    // Unless the client requires an encoding, output that doesn't shrink the
    // body is discarded, so stop encoding as soon as it reaches that size.
    let limit = (!required).then(|| bytes.len() - 1);
    let Some(compressed) = encode(&bytes, encoding, settings, limit) else {
        return HttpResponse::from_parts(parts, Body::from(bytes));
    };
    if !required && compressed.len() >= bytes.len() {
        return HttpResponse::from_parts(parts, Body::from(bytes));
    }
    parts.headers.insert(
        header::CONTENT_ENCODING,
        HeaderValue::from_static(encoding.as_str()),
    );
    parts
        .headers
        .insert(header::CONTENT_LENGTH, HeaderValue::from(compressed.len()));
    HttpResponse::from_parts(parts, Body::from(compressed))
}

fn handle_not_modified(
    response: HttpResponse<Body>,
    encoding: Option<Encoding>,
) -> HttpResponse<Body> {
    let mut response = response;
    if !not_modified_is_compressible(&response) {
        return response;
    }
    let weaken =
        encoding.is_some() && not_modified_content_type(&response).is_some_and(is_compressible);
    let headers = response.headers_mut();
    append_vary(headers);
    if weaken {
        weaken_etag(headers);
        remove_integrity_headers(headers);
    }
    response
}

/// The `Content-Type` of the representation a `304` revalidates.
///
/// Taken from the header when the handler sent one, else from a
/// [`NotModifiedContentType`] extension, which `ruse-static` uses to keep
/// the header off its `304`s.
fn not_modified_content_type(response: &HttpResponse<Body>) -> Option<&str> {
    match response.headers().get(header::CONTENT_TYPE) {
        Some(value) => value.to_str().ok(),
        None => response
            .extensions()
            .get::<NotModifiedContentType>()
            .and_then(|content_type| content_type.0.to_str().ok()),
    }
}

fn not_modified_is_compressible(response: &HttpResponse<Body>) -> bool {
    let headers = response.headers();
    if headers.contains_key(header::CONTENT_ENCODING)
        || headers.contains_key(header::CONTENT_RANGE)
        || headers.contains_key(header::TRANSFER_ENCODING)
        || has_cache_directive(headers, "no-transform")
    {
        return false;
    }
    // A 304 does not carry the body, so its size is unknown. Treat a missing
    // Content-Type as compressible so `Vary` matches the common typed 304
    // response, but only weaken validators when the type is known compressible.
    not_modified_content_type(response).is_none_or(is_compressible)
}

/// Whether a successful response is in a coding the client refused.
///
/// Errors and redirects keep their status: replacing them with `406` would
/// hide what actually happened, and RFC 9110 lets a server send them without
/// an acceptable coding. Empty responses have no content coding to refuse,
/// so they keep their status too.
fn unacceptable(negotiation: &Negotiation, response: &HttpResponse<Body>, head: bool) -> bool {
    response.status().is_success()
        && response_can_have_body(response.status())
        && !negotiation.identity_acceptable()
        && !negotiation.accepts_response_encoding(response.headers())
        && !known_empty(response, head)
}

/// Whether the response's representation is known to be empty.
///
/// A `Content-Length` header decides. Without one, an empty `HEAD` body says
/// nothing about the `GET` representation, so only other methods trust it.
fn known_empty(response: &HttpResponse<Body>, head: bool) -> bool {
    if let Some(length) = response.headers().get(header::CONTENT_LENGTH) {
        return length.as_bytes().trim_ascii() == b"0";
    }
    !head && response.body().size_hint().exact() == Some(0)
}

fn should_add_vary(headers: &HeaderMap) -> bool {
    !headers.contains_key(header::CONTENT_ENCODING)
        && !has_cache_directive(headers, "no-transform")
        && headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(is_compressible)
}

fn remove_integrity_headers(headers: &mut HeaderMap) {
    for name in ["content-md5", "digest", "content-digest", "repr-digest"] {
        headers.remove(HeaderName::from_static(name));
    }
}

fn response_can_have_body(status: StatusCode) -> bool {
    !status.is_informational()
        && status != StatusCode::NO_CONTENT
        && status != StatusCode::NOT_MODIFIED
}

fn not_acceptable() -> HttpResponse<Body> {
    let mut response = HttpResponse::new(Body::empty());
    *response.status_mut() = StatusCode::NOT_ACCEPTABLE;
    response
        .headers_mut()
        .insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    response
}

fn compressible_response(response: &HttpResponse<Body>) -> bool {
    let status = response.status();
    if status.is_informational()
        || status == StatusCode::NO_CONTENT
        || status == StatusCode::NOT_MODIFIED
        || status == StatusCode::PARTIAL_CONTENT
    {
        return false;
    }
    let headers = response.headers();
    if headers.contains_key(header::CONTENT_ENCODING)
        || headers.contains_key(header::CONTENT_RANGE)
        || headers.contains_key(header::TRANSFER_ENCODING)
        || has_cache_directive(headers, "no-transform")
    {
        return false;
    }
    let Some(content_type) = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    is_compressible(content_type)
}

fn is_compressible(content_type: &str) -> bool {
    const TYPES: [&str; 7] = [
        "application/json",
        "application/javascript",
        "application/xml",
        "application/x-www-form-urlencoded",
        "application/wasm",
        "application/yaml",
        "application/x-yaml",
    ];
    let media = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .as_bytes();
    let starts_with = |prefix: &str| {
        media.len() >= prefix.len() && media[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
    };
    let ends_with = |suffix: &str| {
        media.len() >= suffix.len()
            && media[media.len() - suffix.len()..].eq_ignore_ascii_case(suffix.as_bytes())
    };
    if media.eq_ignore_ascii_case(b"text/event-stream") {
        return false;
    }
    starts_with("text/")
        || ends_with("+json")
        || ends_with("+xml")
        || TYPES
            .iter()
            .any(|media_type| media.eq_ignore_ascii_case(media_type.as_bytes()))
}

fn has_cache_directive(headers: &HeaderMap, name: &str) -> bool {
    has_directive(headers.get_all(header::CACHE_CONTROL).iter(), name)
}

/// Whether any of the `Cache-Control` `values` contains the directive `name`.
fn has_directive<'a>(mut values: impl Iterator<Item = &'a HeaderValue>, name: &str) -> bool {
    values.any(|value| {
        value.to_str().is_ok_and(|value| {
            value
                .split(',')
                .any(|directive| directive.trim().eq_ignore_ascii_case(name))
        })
    })
}

/// The parsed `Accept-Encoding`. The default, used when the header is
/// malformed, accepts only identity.
#[derive(Clone, Debug, Default)]
struct Negotiation {
    encoding: Option<Encoding>,
    identity: Option<f32>,
    brotli: f32,
    gzip: f32,
    wildcard: Option<f32>,
    /// The weights of codings other than `br`, `gzip`, `identity` and
    /// `*`. Only collected when identity is refused, the one case that
    /// checks a response's existing `Content-Encoding` against them, so
    /// ordinary requests don't allocate.
    other_codings: Vec<(String, f32)>,
}

impl Negotiation {
    fn identity_acceptable(&self) -> bool {
        self.identity.is_none_or(|quality| quality > 0.0)
    }

    fn accepts_coding(&self, coding: &str) -> bool {
        let coding = coding.trim();
        if coding.eq_ignore_ascii_case("identity") {
            self.identity_acceptable()
        } else if coding.eq_ignore_ascii_case("br") {
            self.brotli > 0.0
        } else if coding.eq_ignore_ascii_case("gzip") || coding.eq_ignore_ascii_case("x-gzip") {
            self.gzip > 0.0
        } else if let Some((_, quality)) = self
            .other_codings
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(coding))
        {
            *quality > 0.0
        } else {
            self.wildcard.is_some_and(|quality| quality > 0.0)
        }
    }

    fn accepts_response_encoding(&self, headers: &HeaderMap) -> bool {
        let mut present = false;
        for value in headers.get_all(header::CONTENT_ENCODING) {
            let Ok(value) = value.to_str() else {
                return false;
            };
            for coding in value.split(',') {
                let coding = coding.trim();
                if coding.is_empty() {
                    continue;
                }
                present = true;
                if !self.accepts_coding(coding) {
                    return false;
                }
            }
        }
        if present {
            true
        } else {
            self.identity_acceptable()
        }
    }
}

/// Parses `Accept-Encoding` into a [`Negotiation`].
///
/// A header that doesn't follow RFC 9110's grammar is treated as absent, so
/// the response is sent unencoded and never becomes `406`. Guessing what a
/// malformed header meant could send a coding the client can't decode or
/// refuse a response it would have accepted.
fn negotiated_encoding(request: &ServerRequest) -> Negotiation {
    parse_accept_encoding(request.header_values(&header::ACCEPT_ENCODING)).unwrap_or_default()
}

fn parse_accept_encoding<'a>(
    values: impl Iterator<Item = &'a HeaderValue> + Clone,
) -> Option<Negotiation> {
    let mut brotli = None;
    let mut gzip = None;
    let mut identity = None;
    let mut wildcard = None;
    // A repeated coding takes its last weight.
    for_each_member(values.clone(), |coding, quality| {
        match known_coding(coding) {
            Some(KnownCoding::Brotli) => brotli = Some(quality),
            Some(KnownCoding::Gzip) => gzip = Some(quality),
            Some(KnownCoding::Identity) => identity = Some(quality),
            Some(KnownCoding::Wildcard) => wildcard = Some(quality),
            None => {}
        }
    })?;
    let brotli = brotli.or(wildcard).unwrap_or(0.0);
    let gzip = gzip.or(wildcard).unwrap_or(0.0);
    let identity = identity.or(wildcard);
    let mut other_codings: Vec<(String, f32)> = Vec::new();
    if identity.is_some_and(|quality| quality <= 0.0) {
        for_each_member(values, |coding, quality| {
            if known_coding(coding).is_none() {
                other_codings.retain(|(name, _)| !name.eq_ignore_ascii_case(coding));
                other_codings.push((coding.to_owned(), quality));
            }
        })?;
    }
    let (chosen, quality) = if brotli >= gzip {
        (Encoding::Brotli, brotli)
    } else {
        (Encoding::Gzip, gzip)
    };
    let encoding =
        (quality > 0.0 && identity.is_none_or(|weight| quality >= weight)).then_some(chosen);
    Some(Negotiation {
        encoding,
        identity,
        brotli,
        gzip,
        wildcard,
        other_codings,
    })
}

/// Calls `f` with each member of the `Accept-Encoding` `values`, or returns
/// `None` as soon as one is malformed.
fn for_each_member<'a>(
    values: impl Iterator<Item = &'a HeaderValue>,
    mut f: impl FnMut(&'a str, f32),
) -> Option<()> {
    for value in values {
        for member in value.to_str().ok()?.split(',') {
            let member = member.trim_matches([' ', '\t']);
            if member.is_empty() {
                continue;
            }
            let (coding, quality) = parse_member(member)?;
            f(coding, quality);
        }
    }
    Some(())
}

#[derive(Clone, Copy)]
enum KnownCoding {
    Brotli,
    Gzip,
    Identity,
    Wildcard,
}

fn known_coding(coding: &str) -> Option<KnownCoding> {
    if coding.eq_ignore_ascii_case("br") {
        Some(KnownCoding::Brotli)
    } else if coding.eq_ignore_ascii_case("gzip") || coding.eq_ignore_ascii_case("x-gzip") {
        Some(KnownCoding::Gzip)
    } else if coding.eq_ignore_ascii_case("identity") {
        Some(KnownCoding::Identity)
    } else if coding == "*" {
        Some(KnownCoding::Wildcard)
    } else {
        None
    }
}

/// Parses one `coding [ OWS ";" OWS "q=" qvalue ]` member.
///
/// `Accept-Encoding` defines no parameters other than the weight, so any
/// other parameter makes the member, and the header, malformed.
fn parse_member(member: &str) -> Option<(&str, f32)> {
    let (coding, weight) = match member.split_once(';') {
        Some((coding, weight)) => (
            coding.trim_end_matches([' ', '\t']),
            Some(weight.trim_start_matches([' ', '\t'])),
        ),
        None => (member, None),
    };
    if coding.is_empty() || !coding.bytes().all(is_tchar) {
        return None;
    }
    let quality = match weight {
        None => 1.0,
        Some(weight) => {
            let value = weight
                .strip_prefix("q=")
                .or_else(|| weight.strip_prefix("Q="))?;
            parse_qvalue(value)?
        }
    };
    Some((coding, quality))
}

/// Parses `qvalue = ( "0" [ "." 0*3DIGIT ] ) / ( "1" [ "." 0*3("0") ] )`.
fn parse_qvalue(value: &str) -> Option<f32> {
    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    if fraction.len() > 3 || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    match whole {
        "0" => {
            let thousandths = fraction
                .bytes()
                .chain(std::iter::repeat(b'0'))
                .take(3)
                .fold(0_u16, |total, digit| total * 10 + u16::from(digit - b'0'));
            Some(f32::from(thousandths) / 1000.0)
        }
        "1" if fraction.bytes().all(|byte| byte == b'0') => Some(1.0),
        _ => None,
    }
}

/// Whether `byte` is a `tchar`, from which RFC 9110 builds tokens.
const fn is_tchar(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

/// Encodes `bytes`, giving up once the output would exceed `limit` bytes.
///
/// Both encoders write into a buffer kept per thread, so a response that
/// doesn't shrink costs no allocation and one that does gets a single
/// exactly sized allocation for its body.
fn encode(
    bytes: &[u8],
    encoding: Encoding,
    settings: &Compression,
    limit: Option<usize>,
) -> Option<Vec<u8>> {
    SCRATCH
        .try_with(|scratch| {
            encode_with(&mut scratch.borrow_mut(), bytes, encoding, settings, limit)
        })
        // The thread is shutting down: use state that lives for this call.
        .unwrap_or_else(|_| encode_with(&mut Scratch::default(), bytes, encoding, settings, limit))
}

fn encode_with(
    scratch: &mut Scratch,
    bytes: &[u8],
    encoding: Encoding,
    settings: &Compression,
    limit: Option<usize>,
) -> Option<Vec<u8>> {
    // One byte of room past the limit lets an encoder finish a stream that
    // exactly fits, which it may only report once it has space left over.
    let max = limit.map(|limit| limit + 1);
    let out = &mut scratch.out;
    let written = match encoding {
        Encoding::Brotli => brotli(bytes, out, settings.brotli_quality, max),
        Encoding::Gzip => gzip(
            bytes,
            out,
            gzip_stream(&mut scratch.gzip, settings.gzip_level),
            max,
        ),
    };
    let encoded = written
        .filter(|&written| limit.is_none_or(|limit| written <= limit))
        .map(|written| out[..written].to_vec());
    if out.len() > MAX_RETAINED_SCRATCH {
        *out = Vec::new();
    }
    encoded
}

/// The largest output buffer a thread keeps between responses.
const MAX_RETAINED_SCRATCH: usize = 512 * 1024;

#[derive(Default)]
struct Scratch {
    /// Zero-initialised output space, grown as needed.
    out: Vec<u8>,
    /// A gzip stream and its level, reset before each use, so gzip doesn't
    /// allocate its window and hash tables on every response.
    gzip: Option<(u32, flate2::Compress)>,
}

/// The thread's gzip stream, reset and set to `level`.
fn gzip_stream(slot: &mut Option<(u32, flate2::Compress)>, level: u32) -> &mut flate2::Compress {
    if let Some((current, stream)) = slot {
        stream.reset();
        // Layers with different levels share the stream: switching levels
        // on a reset stream is cheap, unlike allocating another.
        if *current == level || stream.set_level(flate2::Compression::new(level)).is_ok() {
            *current = level;
        } else {
            *slot = None;
        }
    }
    let (_, stream) = slot.get_or_insert_with(|| {
        (
            level,
            flate2::Compress::new_gzip(flate2::Compression::new(level), 15),
        )
    });
    stream
}

thread_local! {
    static SCRATCH: std::cell::RefCell<Scratch> = std::cell::RefCell::default();
}

/// Where output may be written up to in `out`, given at most `max` bytes.
fn output_end(out: &mut Vec<u8>, len: usize, max: Option<usize>) -> usize {
    // Start with room for a typical compressed body rather than the limit,
    // which output rarely gets near.
    let initial = max.map_or(len / 2 + 64, |max| max.min(len / 2 + 64));
    if out.len() < initial {
        out.resize(initial, 0);
    }
    max.map_or(out.len(), |max| max.min(out.len()))
}

/// Doubles the space in `out` up to `max`, returning the new end, or `None`
/// if `out` already holds `max` bytes.
fn grow(out: &mut Vec<u8>, end: usize, max: Option<usize>) -> Option<usize> {
    let len = max.map_or(end * 2, |max| max.min(end * 2));
    if len <= end {
        return None;
    }
    if out.len() < len {
        out.resize(len, 0);
    }
    Some(len)
}

/// Brotli-encodes `bytes` into `out`, writing at most `max` bytes, and
/// returns the encoded length.
fn brotli(bytes: &[u8], out: &mut Vec<u8>, quality: u32, max: Option<usize>) -> Option<usize> {
    use brotli::enc::encode::{
        BrotliEncoderDestroyInstance, BrotliEncoderOperation, BrotliEncoderParameter,
        BrotliEncoderStateStruct,
    };
    use brotli::enc::interface;

    let mut state = BrotliEncoderStateStruct::new(BrotliPool);
    state.set_parameter(BrotliEncoderParameter::BROTLI_PARAM_QUALITY, quality);
    state.set_parameter(
        BrotliEncoderParameter::BROTLI_PARAM_LGWIN,
        brotli_window(bytes.len()),
    );
    state.set_parameter(
        BrotliEncoderParameter::BROTLI_PARAM_SIZE_HINT,
        u32::try_from(bytes.len()).unwrap_or(u32::MAX),
    );
    let mut nop =
        |_: &mut interface::PredictionModeContextMap<interface::InputReferenceMut<'_>>,
         _: &mut [interface::StaticCommand],
         _: interface::InputPair<'_>,
         _: &mut BrotliPool| {};
    let mut end = output_end(out, bytes.len(), max);
    let mut available_in = bytes.len();
    let mut in_offset = 0;
    let mut out_offset = 0;
    let result = loop {
        let mut available_out = end - out_offset;
        let progress = (in_offset, out_offset);
        if !state.compress_stream(
            BrotliEncoderOperation::BROTLI_OPERATION_FINISH,
            &mut available_in,
            bytes,
            &mut in_offset,
            &mut available_out,
            &mut out[..end],
            &mut out_offset,
            &mut None,
            &mut nop,
        ) {
            break None;
        }
        if state.is_finished() {
            break Some(out_offset);
        }
        if available_out == 0 {
            match grow(out, end, max) {
                Some(len) => end = len,
                None => break None,
            }
        } else if (in_offset, out_offset) == progress {
            // No progress with room to spare: the stream is stuck.
            break None;
        }
    };
    BrotliEncoderDestroyInstance(&mut state);
    result
}

/// A Brotli allocator that keeps freed buffers per thread for the next
/// encoder.
///
/// Brotli allocates about 20 buffers per stream, including hash tables of
/// half a megabyte, even for small bodies. Freeing those large buffers
/// returns them to the OS, so the next response pays for the system calls
/// and page faults again. Reusing them keeps encoding allocation free once
/// a thread has warmed up. Buffers are still filled with default values
/// before Brotli sees them, as its allocator contract requires.
#[derive(Clone, Copy, Debug, Default)]
struct BrotliPool;

/// The most buffer memory, in bytes, a thread keeps for Brotli.
const MAX_POOLED_BYTES: usize = 4 * 1024 * 1024;

/// Freed Brotli buffers, as a `Vec<Vec<T>>` per element type.
#[derive(Default)]
struct PooledBuffers {
    lists: Vec<(std::any::TypeId, Box<dyn std::any::Any>)>,
    bytes: usize,
}

impl PooledBuffers {
    fn list<T: 'static>(&mut self) -> &mut Vec<Vec<T>> {
        let id = std::any::TypeId::of::<T>();
        let index = if let Some(index) = self.lists.iter().position(|(list, _)| *list == id) {
            index
        } else {
            self.lists.push((id, Box::new(Vec::<Vec<T>>::new())));
            self.lists.len() - 1
        };
        self.lists[index]
            .1
            .downcast_mut()
            .expect("lists are keyed by their element type")
    }
}

thread_local! {
    static BROTLI_BUFFERS: std::cell::RefCell<PooledBuffers> = std::cell::RefCell::default();
}

/// A buffer from [`BrotliPool`].
#[derive(Debug, Default)]
struct PooledBuffer<T>(Vec<T>);

impl<T> brotli::SliceWrapper<T> for PooledBuffer<T> {
    fn slice(&self) -> &[T] {
        &self.0
    }
}

impl<T> brotli::SliceWrapperMut<T> for PooledBuffer<T> {
    fn slice_mut(&mut self) -> &mut [T] {
        &mut self.0
    }
}

impl<T: Clone + Default + 'static> brotli::Allocator<T> for BrotliPool {
    type AllocatedMemory = PooledBuffer<T>;

    fn alloc_cell(&mut self, len: usize) -> PooledBuffer<T> {
        if len == 0 {
            return PooledBuffer(Vec::new());
        }
        let reused = BROTLI_BUFFERS
            .try_with(|pool| {
                let mut pool = pool.borrow_mut();
                let list = pool.list::<T>();
                // The smallest buffer that fits, so large ones stay
                // available for large requests.
                let index = list
                    .iter()
                    .enumerate()
                    .filter(|(_, buffer)| buffer.capacity() >= len)
                    .min_by_key(|(_, buffer)| buffer.capacity())
                    .map(|(index, _)| index)?;
                let buffer = list.swap_remove(index);
                pool.bytes -= buffer.capacity() * size_of::<T>();
                Some(buffer)
            })
            .ok()
            .flatten();
        let mut buffer = reused.unwrap_or_default();
        buffer.clear();
        buffer.resize(len, T::default());
        PooledBuffer(buffer)
    }

    fn free_cell(&mut self, data: PooledBuffer<T>) {
        let bytes = data.0.capacity() * size_of::<T>();
        if bytes == 0 {
            return;
        }
        // Dropped instead when the thread is shutting down or the pool is
        // full.
        let _ = BROTLI_BUFFERS.try_with(|pool| {
            let mut pool = pool.borrow_mut();
            if pool.bytes + bytes <= MAX_POOLED_BYTES {
                pool.bytes += bytes;
                pool.list::<T>().push(data.0);
            }
        });
    }
}

impl brotli::enc::BrotliAlloc for BrotliPool {}
/// The smallest Brotli window that holds `len` bytes, up to the default.
///
/// A window larger than the body only costs memory: Brotli sizes its ring
/// buffer from it.
fn brotli_window(len: usize) -> u32 {
    let mut window = 10;
    while window < BROTLI_WINDOW && (1_usize << window) - 16 < len {
        window += 1;
    }
    window
}

/// Gzip-encodes `bytes` into `out` with `stream`, writing at most `max`
/// bytes, and returns the encoded length.
fn gzip(
    bytes: &[u8],
    out: &mut Vec<u8>,
    stream: &mut flate2::Compress,
    max: Option<usize>,
) -> Option<usize> {
    let mut end = output_end(out, bytes.len(), max);
    let mut written = 0;
    loop {
        let consumed = usize::try_from(stream.total_in()).ok()?;
        let before = (stream.total_in(), stream.total_out());
        let status = stream
            .compress(
                &bytes[consumed..],
                &mut out[written..end],
                flate2::FlushCompress::Finish,
            )
            .ok()?;
        written += usize::try_from(stream.total_out() - before.1).ok()?;
        if status == flate2::Status::StreamEnd {
            return Some(written);
        }
        if written == end {
            end = grow(out, end, max)?;
        } else if (stream.total_in(), stream.total_out()) == before {
            // No progress with room to spare: the stream is stuck.
            return None;
        }
    }
}
fn weaken_etag(headers: &mut HeaderMap) {
    let Some(value) = headers.get(header::ETAG) else {
        return;
    };
    let bytes = value.as_bytes();
    if bytes.starts_with(b"W/") {
        return;
    }
    let mut weak = Vec::with_capacity(bytes.len() + 2);
    weak.extend_from_slice(b"W/");
    weak.extend_from_slice(bytes);
    // An exactly sized `Vec` becomes `Bytes` without copying.
    if let Ok(value) = HeaderValue::from_maybe_shared(bytes::Bytes::from(weak)) {
        headers.insert(header::ETAG, value);
    }
}

fn append_vary(headers: &mut HeaderMap) {
    let already_present = headers.get_all(header::VARY).iter().any(|value| {
        value.to_str().is_ok_and(|value| {
            value
                .split(',')
                .any(|part| part.trim().eq_ignore_ascii_case("accept-encoding"))
        })
    });
    if !already_present {
        headers.append(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    }
}
