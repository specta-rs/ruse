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
//! Nothing is cached: every response is encoded again, including the same
//! static file on every request. `ruse-static` buffers files up to 256 KiB,
//! so each `GET` of such a file pays the encoding cost, and streams larger
//! files, which are never compressed. For busy static sites, put a caching
//! proxy or CDN in front of the server so it stores the encoded responses.

use std::io::Write;

use http::{HeaderMap, HeaderName, HeaderValue, Response as HttpResponse, StatusCode, header};

use crate::body::Body;
use crate::handler::ErasedEndpoint;
use crate::layer::{NotModifiedContentType, ServerFuture, ServerLayer, ServerRequest};

/// The default smallest body, in bytes, that `Compression` encodes.
const DEFAULT_MIN_SIZE: usize = 1024;
const BROTLI_QUALITY: u32 = 4;
const BROTLI_WINDOW: u32 = 22;
const BROTLI_BUFFER_SIZE: usize = 4096;
const GZIP_LEVEL: u32 = 6;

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
}

impl ServerLayer for Compression {
    fn reads_head_body(&self, request: &ServerRequest, content_type: &str) -> bool {
        // The body only changes the response when it may be encoded. Without
        // an encoding, a `406` is decided from `Content-Length` instead.
        is_compressible(content_type)
            && !skips_request(request.headers())
            && negotiated_encoding(request.headers()).encoding.is_some()
    }

    fn wrap(
        &self,
        _endpoint: Option<&ErasedEndpoint>,
        request: &ServerRequest,
        next: ServerFuture,
    ) -> ServerFuture {
        let negotiation = negotiated_encoding(request.headers());
        let head = request.method() == http::Method::HEAD;
        let skip = skips_request(request.headers());
        let min_size = self.min_size;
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
            let response = compress_response(response, negotiation.encoding, min_size, required);
            if unacceptable(&negotiation, &response, head) {
                return not_acceptable();
            }
            response
        })
    }
}

/// Whether the request rules out transforming the response.
fn skips_request(headers: &HeaderMap) -> bool {
    headers.contains_key(header::RANGE) || has_cache_directive(headers, "no-transform")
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
    min_size: usize,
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
    if bytes.is_empty() || (!required && bytes.len() < min_size) {
        return HttpResponse::from_parts(parts, Body::from(bytes));
    }
    let Some(compressed) = encode(&bytes, encoding) else {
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
    let media = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if media == "text/event-stream" {
        return false;
    }
    media.starts_with("text/")
        || media.ends_with("+json")
        || media.ends_with("+xml")
        || matches!(
            media.as_str(),
            "application/json"
                | "application/javascript"
                | "application/xml"
                | "application/x-www-form-urlencoded"
                | "application/wasm"
                | "application/yaml"
                | "application/x-yaml"
        )
}

fn has_cache_directive(headers: &HeaderMap, name: &str) -> bool {
    headers.get_all(header::CACHE_CONTROL).iter().any(|value| {
        value.to_str().is_ok_and(|value| {
            value
                .split(',')
                .any(|directive| directive.trim().eq_ignore_ascii_case(name))
        })
    })
}

#[derive(Clone, Debug)]
struct Negotiation {
    encoding: Option<Encoding>,
    identity: Option<f32>,
    brotli: f32,
    gzip: f32,
    wildcard: Option<f32>,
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
fn negotiated_encoding(headers: &HeaderMap) -> Negotiation {
    parse_accept_encoding(headers).unwrap_or_else(|| negotiate(Vec::new()))
}

fn parse_accept_encoding(headers: &HeaderMap) -> Option<Negotiation> {
    let mut accepted: Vec<(&str, f32)> = Vec::new();
    for value in headers.get_all(header::ACCEPT_ENCODING) {
        for member in value.to_str().ok()?.split(',') {
            let member = member.trim_matches([' ', '\t']);
            if member.is_empty() {
                continue;
            }
            let (coding, quality) = parse_member(member)?;
            // A repeated coding takes its last weight.
            accepted.retain(|(name, _)| !name.eq_ignore_ascii_case(coding));
            accepted.push((coding, quality));
        }
    }
    Some(negotiate(accepted))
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

fn negotiate(accepted: Vec<(&str, f32)>) -> Negotiation {
    let mut brotli = None;
    let mut gzip = None;
    let mut identity = None;
    let mut wildcard = None;
    let mut other_codings: Vec<(String, f32)> = Vec::new();
    for (coding, quality) in accepted {
        if coding.eq_ignore_ascii_case("br") {
            brotli = Some(quality);
        } else if coding.eq_ignore_ascii_case("gzip") || coding.eq_ignore_ascii_case("x-gzip") {
            gzip = Some(quality);
        } else if coding.eq_ignore_ascii_case("identity") {
            identity = Some(quality);
        } else if coding == "*" {
            wildcard = Some(quality);
        } else {
            other_codings.push((coding.to_owned(), quality));
        }
    }
    let brotli = brotli.or(wildcard).unwrap_or(0.0);
    let gzip = gzip.or(wildcard).unwrap_or(0.0);
    let identity = identity.or(wildcard);
    let (chosen, quality) = if brotli >= gzip {
        (Encoding::Brotli, brotli)
    } else {
        (Encoding::Gzip, gzip)
    };
    let encoding =
        (quality > 0.0 && identity.is_none_or(|weight| quality >= weight)).then_some(chosen);
    Negotiation {
        encoding,
        identity,
        brotli,
        gzip,
        wildcard,
        other_codings,
    }
}

fn encode(bytes: &[u8], encoding: Encoding) -> Option<Vec<u8>> {
    match encoding {
        Encoding::Brotli => {
            let mut writer = brotli::CompressorWriter::new(
                Vec::new(),
                BROTLI_BUFFER_SIZE,
                BROTLI_QUALITY,
                BROTLI_WINDOW,
            );
            writer.write_all(bytes).ok()?;
            Some(writer.into_inner())
        }
        Encoding::Gzip => {
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(GZIP_LEVEL));
            encoder.write_all(bytes).ok()?;
            encoder.finish().ok()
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
    if let Ok(value) = HeaderValue::from_bytes(&weak) {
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
