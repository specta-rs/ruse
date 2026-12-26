//! Static asset serving for Ruse.
//!
//! [`StaticAssets`] serves a built frontend (a single-page app, a
//! documentation site, a folder of images) as the fallback of a
//! [`ruse::Router`], so it answers every path no endpoint matches. Files come
//! either from disk, read on each request, or from bytes embedded in the
//! binary at compile time. Either way the site:
//!
//! - answers `GET` and `HEAD` (with no body), and `405 Method Not Allowed`
//!   with `Allow: GET, HEAD` for other methods on a servable path;
//! - resolves `/` and `/dir/` (and `/dir` when no file of that name exists)
//!   to `index.html`;
//! - sets `Content-Type` from the file extension;
//! - sends a strong `ETag` (a SHA-256 of the bytes, see [`etag`]) and answers
//!   a matching `If-None-Match` with `304 Not Modified`;
//! - sets `Cache-Control` by file: `public, max-age=31536000, immutable` for
//!   anything under `assets/` (hashed build output), `no-cache` for `.html`
//!   and `.htm`, and `public, max-age=3600` for everything else;
//! - serves `index.html` for unknown paths so a client-side router can
//!   handle them, except under `/api`, `/.well-known` and any prefix added
//!   with [`StaticAssets::exclude_prefix`];
//! - rejects traversal attempts with `403 Forbidden`. See
//!   [`StaticAssets::serve`] for the exact path rules.
//!
//! # Examples
//!
//! Serve a frontend next to an API. Endpoints always win; the site only sees
//! paths nothing else matched:
//!
//! ```
//! use http::{Request, StatusCode};
//! use ruse::{Body, Router};
//! use ruse_static::{EmbeddedFile, StaticAssets};
//!
//! static FILES: &[EmbeddedFile] = &[
//!     EmbeddedFile { path: "index.html", bytes: b"<html>app</html>" },
//!     EmbeddedFile { path: "assets/app-1a2b.js", bytes: b"console.log(1)" },
//! ];
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() {
//! let router = StaticAssets::embedded(FILES).attach(Router::new());
//!
//! let get = |path: &str| Request::get(path).body(Body::empty()).unwrap();
//!
//! let response = router.handle(get("/assets/app-1a2b.js")).await;
//! assert_eq!(response.status(), StatusCode::OK);
//! assert_eq!(response.headers()["content-type"], "text/javascript; charset=utf-8");
//! assert_eq!(response.headers()["cache-control"], "public, max-age=31536000, immutable");
//!
//! // An unknown route gets the single-page app's `index.html`...
//! let response = router.handle(get("/settings/profile")).await;
//! assert_eq!(response.status(), StatusCode::OK);
//! assert_eq!(&response.into_body().collect().await.unwrap()[..], b"<html>app</html>");
//!
//! // ...but `/api` keeps its own `404`.
//! let response = router.handle(get("/api/missing")).await;
//! assert_eq!(response.status(), StatusCode::NOT_FOUND);
//! # }
//! ```
//!
//! # Bundles
//!
//! Most applications don't build [`StaticAssets`] by hand. The
//! [`ruse-static-build`](https://docs.rs/ruse-static-build) build-script
//! helper declares named bundles, and [`bundled!`] loads one: from disk in
//! debug builds, so the frontend can be rebuilt while the server runs, and
//! embedded in release builds, so the binary is self-contained. See
//! [`bundled!`] for the full setup.
//!
//! # Feature flags
//!
//! - `brotli` (off by default): embedded files can be stored
//!   Brotli-compressed, which keeps the binary small. Clients that accept
//!   `br` get the compressed bytes as they are; everyone else gets them
//!   decompressed in memory, once. This adds the `brotli-decompressor`
//!   dependency, and enables `StaticAssets::embedded_with_brotli`,
//!   `BrotliFile` and the `precompressed` module. Enable `ruse-static-build`'s
//!   `brotli` feature too, so release bundles are compressed at build time.
//!
//! # Conditional requests
//!
//! The [`conditional`] module holds the `ETag` helpers the site uses. They are
//! public so typed endpoints serving a fixed representation can do the same
//! revalidation; [`ruse-openapi`](https://docs.rs/ruse-openapi) uses them for
//! its documentation endpoints.
#![forbid(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![doc(
    html_logo_url = "https://github.com/specta-rs/ruse/raw/main/assets/logo-light.svg",
    html_favicon_url = "https://github.com/specta-rs/ruse/raw/main/assets/logo-light.svg"
)]

pub mod conditional;
#[cfg(feature = "brotli")]
#[cfg_attr(docsrs, doc(cfg(feature = "brotli")))]
pub mod precompressed;
mod static_assets;

pub use conditional::{ConditionalHeaders, EntityHeaders, etag};
#[cfg(feature = "brotli")]
#[cfg_attr(docsrs, doc(cfg(feature = "brotli")))]
pub use precompressed::BrotliFile;
pub use static_assets::{EmbeddedFile, StaticAssets};

