use std::{
    borrow::Cow,
    collections::HashMap,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use http::{
    HeaderValue, Request as HttpRequest, Response as HttpResponse, StatusCode,
    header::{ALLOW, CACHE_CONTROL, CONTENT_TYPE, ETAG},
};
use ruse::{Body, Router};

use crate::conditional::{EntityHeaders, etag};

const IMMUTABLE_CACHE: &str = "public, max-age=31536000, immutable";
const HTML_CACHE: &str = "no-cache";
const PUBLIC_CACHE: &str = "public, max-age=3600";

/// One file compiled into the binary.
#[derive(Clone, Copy, Debug)]
pub struct EmbeddedFile {
    /// The file's path relative to the site root, using forward slashes.
    pub path: &'static str,
    /// The file's contents.
    pub bytes: &'static [u8],
}

#[derive(Debug)]
struct EmbeddedSite {
    files: HashMap<&'static str, EmbeddedEntry>,
}

#[derive(Debug)]
struct EmbeddedEntry {
    bytes: &'static [u8],
    etag: String,
}

#[derive(Clone, Debug)]
enum Source {
    Disk(PathBuf),
    Embedded(Arc<EmbeddedSite>),
}

struct Resource {
    bytes: Cow<'static, [u8]>,
    etag: Option<String>,
}

/// A static site served by a Ruse router fallback.
///
/// A debug-style disk source reads files per request; an embedded source serves
/// bytes compiled into the binary. The site supports `GET` and `HEAD`, resolves
/// index files, sends strong `ETag`s with conditional `304` responses, and
/// serves `index.html` for unknown non-protocol routes so a client-side router
/// can handle them.
#[derive(Clone, Debug)]
pub struct StaticAssets {
    source: Source,
    spa_index: Option<&'static str>,
    excluded_prefixes: Vec<String>,
}

impl StaticAssets {
    fn new(source: Source) -> Self {
        Self {
            source,
            spa_index: Some("index.html"),
            excluded_prefixes: vec!["/api".to_owned(), "/.well-known".to_owned()],
        }
    }

    /// Serves files from `root` on disk, reading each file when requested.
    ///
    /// This is intended for development builds where the frontend is rebuilt
    /// while the server is running.
    pub fn disk(root: impl Into<PathBuf>) -> Self {
        Self::new(Source::Disk(root.into()))
    }

    /// Serves files embedded in the binary.
    pub fn embedded(files: &'static [EmbeddedFile]) -> Self {
        let mut entries: HashMap<&'static str, EmbeddedEntry> = HashMap::with_capacity(files.len());
        for file in files {
            entries
                .entry(file.path.trim_start_matches('/'))
                .or_insert_with(|| EmbeddedEntry {
                    bytes: file.bytes,
                    etag: etag(file.bytes),
                });
        }
        Self::new(Source::Embedded(Arc::new(EmbeddedSite { files: entries })))
    }

    /// Sets the file served for unknown client-side routes.
    ///
    /// The default is `index.html`.
    #[must_use]
    pub fn spa_index(mut self, index: &'static str) -> Self {
        let index = index.trim_start_matches('/');
        self.spa_index = (!index.is_empty()).then_some(index);
        self
    }

    /// Disables the client-side route fallback, so unknown paths return `404`.
    #[must_use]
    pub fn without_spa_fallback(mut self) -> Self {
        self.spa_index = None;
        self
    }

    /// Excludes `prefix` and paths beneath it from the client-side route
    /// fallback, so protocol endpoints keep their own `404` responses.
    ///
    /// Leading and trailing slashes are normalized. A nested site matches
    /// `prefix` relative to its own root, not the enclosing router's path.
    #[must_use]
    pub fn exclude_prefix(mut self, prefix: &'static str) -> Self {
        let prefix = prefix.trim_matches('/');
        if !prefix.is_empty() {
            self.excluded_prefixes.push(format!("/{prefix}"));
        }
        self
    }

    /// Wraps the static site in a router with this site as its fallback.
    ///
    /// Useful for mounting several asset sets at different prefixes with
    /// [`Router::nest`].
    pub fn into_router(self) -> Router {
        Router::new().fallback(move |request| {
            let response = self.serve(&request);
            async move { response }
        })
    }

    /// Adds the static site as the router's fallback.
    pub fn attach(self, router: Router) -> Router {
        router.fallback(move |request| {
            let response = self.serve(&request);
            async move { response }
        })
    }

    /// Handles one request against the static site.
    ///
    /// Returns `403` for traversal attempts, `405` for methods other than
    /// `GET` and `HEAD` that the site would otherwise serve, and `404` when
    /// no file matches or the path is excluded.
    pub fn serve(&self, request: &HttpRequest<Body>) -> HttpResponse<Body> {
        let path = request.uri().path();
        let Some((segments, trailing_slash)) = decode_segments(path) else {
            return empty_response(StatusCode::FORBIDDEN)
                .body(Body::empty())
                .unwrap_or_else(|_| HttpResponse::new(Body::empty()));
        };
        let excluded = self.is_excluded(&normalized_path(&segments));

        let resolved = match self.resolve(&segments, trailing_slash) {
            Ok(resolved) => resolved,
            Err(_) => return server_error(),
        };

        let method = request.method();
        if method != http::Method::GET && method != http::Method::HEAD {
            let spa_available = if resolved.is_none() && !excluded {
                match self.spa_index.map(|index| self.read(index)) {
                    Some(Ok(Some(_))) => true,
                    Some(Ok(None)) | None => false,
                    Some(Err(_)) => return server_error(),
                }
            } else {
                false
            };
            if resolved.is_some() || spa_available {
                return empty_response(StatusCode::METHOD_NOT_ALLOWED)
                    .header(ALLOW, HeaderValue::from_static("GET, HEAD"))
                    .body(Body::empty())
                    .unwrap_or_else(|_| server_error());
            }
            return empty_response(StatusCode::NOT_FOUND)
                .body(Body::empty())
                .unwrap_or_else(|_| HttpResponse::new(Body::empty()));
        }

        if let Some((relative, resource)) = resolved {
            return respond(request, &relative, resource);
        }

        if let Some(index) = self.spa_index
            && !excluded
        {
            match self.read(index) {
                Ok(Some(resource)) => return respond(request, index, resource),
                Ok(None) => {}
                Err(_) => return server_error(),
            }
        }

        empty_response(StatusCode::NOT_FOUND)
            .body(Body::empty())
            .unwrap_or_else(|_| HttpResponse::new(Body::empty()))
    }

    fn is_excluded(&self, path: &str) -> bool {
        self.excluded_prefixes.iter().any(|prefix| {
            let prefix = prefix.as_str();
            path == prefix
                || path
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
    }

    fn resolve(
        &self,
        segments: &[String],
        trailing_slash: bool,
    ) -> std::io::Result<Option<(String, Resource)>> {
        if segments.is_empty() {
            return Ok(self
                .read("index.html")?
                .map(|resource| ("index.html".to_owned(), resource)));
        }

        let base = segments.join("/");
        let candidate = if trailing_slash {
            format!("{base}/index.html")
        } else {
            base.clone()
        };

        if let Some(resource) = self.read(&candidate)? {
            return Ok(Some((candidate, resource)));
        }

        if !trailing_slash {
            let index = format!("{base}/index.html");
            if let Some(resource) = self.read(&index)? {
                return Ok(Some((index, resource)));
            }
        }

        Ok(None)
    }

    fn read(&self, relative: &str) -> std::io::Result<Option<Resource>> {
        match &self.source {
            Source::Disk(root) => {
                let Some(path) = disk_path(root, relative) else {
                    return Ok(None);
                };
                let metadata = match std::fs::metadata(&path) {
                    Ok(metadata) => metadata,
                    Err(error) if is_missing_file(&error) => return Ok(None),
                    Err(error) => return Err(error),
                };
                if !metadata.is_file() {
                    return Ok(None);
                }
                match std::fs::read(&path) {
                    Ok(bytes) => Ok(Some(Resource {
                        bytes: Cow::Owned(bytes),
                        etag: None,
                    })),
                    Err(error) if is_missing_file(&error) => Ok(None),
                    Err(error) => Err(error),
                }
            }
            Source::Embedded(site) => Ok(site.files.get(relative).map(|file| Resource {
                bytes: Cow::Borrowed(file.bytes),
                etag: Some(file.etag.clone()),
            })),
        }
    }
}

fn respond(request: &HttpRequest<Body>, relative: &str, resource: Resource) -> HttpResponse<Body> {
    let Resource {
        bytes,
        etag: cached_etag,
    } = resource;
    let etag = cached_etag.unwrap_or_else(|| etag(bytes.as_ref()));
    let headers = EntityHeaders::new(etag);
    let cache_control = cache_control(relative);
    let body = if request.method() == http::Method::HEAD {
        Body::empty()
    } else {
        match bytes {
            Cow::Borrowed(slice) => Body::from(slice),
            Cow::Owned(vec) => Body::from(vec),
        }
    };

    if headers.matches_headers(request.headers()) {
        return empty_response(StatusCode::NOT_MODIFIED)
            .header(
                ETAG,
                HeaderValue::from_str(&headers.etag).unwrap_or(HeaderValue::from_static("")),
            )
            .header(CACHE_CONTROL, HeaderValue::from_static(cache_control))
            .body(Body::empty())
            .unwrap_or_else(|_| HttpResponse::new(Body::empty()));
    }

    empty_response(StatusCode::OK)
        .header(
            CONTENT_TYPE,
            HeaderValue::from_static(content_type(relative)),
        )
        .header(CACHE_CONTROL, HeaderValue::from_static(cache_control))
        .header(
            ETAG,
            HeaderValue::from_str(&headers.etag).unwrap_or(HeaderValue::from_static("")),
        )
        .body(body)
        .unwrap_or_else(|_| HttpResponse::new(Body::empty()))
}

fn normalized_path(segments: &[String]) -> String {
    format!("/{}", segments.join("/"))
}

fn is_normal_segment(segment: &str) -> bool {
    if segment.is_empty() || segment == "." || segment == ".." {
        return false;
    }
    let bytes = segment.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return false;
    }
    let mut components = Path::new(segment).components();
    matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(_)), None)
    )
}

