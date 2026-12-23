use std::{
    borrow::Cow,
    collections::HashMap,
    fs::{File, Metadata},
    io::{self, Read, Seek, SeekFrom},
    path::{Component, Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::{Duration, SystemTime},
};

use futures_core::Stream;
use http::{
    HeaderMap, HeaderValue, Request as HttpRequest, Response as HttpResponse, StatusCode,
    header::{ALLOW, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE, ETAG},
};
use ruse::{
    Body, Router,
    bytes::{Bytes, BytesMut},
};

use crate::conditional::{etag, etag_matches_headers, etag_reader};
#[cfg(feature = "brotli")]
use crate::precompressed::{BrotliFile, Precompressed, accepts_brotli, brotli_etag};

const IMMUTABLE_CACHE: &str = "public, max-age=31536000, immutable";
const HTML_CACHE: &str = "no-cache";
const PUBLIC_CACHE: &str = "public, max-age=3600";

/// Disk files up to this size are read into memory with a single `read`
/// instead of being streamed.
const SMALL_FILE: u64 = 256 * 1024;
/// A disk file whose `ETag` isn't cached is hashed and served from the same
/// buffer when it's at most this size; larger ones are hashed in a separate
/// pass and then streamed.
const HASH_IN_MEMORY: u64 = 1024 * 1024;
/// The chunk size for streaming larger disk files.
const CHUNK: usize = 64 * 1024;
/// How long after its last change a disk file's `ETag` may be cached. A file
/// changed more recently is rehashed on every request, so a rewrite within
/// the file system's timestamp granularity can't leave a stale tag.
const RACY_WINDOW: Duration = Duration::from_secs(2);
/// The most disk `ETag`s kept; the cache is cleared when it fills up.
const ETAG_CACHE_LIMIT: usize = 4096;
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

/// An embedded file with its response headers computed up front.
#[derive(Debug)]
struct EmbeddedEntry {
    body: EmbeddedBody,
    /// The `ETag` of the uncompressed bytes.
    etag: HeaderValue,
    content_type: HeaderValue,
    cache_control: HeaderValue,
}

#[derive(Debug)]
enum EmbeddedBody {
    Plain(&'static [u8]),
    /// Brotli bytes, sent as they are to clients that accept `br` and
    /// decompressed once for the rest.
    #[cfg(feature = "brotli")]
    Brotli {
        file: Precompressed,
        /// The decompressed length.
        len: u64,
        /// The `ETag` of the Brotli representation.
        etag: HeaderValue,
    },
}

#[derive(Debug)]
struct DiskSite {
    root: PathBuf,
    /// The canonical `root`, once it exists. Refreshed when a file seems to
    /// escape it, in case the root was replaced.
    canonical_root: Mutex<Option<Arc<Path>>>,
    /// `ETag`s of files that haven't changed recently, by canonical path.
    etags: Mutex<HashMap<PathBuf, (Stamp, HeaderValue)>>,
}

/// What identifies a version of a disk file without reading it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    changed: (i64, i64),
    #[cfg(unix)]
    inode: (u64, u64),
}

impl Stamp {
    fn of(metadata: &Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            #[cfg(unix)]
            changed: (metadata.ctime(), metadata.ctime_nsec()),
            #[cfg(unix)]
            inode: (metadata.dev(), metadata.ino()),
        }
    }

    /// Whether the file last changed long enough ago that a rewrite would
    /// show up as a different stamp.
    fn is_settled(&self) -> bool {
        #[cfg(unix)]
        let changed = u64::try_from(self.changed.0)
            .ok()
            .map(|secs| SystemTime::UNIX_EPOCH + Duration::from_secs(secs));
        #[cfg(not(unix))]
        let changed = None;
        let newest = self.modified.max(changed);
        newest
            .and_then(|newest| SystemTime::now().duration_since(newest).ok())
            .is_some_and(|age| age > RACY_WINDOW)
    }
}

impl DiskSite {
    fn new(root: PathBuf) -> Self {
        Self {
            root,
            canonical_root: Mutex::new(None),
            etags: Mutex::new(HashMap::new()),
        }
    }

    /// The canonical root, computed again when `refresh` is set.
    fn canonical_root(&self, refresh: bool) -> io::Result<Arc<Path>> {
        let mut cached = self
            .canonical_root
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !refresh && let Some(root) = &*cached {
            return Ok(root.clone());
        }
        let root: Arc<Path> = self.root.canonicalize()?.into();
        *cached = Some(root.clone());
        Ok(root)
    }

