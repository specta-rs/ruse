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
//! encoding. Compressible responses get `Vary: Accept-Encoding`. Compressed
//! responses additionally get `Content-Encoding`, an updated
//! `Content-Length`, a weak `ETag`, and have integrity headers describing the
//! uncompressed bytes removed. Responses left unencoded keep their validators.
//! The layer respects
//! `Cache-Control: no-transform`, `Range` requests and `Content-Range`
//! responses, and returns `406 Not Acceptable` when `identity` is excluded
//! and the response is left unencoded. `304 Not Modified` responses derive
//! `Vary` from their `Content-Type` and the negotiated encoding. A `304`
//! whose `Content-Type` is compressible and that is revalidated with a weak
//! `If-None-Match` tag matching its `ETag` also gets a weak `ETag` and has
//! integrity headers removed, matching the compressed `200` it revalidates.
//! Responses revalidated with a strong tag, and `304`s without a
//! `Content-Type`, get `Vary` but keep their validators.
//!
//! Encoding runs synchronously in the response future, so a large buffered
//! response occupies the executor thread while it is compressed. Use
//! [`Compression::min_size`] to avoid paying that cost for small bodies, and
//! prefer streamed bodies for very large responses, which pass through
//! uncompressed. A `HEAD` response from a handler that returns the buffered
//! body still encodes it so its `Content-Encoding` and `Content-Length` match
//! the `GET` response before the router discards the body. Handlers that
//! return an empty body for `HEAD` are not compressed, so their headers may
//! differ from `GET`; `ruse-static` returns the body to layers through the
//! router and lets the router discard it after encoding.

use std::io::Write;

use http::{HeaderMap, HeaderName, HeaderValue, Response as HttpResponse, StatusCode, header};