fn disk_path(root: &Path, relative: &str) -> Option<PathBuf> {
    let mut path = root.to_path_buf();
    for segment in relative.split('/') {
        if segment.is_empty() {
            continue;
        }
        if !is_normal_segment(segment) {
            return None;
        }
        path.push(segment);
    }
    Some(path)
}

fn empty_response(status: StatusCode) -> http::response::Builder {
    HttpResponse::builder().status(status)
}

fn server_error() -> HttpResponse<Body> {
    empty_response(StatusCode::INTERNAL_SERVER_ERROR)
        .body(Body::empty())
        .unwrap_or_else(|_| HttpResponse::new(Body::empty()))
}

fn is_missing_file(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::NotFound
            | std::io::ErrorKind::NotADirectory
            | std::io::ErrorKind::IsADirectory
            | std::io::ErrorKind::InvalidFilename
    )
}

fn cache_control(relative: &str) -> &'static str {
    if relative.starts_with("assets/") {
        IMMUTABLE_CACHE
    } else if extension(relative).is_some_and(|extension| extension == "html" || extension == "htm")
    {
        HTML_CACHE
    } else {
        PUBLIC_CACHE
    }
}

fn extension(relative: &str) -> Option<String> {
    relative
        .rsplit('/')
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .map(|(_, extension)| extension.to_ascii_lowercase())
}

fn content_type(relative: &str) -> &'static str {
    let extension = extension(relative);

    match extension.as_deref() {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("json" | "map") => "application/json; charset=utf-8",
        Some("txt") => "text/plain; charset=utf-8",
        Some("xml") => "application/xml; charset=utf-8",
        Some("svg") => "image/svg+xml; charset=utf-8",
        Some("ico") => "image/x-icon",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        Some("wasm") => "application/wasm",
        Some("pdf") => "application/pdf",
        Some("webmanifest") => "application/manifest+json; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn decode_segments(path: &str) -> Option<(Vec<String>, bool)> {
    if !path.starts_with('/') {
        return None;
    }

    let decoded = percent_decode(path)?;
    if decoded.contains('\0') || decoded.contains('\\') {
        return None;
    }

    let trailing_slash = decoded.ends_with('/');
    let mut segments = Vec::new();
    for segment in decoded.split('/') {
        if segment.is_empty() {
            continue;
        }
        if !is_normal_segment(segment) {
            return None;
        }
        segments.push(segment.to_owned());
    }

    Some((segments, trailing_slash))
}

fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return None;
            }
            let high = hex_value(bytes[index + 1])?;
            let low = hex_value(bytes[index + 2])?;
            out.push((high << 4) | low);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
