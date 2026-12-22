//! The [Scalar](https://scalar.com) API reference UI for Ruse.
//!
//! This module is available only when `scalar-bundled` or `scalar-cdn` is
//! enabled. [`docs`] builds a [`Router`] that serves the UI; merge it into your
//! router after adding the `OpenAPI` document endpoint:
//!
//! ```
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() {
//! # use ruse::{Endpoint, Responses, Router, Input};
//! # let router = Router::new()
//! #     .with(Endpoint::<Input>::get("health", "/health").handle(|_req| async { Ok(Responses::empty()) }));
//! let spec = ruse_openapi::generate(&router, ruse_openapi::Info::new("Basic", "0.1.0")).unwrap();
//! let router = router
//!     .with(ruse_openapi::json_endpoint("/openapi.json", spec))
//!     .merge(ruse_openapi::scalar::docs("/docs", "/openapi.json"));
//!
//! let request = http::Request::get("/docs").body(ruse::Body::empty()).unwrap();
//! let response = router.handle(request).await;
//! assert_eq!(response.status(), http::StatusCode::OK);
//! assert_eq!(response.headers()["content-type"], "text/html; charset=utf-8");
//! # }
//! ```
//!
//! # Bundled or CDN
//!
//! `scalar-bundled` compiles the pinned Scalar browser bundle into the binary
//! and serves it from the same origin, so the UI works without network access
//! and without a CDN.
//!
//! `scalar-cdn` loads the bundle from jsDelivr instead, and the bundle is not
//! compiled into the binary at all:
//!
//! ```toml
//! [dependencies]
//! ruse-openapi = { version = "0.2", features = ["scalar-cdn"] }
//! ```
//!
//! The CDN URL is pinned to an exact version and carries a SHA-384 subresource
//! integrity hash, so a changed bundle is rejected by the browser.
//!
//! When both features are enabled, `scalar-cdn` takes precedence. Bundled
//! assets are served with an immutable cache header and a versioned URL, while
//! the page itself is revalidated every time.
//!
//! The bundled script is compiled in Brotli-compressed, which keeps it to
//! about a quarter of its size. Browsers that accept `br` are sent those
//! bytes as they are; other clients get the script decompressed in memory,
//! once per process, on their first request.
#![forbid(unsafe_code)]

use ruse::Router;
use serde_json::{Map, Value};

use crate::ui::{self, Asset};

mod generated;

/// The content type of the bundled Scalar script.
#[cfg(all(feature = "scalar-bundled", not(feature = "scalar-cdn")))]
const JAVASCRIPT_CONTENT_TYPE: &str = "application/javascript; charset=utf-8";

/// The pinned Scalar browser bundle, Brotli-compressed.
#[cfg(all(feature = "scalar-bundled", not(feature = "scalar-cdn")))]
static STANDALONE: ruse_static::precompressed::Precompressed =
    ruse_static::precompressed::Precompressed::new(include_bytes!(
        "../../assets/scalar/standalone.js.br"
    ));

/// Serves the Scalar API reference at `path`, reading the document from
/// `spec_url`.
///
/// Add the `OpenAPI` document endpoint first, then merge this router:
///
/// ```
/// # use ruse::{Endpoint, Responses, Router, Input};
/// # let router = Router::new()
/// #     .with(Endpoint::<Input>::get("health", "/health").handle(|_req| async { Ok(Responses::empty()) }));
/// let spec = ruse_openapi::generate(&router, ruse_openapi::Info::new("Health", "1.0.0")).unwrap();
/// let router = router
///     .with(ruse_openapi::json_endpoint("/openapi.json", spec))
///     .merge(ruse_openapi::scalar::docs("/docs", "/openapi.json"));
/// router.validate().unwrap();
/// ```
///
/// It is the short form of [`Docs::new`] followed by [`Docs::router`].
/// `path` is the page's route and must start with `/`. In bundled mode the
/// script is served from `${path}/scalar.js` and is kept out of the `OpenAPI`
/// document.
///
/// # Panics
///
/// Panics if `path` does not start with `/` or contains a path parameter.
#[must_use]
pub fn docs(path: &'static str, spec_url: impl Into<String>) -> Router {
    Docs::new(path, spec_url).router()
}

/// A configurable Scalar API reference.
///
/// [`docs`] is the short form; use this builder to change the page title,
/// theme or Scalar's own configuration:
///
/// ```
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = ruse_openapi::scalar::Docs::new("/docs", "/openapi.json")
///     .title("Basic API")
///     .theme("purple")
///     .configuration(serde_json::json!({
///         "showDeveloperTools": "always",
///     }))
///     .router();
///
/// let request = http::Request::get("/docs").body(ruse::Body::empty()).unwrap();
/// let html = router.handle(request).await.into_body().collect().await.unwrap();
/// let html = std::str::from_utf8(&html).unwrap();
/// assert!(html.contains("<title>Basic API</title>"));
/// assert!(html.contains(r#""showDeveloperTools":"always""#));
/// # }
/// ```
#[derive(Clone, Debug)]
pub struct Docs {
    path: &'static str,
    spec_url: String,
    title: String,
    theme: Option<String>,
    configuration: Option<Value>,
}

impl Docs {
    /// Creates a Scalar page for `spec_url`, served at `path`.
    ///
    /// `spec_url` is the URL the browser fetches the document from, usually
    /// the path given to [`json_endpoint`](crate::json_endpoint). It may be
    /// relative or point at another origin.
    ///
    /// # Panics
    ///
    /// Panics if `path` contains a path parameter such as `/docs/:version`.
    /// The UI's routes take no path input, so mounting them below a
    /// parametrised path would build a route whose `:name` cannot be decoded.
    pub fn new(path: &'static str, spec_url: impl Into<String>) -> Self {
        assert!(
            !path.split('/').any(|segment| segment.starts_with(':')),
            "the Scalar docs path must not contain path parameters (`:name`): {path}"
        );
        Self {
            path,
            spec_url: spec_url.into(),
            title: String::from("API Reference"),
            theme: None,
            configuration: None,
        }
    }

    /// Sets the HTML page title. Defaults to `"API Reference"`.
    ///
    /// The title is HTML-escaped.
    #[must_use]
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    /// Sets the Scalar theme, for example `"purple"` or `"moon"`.
    ///
    /// The theme is passed through to Scalar as-is.
    #[must_use]
    pub fn theme(mut self, theme: impl Into<String>) -> Self {
        self.theme = Some(theme.into());
        self
    }

    /// Merges a Scalar configuration object into the page.
    ///
    /// The object is embedded as JSON alongside the generated `url`,
    /// `theme` and `showDeveloperTools` defaults. Keys here take precedence,
    /// so a custom configuration can override any of them:
    ///
    /// ```
    /// let router = ruse_openapi::scalar::Docs::new("/docs", "/openapi.json")
    ///     .configuration(serde_json::json!({
    ///         "showDeveloperTools": "always",
    ///         "defaultOpenAllTags": true,
    ///     }))
    ///     .router();
    /// # let _ = router;
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if `configuration` is not a JSON object.
    #[must_use]
    pub fn configuration(mut self, configuration: Value) -> Self {
        assert!(
            configuration.is_object(),
            "the Scalar configuration must be a JSON object"
        );
        self.configuration = Some(configuration);
        self
    }

    /// Builds the router that serves the page and, in bundled mode, the script.
    ///
    /// Merge it into the application router with
    /// [`Router::merge`](ruse::Router::merge). The page is served at the docs
    /// path, with a trailing slash trimmed, and answers `If-None-Match` with
    /// `304 Not Modified`. Every route is marked
    /// [`OpenAPI::Exclude`](crate::OpenAPI::Exclude), and its operation ids
    /// are namespaced by the docs path, so several docs routers can be
    /// merged into one router.
    ///
    /// # Panics
    ///
    /// Panics if the docs path does not start with `/`.
    #[must_use]
    pub fn router(self) -> Router {
        assert!(
            self.path.starts_with('/'),
            "the Scalar docs path must start with `/`"
        );
        let path = ui::normalize_path(self.path);
        let html = self.html(&script_tag(path));
        // The operation ids are namespaced by the docs path, so several docs
        // routers can share a document. The endpoints' paths are relative to
        // the docs root and mounted below.
        let docs = Router::new().with(ui::page_endpoint(
            path,
            "ruseScalarDocs",
            "/",
            ui::HTML_CONTENT_TYPE,
            ui::PAGE_CACHE,
            html,
        ));

        #[cfg(all(feature = "scalar-bundled", not(feature = "scalar-cdn")))]
        let docs = docs.with(ui::asset_endpoint(
            path,
            "ruseScalarBundle",
            "/scalar.js",
            JAVASCRIPT_CONTENT_TYPE,
            ui::IMMUTABLE_CACHE,
            &STANDALONE,
        ));

        ui::mount(path, docs)
    }

    /// Builds the page's HTML, with the document configuration serialized as
    /// JSON so quotes and line breaks cannot escape the script.
    fn html(&self, script: &str) -> Asset {
        let mut configuration = Map::new();
        configuration.insert("url".into(), Value::String(self.spec_url.clone()));
        configuration.insert(
            "showDeveloperTools".into(),
            Value::String(String::from("never")),
        );
        if let Some(theme) = &self.theme {
            configuration.insert("theme".into(), Value::String(theme.clone()));
        }
        if let Some(Value::Object(custom)) = &self.configuration {
            for (key, value) in custom {
                configuration.insert(key.clone(), value.clone());
            }
        }
        let configuration = ui::script_json(&Value::Object(configuration));
        let title = ui::escape_html(&self.title);

        Asset(ruse::bytes::Bytes::from(format!(
            "<!doctype html>\n\
             <html lang=\"en\">\n\
             <head>\n\
             <meta charset=\"utf-8\">\n\
             <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
             <title>{title}</title>\n\
             </head>\n\
             <body>\n\
             <div id=\"app\"></div>\n\
             {script}\n\
             <script>Scalar.createApiReference('#app', {configuration});</script>\n\
             </body>\n\
             </html>\n"
        )))
    }
}

#[cfg(all(feature = "scalar-bundled", not(feature = "scalar-cdn")))]
fn script_tag(docs_path: &str) -> String {
    format!(
        "<script src=\"{}?v={}\"></script>",
        ui::escape_html(&ui::asset_path(docs_path, "scalar.js")),
        generated::SCALAR_VERSION
    )
}

#[cfg(feature = "scalar-cdn")]
fn script_tag(_docs_path: &str) -> String {
    format!(
        "<script src=\"{}\" integrity=\"{}\" crossorigin=\"anonymous\"></script>",
        ui::escape_html(generated::CDN_URL),
        ui::escape_html(generated::CDN_INTEGRITY)
    )
}

#[cfg(test)]
mod tests {
    #[cfg(all(feature = "scalar-bundled", not(feature = "scalar-cdn")))]
    mod bundled {
        use base64::Engine;
        use sha2::{Digest, Sha384};

        use super::super::{STANDALONE, generated};

        #[test]
        fn the_bundled_script_matches_the_cdn_integrity_hash() {
            let expected = generated::CDN_INTEGRITY
                .strip_prefix("sha384-")
                .expect("the integrity hash is SHA-384");
            let actual = base64::engine::general_purpose::STANDARD
                .encode(Sha384::digest(STANDALONE.decompressed().unwrap()));
            assert_eq!(actual, expected);
        }
    }

    #[cfg(feature = "scalar-cdn")]
    mod cdn {
        use http::StatusCode;

        use super::super::{docs, generated};

        #[tokio::test]
        async fn serves_the_page_with_the_cdn_script() {
            let router = docs("/docs", "/openapi.json");

            let request = http::Request::builder()
                .uri("/docs")
                .body(ruse::Body::empty())
                .unwrap();
            let response = router.handle(request).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers().get("cache-control").unwrap(), "no-cache");
            let html = response.into_body().collect().await.unwrap();
            let html = std::str::from_utf8(&html).unwrap();
            assert!(html.contains(generated::CDN_URL));
            assert!(html.contains(generated::CDN_INTEGRITY));
            assert!(html.contains(r#"crossorigin="anonymous""#));
            assert!(html.contains(r#""showDeveloperTools":"never""#));

            let request = http::Request::builder()
                .uri("/docs/scalar.js")
                .body(ruse::Body::empty())
                .unwrap();
            assert_eq!(router.handle(request).await.status(), StatusCode::NOT_FOUND);
        }
    }
}
