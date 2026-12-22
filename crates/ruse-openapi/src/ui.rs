//! Plumbing shared by the documentation UI modules.

use ruse::{Endpoint, ErasedEndpoint, Input, Response, Responses, WithHeaders, response};
use specta::{Type, Types, datatype::DataType};

use ruse_static::conditional::{self, ConditionalHeaders, EntityHeaders};
#[cfg(any(
    all(feature = "scalar-bundled", not(feature = "scalar-cdn")),
    all(feature = "swagger-bundled", not(feature = "swagger-cdn")),
))]
use ruse_static::precompressed::{Precompressed, accepts_brotli_values};

/// The content type of a generated HTML page.
pub(crate) const HTML_CONTENT_TYPE: &str = "text/html; charset=utf-8";

/// Cache a versioned asset forever.
#[cfg(any(
    all(feature = "scalar-bundled", not(feature = "scalar-cdn")),
    all(feature = "swagger-bundled", not(feature = "swagger-cdn")),
))]
pub(crate) const IMMUTABLE_CACHE: &str = "public, max-age=31536000, immutable";

/// Revalidate the page on every request.
pub(crate) const PAGE_CACHE: &str = "no-cache";

/// A page or script body.
///
/// The bytes are shared, so serving a page or a bundled asset never copies
/// it.
#[derive(Clone, Debug)]
pub(crate) struct Asset(pub(crate) ruse::bytes::Bytes);

impl Type for Asset {
    fn definition(types: &mut Types) -> DataType {
        <String as Type>::definition(types)
    }
}

impl From<Asset> for ruse::bytes::Bytes {
    fn from(asset: Asset) -> Self {
        asset.0
    }
}

/// The request header that picks a bundled asset's representation.
#[cfg(any(
    all(feature = "scalar-bundled", not(feature = "scalar-cdn")),
    all(feature = "swagger-bundled", not(feature = "swagger-cdn")),
))]
#[derive(Debug, serde::Deserialize, Type)]
pub(crate) struct AcceptEncoding {
    /// Every `Accept-Encoding` field line.
    #[serde(rename = "accept-encoding")]
    accept_encoding: Option<Vec<String>>,
}

/// The headers of a bundled asset response.
#[cfg(any(
    all(feature = "scalar-bundled", not(feature = "scalar-cdn")),
    all(feature = "swagger-bundled", not(feature = "swagger-cdn")),
))]
#[derive(Debug, serde::Serialize, Type)]
pub(crate) struct EncodingHeaders {
    /// `br` when the embedded Brotli bytes are sent as they are; absent
    /// when they were decompressed.
    #[serde(rename = "content-encoding")]
    content_encoding: Option<&'static str>,
    /// Always `accept-encoding`: the representation depends on it.
    vary: &'static str,
}

/// An endpoint serving one Brotli-compressed asset.
#[cfg(any(
    all(feature = "scalar-bundled", not(feature = "scalar-cdn")),
    all(feature = "swagger-bundled", not(feature = "swagger-cdn")),
))]
type AssetApi =
    Endpoint<Input<(), (), AcceptEncoding>, response::Ok<ruse::Bytes<Asset>, EncodingHeaders>>;

/// An endpoint serving one revalidatable HTML page.
type PageApi = Endpoint<
    Input<(), (), ConditionalHeaders>,
    (
        response::Ok<ruse::Bytes<Asset>, EntityHeaders>,
        response::NotModified<(), EntityHeaders>,
    ),
>;