    fn cached_etag(&self, path: &Path, stamp: &Stamp) -> Option<HeaderValue> {
        let etags = self
            .etags
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        etags
            .get(path)
            .filter(|(cached, _)| cached == stamp)
            .map(|(_, etag)| etag.clone())
    }

    fn store_etag(&self, path: PathBuf, stamp: Stamp, etag: &HeaderValue) {
        if !stamp.is_settled() {
            return;
        }
        let mut etags = self
            .etags
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if etags.len() >= ETAG_CACHE_LIMIT {
            etags.clear();
        }
        etags.insert(path, (stamp, etag.clone()));
    }
}

#[derive(Clone, Debug)]
enum Source {
    Disk(Arc<DiskSite>),
    Embedded(Arc<EmbeddedSite>),
}

/// A file that exists, ready to answer a request.
enum Resource<'s> {
    Embedded(&'s EmbeddedEntry),
    Disk {
        file: File,
        path: PathBuf,
        stamp: Stamp,
        etag: Option<HeaderValue>,
    },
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
    /// The `ETag` is the SHA-256 of the file's bytes. It's cached while the
    /// file's size, modification and change times stay the same; a file
    /// changed in the last two seconds is hashed again on every request. Only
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
        Self::new(Source::Disk(Arc::new(DiskSite::new(root.into()))))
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
        Self::new(Source::Embedded(Arc::new(EmbeddedSite {
            files: embedded_entries(files, 0),
        })))
    }

    /// Serves files embedded in the binary, some of them Brotli-compressed.
    ///
    /// `files` are served like [`embedded`](Self::embedded). Each
    /// [`BrotliFile`] is kept compressed in the binary and served two ways:
    ///
    /// - a client whose `Accept-Encoding` allows `br` (see
    ///   [`accepts_brotli`](crate::precompressed::accepts_brotli)) gets the
    ///   compressed bytes as they are, with `Content-Encoding: br` and the
    ///   file's `ETag` with `-br` added inside the quotes;
    /// - any other client gets the decompressed bytes and the file's `ETag`.
    ///   The file is decompressed in memory on its first such request, and the
    ///   copy is kept for the life of the site.
    ///
    /// Both representations carry `Vary: Accept-Encoding`. A `304` only
    /// matches the `ETag` of the representation the request would get. The
    /// `br` representation already has a `Content-Encoding`, so a
    /// [`Compression`](https://docs.rs/ruse/latest/ruse/struct.Compression.html)
    /// layer passes it through untouched; the decompressed one may still be
    /// encoded by it, for example with gzip.
    ///
    /// `ETag`s of `files` are computed here; those of `brotli` come from
    /// [`BrotliFile::etag`], so nothing is decompressed up front. When two
    /// entries have the same path (after removing a leading `/`), the first
    /// one wins, with `files` before `brotli`.
    /// [`bundled!`](crate::bundled) calls this in release builds when
    /// `ruse-static-build`'s `brotli` feature is enabled.
    ///
    /// Requires the `brotli` feature.
    ///
    /// # Examples
    ///
    /// ```
    /// use http::{Request, StatusCode};
    /// use ruse::{Body, Router};
    /// use ruse_static::{BrotliFile, EmbeddedFile, StaticAssets};
    ///
    /// static FILES: &[EmbeddedFile] = &[EmbeddedFile { path: "index.html", bytes: b"<h1>Hi</h1>" }];
    /// static BROTLI: &[BrotliFile] = &[BrotliFile {
    ///     path: "app.js",
    ///     // `printf 'console.log(1)' | brotli -q 11`
    ///     bytes: &[
    ///         0x8f, 0x06, 0x80, 0x63, 0x6f, 0x6e, 0x73, 0x6f, 0x6c, 0x65, 0x2e, 0x6c,
    ///         0x6f, 0x67, 0x28, 0x31, 0x29, 0x03,
    ///     ],
    ///     etag: "\"0a286891c11c056e1ab5bfc25bf5d6b2f5b06d38eac10944f678fd8a2e70c393\"",
    ///     len: 14,
    /// }];
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = StaticAssets::embedded_with_brotli(FILES, BROTLI).attach(Router::new());
    ///
    /// let request = Request::get("/app.js").header("accept-encoding", "gzip, br");
    /// let response = router.handle(request.body(Body::empty()).unwrap()).await;
    /// assert_eq!(response.headers()["content-encoding"], "br");
    /// assert_eq!(response.headers()["vary"], "accept-encoding");
    /// assert_eq!(response.into_body().collect().await.unwrap().len(), 18);
    ///
    /// let response = router.handle(Request::get("/app.js").body(Body::empty()).unwrap()).await;
    /// assert_eq!(response.status(), StatusCode::OK);
    /// assert!(response.headers().get("content-encoding").is_none());
    /// assert_eq!(&response.into_body().collect().await.unwrap()[..], b"console.log(1)");
    /// # }
    /// ```
    #[cfg(feature = "brotli")]
    #[cfg_attr(docsrs, doc(cfg(feature = "brotli")))]
    pub fn embedded_with_brotli(
        files: &'static [EmbeddedFile],
        brotli: &'static [BrotliFile],
    ) -> Self {
        let mut entries = embedded_entries(files, brotli.len());
        for file in brotli {
            entries
                .entry(file.path.trim_start_matches('/'))
                .or_insert_with_key(|path| EmbeddedEntry {
                    body: EmbeddedBody::Brotli {
                        file: Precompressed::new(file.bytes),
                        len: file.len,
                        etag: header_etag(&brotli_etag(file.etag)),
                    },
                    etag: header_etag(file.etag),
                    content_type: HeaderValue::from_static(content_type(path)),
                    cache_control: HeaderValue::from_static(cache_control(path)),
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
    /// [`attach`](Self::attach) and [`into_router`](Self::into_router) serve
    /// the same site from the router fallback; call this directly to serve the
    /// site from a custom fallback or another server. Only the method, path,
    /// `If-None-Match` headers and the router's internal `HEAD` body marker
    /// are read; the query string and body are ignored. When called from a
    /// router fallback whose layers read the `HEAD` body for this request
    /// and the file's `Content-Type` (see
    /// [`ServerLayer::reads_head_body`](ruse::ServerLayer::reads_head_body)),
    /// such as response compression for text when the client accepts an
    /// encoding, a `HEAD` request gets the representation body so those
    /// layers can see it, and the router discards the body.
    ///
    /// A `200` for `HEAD` carries the file's `Content-Length`, since its body
    /// is empty or discarded. `GET` responses leave the length to the server,
    /// which takes it from the body, so router layers can rewrite those bodies
    /// freely. A `304` carries the file's `Content-Type` as a
    /// [`NotModifiedContentType`](ruse::NotModifiedContentType) response
    /// extension rather than a header, so layers such as compression can
    /// treat it like the `200` it revalidates.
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
    ///    `Content-Type`, `Cache-Control` and `ETag` (and no body but a
    ///    `Content-Length` for `HEAD`), or an empty `304 Not Modified` with
    ///    `ETag` and `Cache-Control` when `If-None-Match` matches (see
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
        let Some((relative, trailing_slash)) = decode_path(request.uri().path()) else {
            return empty(StatusCode::FORBIDDEN);
        };
        let excluded = self.is_excluded(&relative);

        let Ok(resolved) = self.resolve(&relative, trailing_slash) else {
            return empty(StatusCode::INTERNAL_SERVER_ERROR);
        };

        let method = request.method();
        if method != http::Method::GET && method != http::Method::HEAD {
            let spa_available = if resolved.is_none() && !excluded {
                match self.spa_index.map(|index| self.read(index)) {
                    Some(Ok(Some(_))) => true,
                    Some(Ok(None)) | None => false,
                    Some(Err(_)) => return empty(StatusCode::INTERNAL_SERVER_ERROR),
                }
            } else {
                false
            };
            if resolved.is_some() || spa_available {
                let mut response = empty(StatusCode::METHOD_NOT_ALLOWED);
                response
                    .headers_mut()
                    .insert(ALLOW, HeaderValue::from_static("GET, HEAD"));
                return response;
            }
            return empty(StatusCode::NOT_FOUND);
        }

        if let Some((relative, resource)) = resolved {
            return self.respond(request, &relative, resource);
        }

        if let Some(index) = self.spa_index
            && !excluded
        {
            match self.read(index) {
                Ok(Some(resource)) => return self.respond(request, index, resource),
                Ok(None) => {}
                Err(_) => return empty(StatusCode::INTERNAL_SERVER_ERROR),
            }
        }

        empty(StatusCode::NOT_FOUND)
    }

    /// Whether `relative` (without a leading `/`) is under an excluded prefix.
    fn is_excluded(&self, relative: &str) -> bool {
        self.excluded_prefixes.iter().any(|prefix| {
            let prefix = &prefix[1..];
            relative
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
    }

    fn resolve<'a>(
        &self,
        relative: &'a str,
        trailing_slash: bool,
    ) -> io::Result<Option<(Cow<'a, str>, Resource<'_>)>> {
        if relative.is_empty() {
            return Ok(self
                .read("index.html")?
                .map(|resource| (Cow::Borrowed("index.html"), resource)));
        }

        if !trailing_slash && let Some(resource) = self.read(relative)? {
            return Ok(Some((Cow::Borrowed(relative), resource)));
        }

        let index = format!("{relative}/index.html");
        Ok(self
            .read(&index)?
            .map(|resource| (Cow::Owned(index), resource)))
    }

    fn read(&self, relative: &str) -> io::Result<Option<Resource<'_>>> {
        match &self.source {
            Source::Embedded(site) => Ok(site.files.get(relative).map(Resource::Embedded)),
            Source::Disk(site) => read_disk(site, relative),
        }
    }

    fn respond(
        &self,
        request: &HttpRequest<Body>,
        relative: &str,
        resource: Resource<'_>,
    ) -> HttpResponse<Body> {
        match resource {
            Resource::Embedded(entry) => respond_embedded(request, entry),
            Resource::Disk {
                file,
                path,
                stamp,
                etag,
            } => {
                let Source::Disk(site) = &self.source else {
                    return empty(StatusCode::INTERNAL_SERVER_ERROR);
                };
                match respond_disk(site, request, relative, file, path, stamp, etag) {
                    Ok(response) => response,
                    Err(_) => empty(StatusCode::INTERNAL_SERVER_ERROR),
                }
            }
        }
    }
}

/// Lets a [`TestRequest`](ruse::test::TestRequest) call the assets
/// directly, without attaching them to a router:
///
/// ```
/// use ruse::{StatusCode, test::TestRequest};
/// use ruse_static::{EmbeddedFile, StaticAssets};
///
/// static FILES: &[EmbeddedFile] = &[EmbeddedFile { path: "index.html", bytes: b"app" }];
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let site = StaticAssets::embedded(FILES);
/// let response = TestRequest::get(&site, "/").send().await.assert_status(StatusCode::OK);
/// assert_eq!(response.text(), "app");
/// # }
/// ```
impl ruse::test::TestService for StaticAssets {
    fn call(&self, request: HttpRequest<Body>) -> impl Future<Output = HttpResponse<Body>> {
        std::future::ready(self.serve(&request))
    }
}

/// Opens `relative` below the disk root, if it's a regular file whose real
/// path is inside the root.
fn read_disk(site: &DiskSite, relative: &str) -> io::Result<Option<Resource<'static>>> {
    let Some(path) = disk_path(&site.root, relative) else {
        return Ok(None);
    };
    // A plain `stat` rules out missing paths and directories cheaply, before
    // resolving every component of the path.
    match std::fs::metadata(&path) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Ok(None),
        Err(error) if is_missing_file(&error) => return Ok(None),
        Err(error) => return Err(error),
    }
    // A symlink may point anywhere; only serve files whose real path is
    // still inside the root.
    let real = match path.canonicalize() {
        Ok(real) => real,
        Err(error) if is_missing_file(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    let root = match site.canonical_root(false) {
        Ok(root) => root,
        Err(error) if is_missing_file(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    if !real.starts_with(&root) {
        // The root may have been replaced since it was cached.
        match site.canonical_root(true) {
            Ok(root) if real.starts_with(&root) => {}
            Ok(_) => return Ok(None),
            Err(error) if is_missing_file(&error) => return Ok(None),
            Err(error) => return Err(error),
        }
    }
    let file = match File::open(&real) {
        Ok(file) => file,
        Err(error) if is_missing_file(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Ok(None);
    }
    let stamp = Stamp::of(&metadata);
    let etag = site.cached_etag(&real, &stamp);
    Ok(Some(Resource::Disk {
        file,
        path: real,
        stamp,
        etag,
    }))
}

#[allow(clippy::too_many_arguments)]
fn respond_disk(
    site: &DiskSite,
    request: &HttpRequest<Body>,
    relative: &str,
    mut file: File,
    path: PathBuf,
    stamp: Stamp,
    etag: Option<HeaderValue>,
) -> io::Result<HttpResponse<Body>> {
    let len = stamp.len;
    let content_type = HeaderValue::from_static(content_type(relative));
    let cache_control = HeaderValue::from_static(cache_control(relative));
    // Files over `SMALL_FILE` are streamed, which layers can't encode, so
    // their `HEAD` body is never worth building.
    let head = strip_head_body(request, &content_type)
        || (request.method() == http::Method::HEAD && len > SMALL_FILE);

    // With no cached `ETag`, a small file is read once, hashed, and served
    // from the same buffer.
    let (etag, buffered) = match etag {
        Some(etag) => (etag, None),
        None if len <= HASH_IN_MEMORY => {
            let bytes = read_exact_len(&mut file, len)?;
            let etag = header_etag(&crate::conditional::etag(&bytes));
            site.store_etag(path, stamp, &etag);
            (etag, Some(bytes))
        }
        None => {
            let (tag, hashed) = etag_reader(&mut file)?;
            if hashed != len {
                return Err(io::Error::other(
                    "the static file changed while it was read",
                ));
            }
            file.seek(SeekFrom::Start(0))?;
            let etag = header_etag(&tag);
            site.store_etag(path, stamp, &etag);
            (etag, None)
        }
    };

    if etag_matches_headers(request.headers(), &etag) {
        return Ok(not_modified(content_type, etag, cache_control));
    }

    // Files over `SMALL_FILE` are always streamed, even when they were just
    // buffered for hashing, so layers such as compression treat a file the
    // same whether or not its `ETag` was cached.
    let body = if head || len == 0 {
        Body::empty()
    } else if len <= SMALL_FILE {
        match buffered {
            Some(bytes) => Body::from(bytes),
            None => Body::from(read_exact_len(&mut file, len)?),
        }
    } else {
        if buffered.is_some() {
            file.seek(SeekFrom::Start(0))?;
        }
        Body::from_stream(FileChunks {
            file,
            remaining: len,
            buffer: BytesMut::new(),
        })
        .with_length(len)
    };
    Ok(ok(request, body, len, content_type, cache_control, etag))
}

/// The entries for plain embedded `files`, with room for `extra` more.
fn embedded_entries(
    files: &'static [EmbeddedFile],
    extra: usize,
) -> HashMap<&'static str, EmbeddedEntry> {
    let mut entries = HashMap::with_capacity(files.len() + extra);
    for file in files {
        entries
            .entry(file.path.trim_start_matches('/'))
            .or_insert_with_key(|path| EmbeddedEntry {
                body: EmbeddedBody::Plain(file.bytes),
                etag: header_etag(&etag(file.bytes)),
                content_type: HeaderValue::from_static(content_type(path)),
                cache_control: HeaderValue::from_static(cache_control(path)),
            });
    }
    entries
}

fn respond_embedded(request: &HttpRequest<Body>, entry: &EmbeddedEntry) -> HttpResponse<Body> {
    let content_type = entry.content_type.clone();
    let cache_control = entry.cache_control.clone();
    match &entry.body {
        EmbeddedBody::Plain(bytes) => {
            let etag = entry.etag.clone();
            if etag_matches_headers(request.headers(), &etag) {
                return not_modified(content_type, etag, cache_control);
            }
            let body = if strip_head_body(request, &content_type) {
                Body::empty()
            } else {
                Body::from(*bytes)
            };
            ok(
                request,
                body,
                bytes.len() as u64,
                content_type,
                cache_control,
                etag,
            )
        }
        #[cfg(feature = "brotli")]
        EmbeddedBody::Brotli {
            file,
            len,
            etag: brotli_etag,
        } if accepts_brotli(request.headers()) => {
            let etag = brotli_etag.clone();
            let mut response = if etag_matches_headers(request.headers(), &etag) {
                // Unlike `not_modified`, no `NotModifiedContentType`: the
                // `200` this revalidates is already encoded, so a compression
                // layer leaves its `ETag` alone, and must do the same here.
                let mut response = empty(StatusCode::NOT_MODIFIED);
                let headers = response.headers_mut();
                *headers = HeaderMap::with_capacity(3);
                headers.insert(ETAG, etag);
                headers.insert(CACHE_CONTROL, cache_control);
                response
            } else {
                let bytes = file.brotli();
                // No layer transforms a body that already has a
                // `Content-Encoding`, so `HEAD` never needs it.
                let body = if request.method() == http::Method::HEAD {
                    Body::empty()
                } else {
                    Body::from(bytes)
                };
                let mut response = ok(
                    request,
                    body,
                    bytes.len() as u64,
                    content_type,
                    cache_control,
                    etag,
                );
                response.headers_mut().insert(
                    http::header::CONTENT_ENCODING,
                    HeaderValue::from_static("br"),
                );
                response
            };
            response.headers_mut().insert(
                http::header::VARY,
                HeaderValue::from_static("accept-encoding"),
            );
            response
        }
        #[cfg(feature = "brotli")]
        EmbeddedBody::Brotli { file, len, .. } => {
            let etag = entry.etag.clone();
            let mut response = if etag_matches_headers(request.headers(), &etag) {
                not_modified(content_type, etag, cache_control)
            } else {
                let body = if strip_head_body(request, &content_type) {
                    Body::empty()
                } else {
                    match file.decompressed_with_len(*len) {
                        Some(bytes) => Body::from(bytes),
                        None => return empty(StatusCode::INTERNAL_SERVER_ERROR),
                    }
                };
                ok(request, body, *len, content_type, cache_control, etag)
            };
            response.headers_mut().insert(
                http::header::VARY,
                HeaderValue::from_static("accept-encoding"),
            );
            response
        }
    }
}

fn header_etag(etag: &str) -> HeaderValue {
    HeaderValue::from_str(etag).unwrap_or(HeaderValue::from_static(""))
}

/// Reads exactly `len` bytes, the file's size when it was opened.
fn read_exact_len(file: &mut File, len: u64) -> io::Result<Bytes> {
    let len = usize::try_from(len).map_err(|_| io::Error::other("the file is too large"))?;
    let mut bytes = vec![0; len];
    file.read_exact(&mut bytes)?;
    Ok(Bytes::from(bytes))
}

/// Builds a `200` for a file of `len` bytes.
///
/// A `HEAD` response gets `Content-Length`, as its body is empty or
/// discarded by the router, so its headers match `GET` and layers can tell
/// an empty file from a body skipped for `HEAD`. `GET` leaves it to the
/// server, which takes it from the body, so a layer that rewrites the body
/// doesn't send a stale length.
fn ok(
    request: &HttpRequest<Body>,
    body: Body,
    len: u64,
    content_type: HeaderValue,
    cache_control: HeaderValue,
    etag: HeaderValue,
) -> HttpResponse<Body> {
    let mut response = HttpResponse::new(body);
    let headers = response.headers_mut();
    *headers = HeaderMap::with_capacity(6);
    headers.insert(CONTENT_TYPE, content_type);
    if request.method() == http::Method::HEAD {
        headers.insert(CONTENT_LENGTH, HeaderValue::from(len));
    }
    headers.insert(CACHE_CONTROL, cache_control);
    headers.insert(ETAG, etag);
    response
}

/// Whether a `HEAD` response can skip its body.
///
/// The router discards it anyway, so it's only built when a router layer
/// reads `HEAD` bodies of this `Content-Type`, such as response compression.
fn strip_head_body(request: &HttpRequest<Body>, content_type: &HeaderValue) -> bool {
    request.method() == http::Method::HEAD
        && !request
            .extensions()
            .get::<ruse::HeadBodyRequested>()
            .is_some_and(|marker| {
                content_type
                    .to_str()
                    .is_ok_and(|content_type| marker.wants(content_type))
            })
}

fn not_modified(
    content_type: HeaderValue,
    etag: HeaderValue,
    cache_control: HeaderValue,
) -> HttpResponse<Body> {
    let mut response = empty(StatusCode::NOT_MODIFIED);
    // RFC 9110 discourages representation metadata on a `304`, so the type
    // travels as an extension for layers rather than as a header.
    response
        .extensions_mut()
        .insert(ruse::NotModifiedContentType(content_type));
    let headers = response.headers_mut();
    *headers = HeaderMap::with_capacity(3);
    headers.insert(ETAG, etag);
    headers.insert(CACHE_CONTROL, cache_control);
    response
}

fn empty(status: StatusCode) -> HttpResponse<Body> {
    let mut response = HttpResponse::new(Body::empty());
    *response.status_mut() = status;
    response
}

/// A disk file streamed in bounded chunks instead of read into memory at once.
///
/// One buffer is reused: once the server has written a chunk and dropped it,
/// the next `reserve` reclaims the same allocation.
struct FileChunks {
    file: File,
    remaining: u64,
    buffer: BytesMut,
}

impl Stream for FileChunks {
    type Item = io::Result<Bytes>;

    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.remaining == 0 {
            return Poll::Ready(None);
        }
        let want = usize::try_from(this.remaining)
            .unwrap_or(usize::MAX)
            .min(CHUNK);
        this.buffer.reserve(want);
        this.buffer.resize(want, 0);
        loop {
            match this.file.read(&mut this.buffer[..]) {
                Ok(0) => {
                    this.remaining = 0;
                    return Poll::Ready(Some(Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "the static file ended before its declared length",
                    ))));
                }
                Ok(read) => {
                    this.remaining -= read as u64;
                    this.buffer.truncate(read);
                    return Poll::Ready(Some(Ok(this.buffer.split().freeze())));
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
    } else if extension(relative).is_some_and(|extension| {
        extension.eq_ignore_ascii_case("html") || extension.eq_ignore_ascii_case("htm")
    }) {
        HTML_CACHE
    } else {
        PUBLIC_CACHE
    }
}

fn extension(relative: &str) -> Option<&str> {
    relative
        .rsplit('/')
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .map(|(_, extension)| extension)
}

fn content_type(relative: &str) -> &'static str {
    let Some(extension) = extension(relative) else {
        return "application/octet-stream";
    };
    // Lowercase into a stack buffer: every known extension is short.
    let mut buffer = [0u8; 12];
    let Some(lower) = buffer.get_mut(..extension.len()) else {
        return "application/octet-stream";
    };
    lower.copy_from_slice(extension.as_bytes());
    lower.make_ascii_lowercase();
    match &*lower {
        b"html" | b"htm" => "text/html; charset=utf-8",
        b"css" => "text/css; charset=utf-8",
        b"js" | b"mjs" => "text/javascript; charset=utf-8",
        b"json" | b"map" => "application/json; charset=utf-8",
        b"txt" => "text/plain; charset=utf-8",
        b"xml" => "application/xml; charset=utf-8",
        b"svg" => "image/svg+xml; charset=utf-8",
        b"ico" => "image/x-icon",
        b"png" => "image/png",
        b"jpg" | b"jpeg" => "image/jpeg",
        b"gif" => "image/gif",
        b"webp" => "image/webp",
        b"avif" => "image/avif",
        b"woff" => "font/woff",
        b"woff2" => "font/woff2",
        b"ttf" => "font/ttf",
        b"otf" => "font/otf",
        b"wasm" => "application/wasm",
        b"pdf" => "application/pdf",
        b"webmanifest" => "application/manifest+json; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// Decodes a request path into the site-relative path (no leading or
/// trailing `/`, no empty segments) and whether it ended in `/`. `None`
/// rejects the path.
///
/// A path that is already clean is borrowed, so the common case allocates
/// nothing.
fn decode_path(path: &str) -> Option<(Cow<'_, str>, bool)> {
    if !path.starts_with('/') {
        return None;
    }
    match percent_decode(path)? {
        Cow::Borrowed(decoded) => normalize(decoded),
        Cow::Owned(decoded) => normalize(&decoded)
            .map(|(relative, trailing)| (Cow::Owned(relative.into_owned()), trailing)),
    }
}

fn normalize(decoded: &str) -> Option<(Cow<'_, str>, bool)> {
    if decoded.contains(['\0', '\\']) {
        return None;
    }
    let trailing_slash = decoded.ends_with('/');
    let trimmed = decoded.trim_matches('/');
    let mut clean = true;
    if !trimmed.is_empty() {
        for segment in trimmed.split('/') {
            if segment.is_empty() {
                clean = false;
            } else if !is_normal_segment(segment) {
                return None;
            }
        }
    }
    let relative = if clean {
        Cow::Borrowed(trimmed)
    } else {
        let mut joined = String::with_capacity(trimmed.len());
        for segment in trimmed.split('/').filter(|segment| !segment.is_empty()) {
            if !joined.is_empty() {
                joined.push('/');
            }
            joined.push_str(segment);
        }
        Cow::Owned(joined)
    };
    Some((relative, trailing_slash))
}

fn percent_decode(value: &str) -> Option<Cow<'_, str>> {
    if !value.contains('%') {
        return Some(Cow::Borrowed(value));
    }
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
    String::from_utf8(out).ok().map(Cow::Owned)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