/// Loads the [`StaticAssets`] for a bundle declared by `ruse-static-build`.
///
/// `bundled!(name)` includes the code that
/// [`ruse_static_build::bundle`](https://docs.rs/ruse-static-build/latest/ruse_static_build/fn.bundle.html)
/// generated for `name` in this package's build script, and evaluates to a
/// [`StaticAssets`]. What that code does depends on the build profile:
///
/// - **Debug** (`PROFILE=debug`): [`StaticAssets::disk`] with the bundle's
///   absolute directory. Files are read on every request, so rebuilding the
///   frontend needs no server restart. The directory need not exist at
///   compile time, and changing it does not trigger a Rust rebuild.
/// - **Release**: [`StaticAssets::embedded`] with every file below the
///   directory, included with [`include_bytes!`]. The directory must exist
///   when the binary is built, and Cargo rebuilds when any file in it changes.
///   With the `brotli` feature of both crates, each file is compressed with
///   Brotli at build time and embedded compressed (through
///   `StaticAssets::embedded_with_brotli`) when that saves at least a tenth
///   of its size; already-compressed types such as images and fonts are
///   embedded as they are.
///
/// Each bundle is generated into its own file, so a bundle declared in
/// `build.rs` but never loaded with `bundled!` adds nothing to the binary.
/// The result is an ordinary [`StaticAssets`], so the builder methods
/// ([`exclude_prefix`](StaticAssets::exclude_prefix),
/// [`spa_index`](StaticAssets::spa_index), ...) and
/// [`attach`](StaticAssets::attach)/[`into_router`](StaticAssets::into_router)
/// apply as usual.
///
/// # Examples
///
/// `Cargo.toml`:
///
/// ```toml
/// [dependencies]
/// ruse = "0.2"
/// ruse-static = "0.2"
///
/// [build-dependencies]
/// ruse-static-build = "0.2"
/// ```
///
/// `build.rs`, with the frontend built into `web/dist` (relative to the
/// package's `Cargo.toml`):
///
/// ```no_run
/// # #![allow(clippy::needless_doctest_main)]
/// fn main() {
///     if let Err(error) = ruse_static_build::bundle!(web, "web/dist") {
///         panic!("could not bundle the web UI: {error}");
///     }
/// }
/// ```
///
/// `src/main.rs`:
///
/// ```
/// use ruse::Router;
///
/// # // Doctests have no build script, so `OUT_DIR` is unset; this is
/// # // only type-checked as far as parsing.
/// # #[cfg(any())]
/// fn router() -> Router {
///     ruse_static::bundled!(web)
///         .exclude_prefix("/oauth")
///         .attach(Router::new())
/// }
/// ```
///
/// In a release build without the `brotli` feature that expands to the
/// equivalent of:
///
/// ```
/// # use ruse::Router;
/// # use ruse_static::{EmbeddedFile, StaticAssets};
/// fn router() -> Router {
///     StaticAssets::embedded(&[
///         EmbeddedFile { path: "index.html", bytes: b"<html></html>" /* include_bytes!(".../web/dist/index.html") */ },
///         // ...one entry per file below `web/dist`
///     ])
///     .exclude_prefix("/oauth")
///     .attach(Router::new())
/// }
/// # router();
/// ```
///
/// # Compile errors
///
/// `bundled!` reads `OUT_DIR`, so it only compiles in a package with a build
/// script, and only for a name that script bundled. Using it without a
/// `build.rs`, or with a name `build.rs` never passed to
/// `ruse_static_build::bundle!`, fails with "environment variable `OUT_DIR`
/// not defined" or "couldn't read `.../ruse-static-<name>.rs`". Add the
/// matching `bundle!` call to `build.rs`.
#[macro_export]
macro_rules! bundled {
    ($name:ident $(,)?) => {
        include!(concat!(
            env!("OUT_DIR"),
            "/ruse-static-",
            stringify!($name),
            ".rs"
        ))
    };
}

/// Builds the embedded site for a Brotli bundle generated by
/// `ruse-static-build`. Not public API.
#[cfg(feature = "brotli")]
#[doc(hidden)]
#[macro_export]
macro_rules! __embedded_with_brotli {
    ($files:expr, $brotli:expr $(,)?) => {
        $crate::StaticAssets::embedded_with_brotli($files, $brotli)
    };
}

/// Reports a Brotli bundle generated by `ruse-static-build` without the
/// `brotli` feature of `ruse-static`. Not public API.
#[cfg(not(feature = "brotli"))]
#[doc(hidden)]
#[macro_export]
macro_rules! __embedded_with_brotli {
    ($($tokens:tt)*) => {
        ::core::compile_error!(
            "this bundle was compressed by ruse-static-build's `brotli` feature; enable the `brotli` feature of ruse-static too"
        )
    };
}