/// Builds an endpoint that serves the Brotli-compressed `asset` as
/// `content_type` with a fixed `cache_control` header.
///
/// The binary only holds the compressed bytes. A client that accepts `br`
/// gets them as they are, with `Content-Encoding: br`; any other client gets
/// them decompressed in memory, once per process, on its first request.
///
/// Its operation id is `"{docs}.{id}"`, namespaced by the docs path so
/// several docs routers can be merged into one router.
#[cfg(any(
    all(feature = "scalar-bundled", not(feature = "scalar-cdn")),
    all(feature = "swagger-bundled", not(feature = "swagger-cdn")),
))]
pub(crate) fn asset_endpoint(
    docs: &'static str,
    id: &'static str,
    path: &'static str,
    content_type: &'static str,
    cache_control: &'static str,
    asset: &'static Precompressed,
) -> ErasedEndpoint {
    // Operation ids are `&'static str`. A docs router is built once, so the
    // few bytes leaked per asset are bounded by the number of docs routers.
    let id: &'static str = Box::leak(format!("{docs}.{id}").into_boxed_str());
    AssetApi::get(id, path)
        .annotate(crate::OpenAPI::Exclude(true))
        .responses(
            Response::new()
                .content_type(content_type)
                .header("cache-control", cache_control),
        )
        .handle(move |request| {
            let brotli = request
                .headers
                .accept_encoding
                .as_deref()
                .is_some_and(|values| accepts_brotli_values(values.iter().map(String::as_str)));
            let (bytes, content_encoding) = if brotli {
                (ruse::bytes::Bytes::from_static(asset.brotli()), Some("br"))
            } else {
                let bytes = asset
                    .decompressed()
                    .expect("the bundled documentation assets are valid Brotli");
                (bytes, None)
            };
            let headers = EncodingHeaders {
                content_encoding,
                vary: "accept-encoding",
            };
            async move { Ok(Responses::new(WithHeaders(Asset(bytes), headers))) }
        })
}

/// Builds an endpoint that serves the page `asset` as `content_type` with a
/// fixed `cache_control` header and a strong `ETag`.
///
/// A request whose `If-None-Match` matches the `ETag` gets `304 Not Modified`
/// with an empty body, so a client that already has the page does not download
/// it again. Every repeated `If-None-Match` field line is checked, because RFC
/// 9110 combines them into one list.
///
/// Its operation id is `"{docs}.{id}"`, namespaced by the docs path so
/// several docs routers can be merged into one router.
pub(crate) fn page_endpoint(
    docs: &'static str,
    id: &'static str,
    path: &'static str,
    content_type: &'static str,
    cache_control: &'static str,
    asset: Asset,
) -> ErasedEndpoint {
    // Operation ids are `&'static str`. A docs router is built once, so the
    // few bytes leaked per asset are bounded by the number of docs routers.
    let id: &'static str = Box::leak(format!("{docs}.{id}").into_boxed_str());
    let etag = conditional::etag(&asset.0);
    PageApi::get(id, path)
        .annotate(crate::OpenAPI::Exclude(true))
        .responses((
            Response::new()
                .content_type(content_type)
                .header("cache-control", cache_control),
            Response::new().header("cache-control", cache_control),
        ))
        .handle(move |request| {
            let asset = asset.clone();
            let etag = etag.clone();
            async move {
                let headers = EntityHeaders::new(etag);
                if headers.matches(&request.headers) {
                    return Ok(Responses::new(WithHeaders((), headers)));
                }
                Ok(Responses::new(WithHeaders(asset, headers)))
            }
        })
}

/// Trims a trailing slash from a docs path, keeping the root.
pub(crate) fn normalize_path(path: &'static str) -> &'static str {
    let path = path.trim_end_matches('/');
    if path.is_empty() { "/" } else { path }
}

/// The path of an asset served next to the page at `path`.
#[cfg(any(
    all(feature = "scalar-bundled", not(feature = "scalar-cdn")),
    all(feature = "swagger-bundled", not(feature = "swagger-cdn")),
))]
pub(crate) fn asset_path(path: &str, name: &str) -> String {
    if path == "/" {
        format!("/{name}")
    } else {
        format!("{path}/{name}")
    }
}

/// Mounts a docs router whose endpoint paths are relative to `path`.
///
/// `nest` rejects a trailing slash, so the root serves the endpoints where
/// they already are. Every other path is valid once the trailing slash is
/// normalized away.
pub(crate) fn mount(path: &'static str, inner: ruse::Router) -> ruse::Router {
    if path == "/" {
        inner
    } else {
        ruse::Router::new().nest(path, inner)
    }
}

/// Escapes text for HTML text and attribute values.
pub(crate) fn escape_html(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            _ => escaped.push(character),
        }
    }
    escaped
}

/// Serializes a page's configuration so quotes and line breaks cannot escape
/// the inline script.
pub(crate) fn script_json(value: &serde_json::Value) -> String {
    serde_json::to_string(value)
        .expect("the UI configuration is always serializable")
        .replace("</", "<\\/")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}
