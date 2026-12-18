use std::{
    borrow::Cow,
    collections::HashMap,
    io::{self, Read, Seek, SeekFrom},
    path::{Component, Path, PathBuf},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use futures_core::Stream;
use http::{
    HeaderValue, Request as HttpRequest, Response as HttpResponse, StatusCode,
    header::{ALLOW, CACHE_CONTROL, CONTENT_TYPE, ETAG},
};
use ruse::{Body, Router, bytes::Bytes};

use crate::conditional::{EntityHeaders, etag, etag_reader};

const IMMUTABLE_CACHE: &str = "public, max-age=31536000, immutable";
const HTML_CACHE: &str = "no-cache";
const PUBLIC_CACHE: &str = "public, max-age=3600";

/// One file compiled into the binary, for [`StaticAssets::embedded`].
///
/// [`bundled!`](crate::bundled) generates these with [`include_bytes!`] in
/// release builds; build them by hand for a small, fixed set of files.
///
/// # Examples
///
/// ```
/// use ruse_static::EmbeddedFile;
///
/// static FILES: &[EmbeddedFile] = &[
///     EmbeddedFile { path: "index.html", bytes: b"<h1>Hello</h1>" },
///     EmbeddedFile { path: "robots.txt", bytes: b"User-agent: *" },
/// ];
/// # assert_eq!(FILES.len(), 2);
/// ```
#[derive(Clone, Copy, Debug)]
pub struct EmbeddedFile {
    /// The file's path relative to the site root, using forward slashes.
    ///
    /// A leading `/` is ignored, so `"/index.html"` and `"index.html"` are the
    /// same file. The path is matched exactly against the decoded request
    /// path; it is not normalised further, so avoid `.`, `..` and empty
    /// segments.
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
    content: ResourceContent,
    etag: Option<String>,
}

enum ResourceContent {
    Bytes(Cow<'static, [u8]>),
    File(std::fs::File),
}

/// A static site served by a Ruse router fallback.
///
/// Create one with [`disk`](Self::disk), [`embedded`](Self::embedded) or
/// [`bundled!`](crate::bundled), adjust it with the builder methods, then add
/// it to a [`Router`] with [`attach`](Self::attach) (as the root fallback) or
/// [`into_router`](Self::into_router) (to [`nest`](Router::nest) under a
/// prefix). A disk source reads files on each request; an embedded source
/// serves bytes compiled into the binary, with `ETag`s computed once up front.
///
/// The site supports `GET` and `HEAD`, resolves index files, sends strong
/// `ETag`s with conditional `304` responses, and serves `index.html` for
/// unknown routes outside `/api` and `/.well-known` so a client-side router
/// can handle them. [`serve`](Self::serve) documents the full request
/// handling. The fallback is not part of an `OpenAPI` document.
///
/// Cloning is cheap for an embedded site: the file table is shared.
///
/// # Examples
///
/// ```
/// use http::{Request, StatusCode};
/// use ruse::{Body, Router, Input};
/// use ruse_static::{EmbeddedFile, StaticAssets};
///
/// static FILES: &[EmbeddedFile] = &[
///     EmbeddedFile { path: "index.html", bytes: b"<h1>Home</h1>" },
///     EmbeddedFile { path: "docs/index.html", bytes: b"<h1>Docs</h1>" },
/// ];
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = StaticAssets::embedded(FILES).attach(Router::new());
///
/// for path in ["/docs", "/docs/"] {
///     let response = router.handle(Request::get(path).body(Body::empty()).unwrap()).await;
///     assert_eq!(response.status(), StatusCode::OK);
///     assert_eq!(&response.into_body().collect().await.unwrap()[..], b"<h1>Docs</h1>");
/// }
/// # }
/// ```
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
    /// while the server is running; [`bundled!`](crate::bundled) uses it in
    /// debug builds. `root` is not checked here: a missing directory makes
    /// every path `404`, and changes on disk are visible on the next request.
    /// A relative `root` is resolved against the process's working directory.
    ///
    /// The `ETag` is recomputed from the file's bytes on every request. Only
    /// regular files are served. Symlinks are followed as long as the file
    /// they resolve to is inside `root`; one that leads outside it is a
    /// `404`. I/O errors other than "not found" produce an empty
    /// `500 Internal Server Error`.
    ///
    /// # Examples
    ///
    /// ```
    /// use http::{Request, StatusCode};
    /// use ruse::{Body, Router, Input};
    /// use ruse_static::StaticAssets;
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let root = std::env::temp_dir().join(format!("ruse-static-doc-{}", std::process::id()));
    /// std::fs::create_dir_all(&root).unwrap();
    /// std::fs::write(root.join("index.html"), "<h1>v1</h1>").unwrap();
    ///
    /// let router = StaticAssets::disk(&root).attach(Router::new());
    /// let get = || Request::get("/").body(Body::empty()).unwrap();
    ///
    /// let first = router.handle(get()).await;
    /// assert_eq!(first.status(), StatusCode::OK);
    ///
    /// // A rebuilt file is served without restarting, with a new `ETag`.
    /// std::fs::write(root.join("index.html"), "<h1>v2</h1>").unwrap();
    /// let second = router.handle(get()).await;
    /// assert_ne!(first.headers()["etag"], second.headers()["etag"]);
    /// assert_eq!(&second.into_body().collect().await.unwrap()[..], b"<h1>v2</h1>");
    /// # std::fs::remove_dir_all(&root).unwrap();
    /// # }
    /// ```
    pub fn disk(root: impl Into<PathBuf>) -> Self {
        Self::new(Source::Disk(root.into()))
    }

    /// Serves files embedded in the binary.
    ///
    /// Each file's `ETag` is computed once, here. When two entries have the
    /// same path (after removing a leading `/`), the first one wins.
    /// [`bundled!`](crate::bundled) calls this in release builds with every
    /// file of the bundle.
    ///
    /// # Examples
    ///
    /// ```
    /// use http::{Request, StatusCode};
    /// use ruse::{Body, Router, Input};
    /// use ruse_static::{EmbeddedFile, StaticAssets};
    ///
    /// static FILES: &[EmbeddedFile] = &[
    ///     EmbeddedFile { path: "logo.svg", bytes: b"<svg/>" },
    /// ];
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = StaticAssets::embedded(FILES).attach(Router::new());
    /// let response = router.handle(Request::get("/logo.svg").body(Body::empty()).unwrap()).await;
    /// assert_eq!(response.status(), StatusCode::OK);
    /// assert_eq!(response.headers()["content-type"], "image/svg+xml; charset=utf-8");
    /// assert_eq!(response.headers()["cache-control"], "public, max-age=3600");
    /// # }
    /// ```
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
    /// The default is `index.html`. `index` is a path relative to the site
    /// root; a leading `/` is ignored, and an empty path disables the
    /// fallback like [`without_spa_fallback`](Self::without_spa_fallback).
    /// If the file does not exist, unknown routes get `404`. This does not
    /// change which file serves `/` or a directory: that is always
    /// `index.html`.
    ///
    /// # Examples
    ///
    /// ```
    /// use http::{Request, StatusCode};
    /// use ruse::{Body, Router, Input};
    /// use ruse_static::{EmbeddedFile, StaticAssets};
    ///
    /// static FILES: &[EmbeddedFile] = &[
    ///     EmbeddedFile { path: "index.html", bytes: b"landing" },
    ///     EmbeddedFile { path: "app.html", bytes: b"app shell" },
    /// ];
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = StaticAssets::embedded(FILES).spa_index("app.html").attach(Router::new());
    /// let response = router.handle(Request::get("/inbox/42").body(Body::empty()).unwrap()).await;
    /// assert_eq!(&response.into_body().collect().await.unwrap()[..], b"app shell");
    /// # }
    /// ```
    #[must_use]
    pub fn spa_index(mut self, index: &'static str) -> Self {
        let index = index.trim_start_matches('/');
        self.spa_index = (!index.is_empty()).then_some(index);
        self
    }

    /// Disables the client-side route fallback, so unknown paths return `404`.
    ///
    /// Use this for sites that are not single-page apps, such as a folder of
    /// downloads or a pre-rendered documentation site with its own
    /// `404.html`. Index files for `/` and directories are still served.
    ///
    /// # Examples
    ///
    /// ```
    /// use http::{Request, StatusCode};
    /// use ruse::{Body, Router, Input};
    /// use ruse_static::{EmbeddedFile, StaticAssets};
    ///
    /// static FILES: &[EmbeddedFile] = &[EmbeddedFile { path: "index.html", bytes: b"home" }];
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = StaticAssets::embedded(FILES).without_spa_fallback().attach(Router::new());
    /// let get = |path: &str| Request::get(path).body(Body::empty()).unwrap();
    /// assert_eq!(router.handle(get("/")).await.status(), StatusCode::OK);
    /// assert_eq!(router.handle(get("/missing")).await.status(), StatusCode::NOT_FOUND);
    /// # }
    /// ```
    #[must_use]
    pub fn without_spa_fallback(mut self) -> Self {
        self.spa_index = None;
        self
    }

    /// Excludes `prefix` and paths beneath it from the client-side route
    /// fallback, so protocol endpoints keep their own `404` responses.
    ///
    /// `/api` and `/.well-known` are always excluded; this adds to them.
    /// Leading and trailing slashes are normalised, and an empty prefix is
    /// ignored. A prefix matches whole segments: `/oauth` excludes `/oauth`
    /// and `/oauth/callback` but not `/oauthx`. The request path is
    /// percent-decoded and empty segments are dropped before matching, so
    /// `/%6fauth/x` and `//oauth/x` are excluded too.
    ///
    /// Exclusion only affects the fallback: real files below the prefix are
    /// still served. A nested site matches `prefix` relative to its own root,
    /// not the enclosing router's path.
    ///
    /// # Examples
    ///
    /// ```
    /// use http::{Request, StatusCode};
    /// use ruse::{Body, Router, Input};
    /// use ruse_static::{EmbeddedFile, StaticAssets};
    ///
    /// static FILES: &[EmbeddedFile] = &[EmbeddedFile { path: "index.html", bytes: b"app" }];
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = StaticAssets::embedded(FILES).exclude_prefix("/oauth").attach(Router::new());
    /// let get = |path: &str| Request::get(path).body(Body::empty()).unwrap();
    /// assert_eq!(router.handle(get("/oauth/callback")).await.status(), StatusCode::NOT_FOUND);
    /// assert_eq!(router.handle(get("/oauthx")).await.status(), StatusCode::OK);
    /// # }
    /// ```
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
    /// [`Router::nest`]. A nested site sees request paths with the prefix
    /// removed, so `/docs/guide` reaches it as `/guide`, and its exclusions
    /// and SPA fallback apply relative to that. The longest matching fallback
    /// prefix wins, so a root site added with [`attach`](Self::attach) still
    /// serves everything outside `/docs`.
    ///
    /// # Examples
    ///
    /// ```
    /// use http::Request;
    /// use ruse::{Body, Router, Input};
    /// use ruse_static::{EmbeddedFile, StaticAssets};
    ///
    /// static WEB: &[EmbeddedFile] = &[EmbeddedFile { path: "index.html", bytes: b"web" }];
    /// static DOCS: &[EmbeddedFile] = &[EmbeddedFile { path: "index.html", bytes: b"docs" }];
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = StaticAssets::embedded(WEB)
    ///     .attach(Router::new().nest("/docs", StaticAssets::embedded(DOCS).into_router()));
    ///
    /// let body = async |path: &str| {
    ///     let response = router.handle(Request::get(path).body(Body::empty()).unwrap()).await;
    ///     response.into_body().collect().await.unwrap()
    /// };
    /// assert_eq!(&body("/docs/guide").await[..], b"docs");
    /// assert_eq!(&body("/login").await[..], b"web");
    /// # }
    /// ```
    pub fn into_router(self) -> Router {
        Router::new().fallback(move |request| {
            let response = self.serve(&request);
            async move { response }
        })
    }

    /// Adds the static site as the router's fallback.
    ///
    /// The site then answers every request that no endpoint of `router`
    /// matches. A path that matches an endpoint with a different method still
    /// gets the router's own `405`. A router has one root fallback, so
    /// attaching a second site (or calling [`Router::fallback`]) to the same
    /// router fails validation; use [`into_router`](Self::into_router) and
    /// [`Router::nest`] for several sites.
    ///
    /// # Examples
    ///
    /// ```
    /// use http::{Request, StatusCode};
    /// use ruse::{Body, Endpoint, Responses, Router, response, Input};
    /// use ruse_static::{EmbeddedFile, StaticAssets};
    ///
    /// const HEALTH: Endpoint<Input, response::Ok<String>> = Endpoint::get("health", "/api/health");
    ///
    /// static FILES: &[EmbeddedFile] = &[EmbeddedFile { path: "index.html", bytes: b"app" }];
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let api = Router::new().with(HEALTH.handle(|_req| async { Ok(Responses::new("ok".to_owned())) }));
    /// let router = StaticAssets::embedded(FILES).attach(api);
    ///
    /// let get = |path: &str| Request::get(path).body(Body::empty()).unwrap();
    /// assert_eq!(router.handle(get("/api/health")).await.status(), StatusCode::OK);
    /// assert_eq!(router.handle(get("/dashboard")).await.status(), StatusCode::OK);
    /// assert_eq!(router.handle(get("/api/nope")).await.status(), StatusCode::NOT_FOUND);
    /// # }
    /// ```
    pub fn attach(self, router: Router) -> Router {
        router.fallback(move |request| {
            let response = self.serve(&request);
            async move { response }
        })
    }

    /// Handles one request against the static site.
    ///
    /// [`attach`](Self::attach) and [`into_router`](Self::into_router) call
    /// this from the router fallback; call it directly to serve the site from
    /// a custom fallback or another server. Only the method, path and
    /// `If-None-Match` headers are read; the query string and body are
    /// ignored.
    ///
    /// The path is handled as follows:
    ///
    /// 1. The path is percent-decoded and split on `/`; empty segments are
    ///    dropped, so `//a` is `/a`. A path that fails to decode (bad `%`
    ///    escape, invalid UTF-8), contains a NUL or `\`, or has a `.`, `..` or
    ///    drive-letter (`C:`) segment gets an empty `403 Forbidden`. Encoded
    ///    slashes (`%2F`) decode to `/` before splitting.
    /// 2. `/` resolves to `index.html`, `/dir/` to `dir/index.html`, and
    ///    `/name` to the file `name`, else `name/index.html`.
    /// 3. A `GET` or `HEAD` for a resolved file gets `200` with
    ///    `Content-Type`, `Cache-Control` and `ETag` (and no body for
    ///    `HEAD`), or an empty `304 Not Modified` with `ETag` and
    ///    `Cache-Control` when `If-None-Match` matches (see
    ///    [`EntityHeaders::matches_headers`](crate::EntityHeaders::matches_headers)).
    /// 4. Otherwise, unless the path is under an
    ///    [excluded prefix](Self::exclude_prefix), the
    ///    [SPA index](Self::spa_index) is served the same way.
    /// 5. Any other method gets `405 Method Not Allowed` with
    ///    `Allow: GET, HEAD` where step 3 or 4 would have served a file.
    /// 6. Everything else gets an empty `404 Not Found`. An I/O error reading
    ///    from disk gets an empty `500 Internal Server Error`.
    ///
    /// # Examples
    ///
    /// ```
    /// use http::{Method, Request, StatusCode};
    /// use ruse::Body;
    /// use ruse_static::{EmbeddedFile, StaticAssets};
    ///
    /// static FILES: &[EmbeddedFile] = &[EmbeddedFile { path: "index.html", bytes: b"app" }];
    /// let site = StaticAssets::embedded(FILES);
    /// let request = |method: Method, path: &str| {
    ///     Request::builder().method(method).uri(path).body(Body::empty()).unwrap()
    /// };
    ///
    /// let ok = site.serve(&request(Method::GET, "/"));
    /// assert_eq!(ok.status(), StatusCode::OK);
    ///
    /// // Revalidating with the `ETag` returns `304`.
    /// let etag = ok.headers()["etag"].clone();
    /// let mut revalidate = request(Method::GET, "/");
    /// revalidate.headers_mut().insert("if-none-match", etag);
    /// assert_eq!(site.serve(&revalidate).status(), StatusCode::NOT_MODIFIED);
    ///
    /// assert_eq!(site.serve(&request(Method::GET, "/%2e%2e/etc/passwd")).status(), StatusCode::FORBIDDEN);
    ///
    /// let post = site.serve(&request(Method::POST, "/"));
    /// assert_eq!(post.status(), StatusCode::METHOD_NOT_ALLOWED);
    /// assert_eq!(post.headers()["allow"], "GET, HEAD");
    /// ```
    pub fn serve(&self, request: &HttpRequest<Body>) -> HttpResponse<Body> {
        let path = request.uri().path();
        let Some((segments, trailing_slash)) = decode_segments(path) else {
            return empty_response(StatusCode::FORBIDDEN)
                .body(Body::empty())
                .unwrap_or_else(|_| HttpResponse::new(Body::empty()));
        };
        let excluded = self.is_excluded(&normalized_path(&segments));

        let Ok(resolved) = self.resolve(&segments, trailing_slash) else {
            return server_error();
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
            return match respond(request, &relative, resource) {
                Ok(response) => response,
                Err(_) => server_error(),
            };
        }

        if let Some(index) = self.spa_index
            && !excluded
        {
            match self.read(index) {
                Ok(Some(resource)) => {
                    return match respond(request, index, resource) {
                        Ok(response) => response,
                        Err(_) => server_error(),
                    };
                }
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
    ) -> io::Result<Option<(String, Resource)>> {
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

    fn read(&self, relative: &str) -> io::Result<Option<Resource>> {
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
                // A symlink may point anywhere; only serve files whose real
                // path is still inside the root.
                let real = match (root.canonicalize(), path.canonicalize()) {
                    (Ok(root), Ok(real)) if real.starts_with(&root) => real,
                    (Ok(_), Ok(_)) => return Ok(None),
                    (Err(error), _) | (_, Err(error)) if is_missing_file(&error) => {
                        return Ok(None);
                    }
                    (Err(error), _) | (_, Err(error)) => return Err(error),
                };
                match std::fs::File::open(&real) {
                    Ok(file) => Ok(Some(Resource {
                        content: ResourceContent::File(file),
                        etag: None,
                    })),
                    Err(error) if is_missing_file(&error) => Ok(None),
                    Err(error) => Err(error),
                }
            }
            Source::Embedded(site) => Ok(site.files.get(relative).map(|file| Resource {
                content: ResourceContent::Bytes(Cow::Borrowed(file.bytes)),
                etag: Some(file.etag.clone()),
            })),
        }
    }
}

fn respond(
    request: &HttpRequest<Body>,
    relative: &str,
    resource: Resource,
) -> io::Result<HttpResponse<Body>> {
    let Resource {
        content,
        etag: cached_etag,
    } = resource;
    let (etag, source) = match content {
        ResourceContent::Bytes(bytes) => {
            let etag = cached_etag.unwrap_or_else(|| etag(bytes.as_ref()));
            (etag, BodySource::Bytes(bytes))
        }
        ResourceContent::File(mut file) => {
            let (etag, len) = etag_reader(&mut file)?;
            file.seek(SeekFrom::Start(0))?;
            (etag, BodySource::File { file, len })
        }
    };
    let headers = EntityHeaders::new(etag);
    let cache_control = cache_control(relative);
    if headers.matches_headers(request.headers()) {
        return Ok(empty_response(StatusCode::NOT_MODIFIED)
            .header(
                ETAG,
                HeaderValue::from_str(&headers.etag).unwrap_or(HeaderValue::from_static("")),
            )
            .header(CACHE_CONTROL, HeaderValue::from_static(cache_control))
            .body(Body::empty())
            .unwrap_or_else(|_| HttpResponse::new(Body::empty())));
    }

    let body = if request.method() == http::Method::HEAD {
        Body::empty()
    } else {
        match source {
            BodySource::Bytes(Cow::Borrowed(slice)) => Body::from(slice),
            BodySource::Bytes(Cow::Owned(vec)) => Body::from(vec),
            BodySource::File { len: 0, .. } => Body::empty(),
            BodySource::File { file, len } => Body::from_stream(FileChunks {
                file,
                remaining: len,
            })
            .with_length(len),
        }
    };

    Ok(empty_response(StatusCode::OK)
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
        .unwrap_or_else(|_| HttpResponse::new(Body::empty())))
}

enum BodySource {
    Bytes(Cow<'static, [u8]>),
    File { file: std::fs::File, len: u64 },
}

/// A disk file streamed in bounded chunks instead of read into memory at once.
struct FileChunks {
    file: std::fs::File,
    remaining: u64,
}

impl Stream for FileChunks {
    type Item = io::Result<Bytes>;

    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        const CHUNK: usize = 64 * 1024;
        let this = self.get_mut();
        if this.remaining == 0 {
            return Poll::Ready(None);
        }
        let limit = usize::try_from(this.remaining)
            .unwrap_or(usize::MAX)
            .min(CHUNK);
        let mut buffer = vec![0u8; limit];
        loop {
            match this.file.read(&mut buffer) {
                Ok(0) => {
                    this.remaining = 0;
                    return Poll::Ready(Some(Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "the static file ended before its declared length",
                    ))));
                }
                Ok(read) => {
                    this.remaining -= read as u64;
                    buffer.truncate(read);
                    return Poll::Ready(Some(Ok(Bytes::from(buffer))));
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => {
                    this.remaining = 0;
                    return Poll::Ready(Some(Err(error)));
                }
            }
        }
    }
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

fn is_missing_file(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound
            | io::ErrorKind::NotADirectory
            | io::ErrorKind::IsADirectory
            | io::ErrorKind::InvalidFilename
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