use crate::body::Body;
use crate::handler::ErasedEndpoint;
use crate::layer::{ServerFuture, ServerLayer, ServerRequest};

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
/// `Content-Type`, is at least [`min_size`](Self::min_size) bytes and does
/// not already have a `Content-Encoding` or `Content-Range`. Compression
/// failures leave the body unencoded, keep its validators, and leave the
/// response without `Content-Encoding`, though compressible responses still
/// carry the layer's `Vary` header.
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
    fn wrap(
        &self,
        _endpoint: Option<&ErasedEndpoint>,
        request: &ServerRequest,
        next: ServerFuture,
    ) -> ServerFuture {
        let negotiation = negotiated_encoding(request.headers());
        let skip = request.headers().contains_key(header::RANGE)
            || has_cache_directive(request.headers(), "no-transform");
        let if_none_match: Vec<HeaderValue> = request
            .headers()
            .get_all(header::IF_NONE_MATCH)
            .iter()
            .cloned()
            .collect();
        let min_size = self.min_size;
        Box::pin(async move {
            let response = next.await;
            if skip {
                if unacceptable(&negotiation, &response) {
                    return not_acceptable();
                }
                let mut response = response;
                if response.status() == StatusCode::NOT_MODIFIED {
                    if not_modified_is_compressible(response.headers()) {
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
            let response =
                compress_response(response, negotiation.encoding, min_size, &if_none_match);
            if unacceptable(&negotiation, &response) {
                return not_acceptable();
            }
            response
        })
    }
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
    if_none_match: &[HeaderValue],
) -> HttpResponse<Body> {
    if response.status() == StatusCode::NOT_MODIFIED {
        return handle_not_modified(response, encoding, if_none_match);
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
    let (mut parts, body) = response.into_parts();
    let bytes = match body.try_into_full() {
        Ok(bytes) => bytes,
        Err(body) => return HttpResponse::from_parts(parts, body),
    };
    let Some(encoding) = encoding else {
        return HttpResponse::from_parts(parts, Body::from(bytes));
    };
    if bytes.is_empty() || bytes.len() < min_size {
        return HttpResponse::from_parts(parts, Body::from(bytes));
    }
    let Some(compressed) = encode(&bytes, encoding) else {
        return HttpResponse::from_parts(parts, Body::from(bytes));
    };
    if compressed.len() >= bytes.len() {
        return HttpResponse::from_parts(parts, Body::from(bytes));
    }
    weaken_etag(&mut parts.headers);
    remove_integrity_headers(&mut parts.headers);
    parts.headers.insert(
        header::CONTENT_ENCODING,
        HeaderValue::from_static(encoding.as_str()),
    );
    parts.headers.remove(header::CONTENT_LENGTH);
    if let Ok(length) = HeaderValue::from_str(&compressed.len().to_string()) {
        parts.headers.insert(header::CONTENT_LENGTH, length);
    }
    HttpResponse::from_parts(parts, Body::from(compressed))
}

fn handle_not_modified(
    response: HttpResponse<Body>,
    encoding: Option<Encoding>,
    if_none_match: &[HeaderValue],
) -> HttpResponse<Body> {
    let mut response = response;
    let headers = response.headers_mut();
    if !not_modified_is_compressible(headers) {
        return response;
    }
    append_vary(headers);
    if encoding.is_some()
        && not_modified_has_compressible_content_type(headers)
        && weak_etag_matches(headers.get(header::ETAG), if_none_match)
    {
        weaken_etag(headers);
        remove_integrity_headers(headers);
    }
    response
}

fn not_modified_has_compressible_content_type(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(is_compressible)
}

fn not_modified_is_compressible(headers: &HeaderMap) -> bool {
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
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_none_or(is_compressible)
}

fn unacceptable(negotiation: &Negotiation, response: &HttpResponse<Body>) -> bool {
    response_can_have_body(response.status())
        && !negotiation.identity_acceptable()
        && !negotiation.accepts_response_encoding(response.headers())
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

fn negotiated_encoding(headers: &HeaderMap) -> Negotiation {
    let mut brotli = None;
    let mut gzip = None;
    let mut identity = None;
    let mut wildcard = None;
    let mut other_codings: Vec<(String, f32)> = Vec::new();
    for value in headers.get_all(header::ACCEPT_ENCODING) {
        let Ok(value) = value.to_str() else {
            continue;
        };
        for entry in value.split(',') {
            let mut parts = entry.split(';');
            let coding = parts.next().unwrap_or_default().trim();
            if coding.is_empty() {
                continue;
            }
            let mut quality = 1.0_f32;
            for parameter in parts {
                let Some((name, value)) = parameter.split_once('=') else {
                    continue;
                };
                if name.trim().eq_ignore_ascii_case("q")
                    && let Ok(parsed) = value.trim().parse::<f32>()
                    && parsed.is_finite()
                {
                    quality = parsed.clamp(0.0, 1.0);
                }
            }
            if coding.eq_ignore_ascii_case("br") {
                brotli = Some(quality);
            } else if coding.eq_ignore_ascii_case("gzip") || coding.eq_ignore_ascii_case("x-gzip") {
                gzip = Some(quality);
            } else if coding.eq_ignore_ascii_case("identity") {
                identity = Some(quality);
            } else if coding.eq_ignore_ascii_case("*") {
                wildcard = Some(quality);
            } else if let Some((_, previous)) = other_codings
                .iter_mut()
                .find(|(name, _)| name.eq_ignore_ascii_case(coding))
            {
                *previous = quality;
            } else {
                other_codings.push((coding.to_owned(), quality));
            }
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

fn weak_etag_matches(response_etag: Option<&HeaderValue>, if_none_match: &[HeaderValue]) -> bool {
    let Some(response_etag) = response_etag.and_then(|value| value.to_str().ok()) else {
        return false;
    };
    let opaque = response_etag.strip_prefix("W/").unwrap_or(response_etag);
    if_none_match.iter().any(|value| {
        value
            .to_str()
            .is_ok_and(|value| weak_etag_list_matches(value, opaque))
    })
}

fn weak_etag_list_matches(value: &str, opaque: &str) -> bool {
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        while index < bytes.len() && matches!(bytes[index], b' ' | b'\t' | b',') {
            index += 1;
        }
        if index >= bytes.len() {
            break;
        }
        let weak = bytes[index..].starts_with(b"W/");
        if weak {
            index += 2;
        }
        if index >= bytes.len() || bytes[index] != b'"' {
            while index < bytes.len() && bytes[index] != b',' {
                index += 1;
            }
            continue;
        }
        let start = index;
        index += 1;
        while index < bytes.len() && bytes[index] != b'"' {
            index += 1;
        }
        if index < bytes.len() {
            index += 1;
        }
        let tag = &value[start..index];
        if weak && tag == opaque {
            return true;
        }
    }
    false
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
