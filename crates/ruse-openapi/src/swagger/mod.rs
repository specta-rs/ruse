//! The [Swagger UI](https://swagger.io/tools/swagger-ui/) for Ruse.
//!
//! This module is available only when `swagger-bundled` or `swagger-cdn` is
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
//!     .merge(ruse_openapi::swagger::docs("/docs", "/openapi.json"));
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
//! `swagger-bundled` compiles the pinned Swagger UI bundle and stylesheet into
//! the binary and serves them from the same origin, so the UI works without
//! network access and without a CDN.
//!
//! `swagger-cdn` loads them from jsDelivr instead, and they are not compiled
//! into the binary at all:
//!
//! ```toml
//! [dependencies]
//! ruse-openapi = { version = "0.2", features = ["swagger-cdn"] }
//! ```
//!
//! The CDN URLs are pinned to an exact version and carry SHA-384 subresource
//! integrity hashes, so a changed asset is rejected by the browser.
//!
//! When both features are enabled, `swagger-cdn` takes precedence. Bundled
//! assets are served with an immutable cache header and a versioned URL, while
//! the page itself is revalidated every time.
//!
//! The bundled assets are compiled in Brotli-compressed, which keeps them to
//! about a fifth of their size. Browsers that accept `br` are sent those
//! bytes as they are; other clients get the assets decompressed in memory,
//! once per process, on their first request.
#![forbid(unsafe_code)]

use ruse::Router;
use serde_json::{Map, Value};

use crate::ui::{self, Asset};

mod generated;

/// The content type of the bundled Swagger UI script.
#[cfg(all(feature = "swagger-bundled", not(feature = "swagger-cdn")))]
const JAVASCRIPT_CONTENT_TYPE: &str = "application/javascript; charset=utf-8";

/// The content type of the bundled Swagger UI stylesheet.
#[cfg(all(feature = "swagger-bundled", not(feature = "swagger-cdn")))]
const CSS_CONTENT_TYPE: &str = "text/css; charset=utf-8";

/// The pinned Swagger UI bundle, Brotli-compressed.
#[cfg(all(feature = "swagger-bundled", not(feature = "swagger-cdn")))]
static BUNDLE: ruse_static::precompressed::Precompressed =
    ruse_static::precompressed::Precompressed::new(include_bytes!(
        "../../assets/swagger/swagger-ui-bundle.js.br"
    ));

/// The pinned Swagger UI stylesheet, Brotli-compressed.
#[cfg(all(feature = "swagger-bundled", not(feature = "swagger-cdn")))]
static CSS: ruse_static::precompressed::Precompressed =
    ruse_static::precompressed::Precompressed::new(include_bytes!(
        "../../assets/swagger/swagger-ui.css.br"
    ));

/// Serves Swagger UI at `path`, reading the document from `spec_url`.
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
///     .merge(ruse_openapi::swagger::docs("/docs", "/openapi.json"));
/// router.validate().unwrap();
/// ```
///
/// It is the short form of [`Docs::new`] followed by [`Docs::router`].
/// `path` is the page's route and must start with `/`. In bundled mode the
/// assets are served from `${path}/swagger-ui.js` and
/// `${path}/swagger-ui.css`, and are kept out of the `OpenAPI` document.
///
/// # Panics
///
/// Panics if `path` does not start with `/` or contains a path parameter.
#[must_use]
pub fn docs(path: &'static str, spec_url: impl Into<String>) -> Router {
    Docs::new(path, spec_url).router()
}

/// A configurable Swagger UI page.
///
/// [`docs`] is the short form; use this builder to change the page title,
/// syntax-highlighting theme or Swagger UI's own configuration:
///
/// ```
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = ruse_openapi::swagger::Docs::new("/docs", "/openapi.json")
///     .title("Basic API")
///     .theme("monokai")
///     .configuration(serde_json::json!({
///         "docExpansion": "none",
///     }))
///     .router();
///
/// let request = http::Request::get("/docs").body(ruse::Body::empty()).unwrap();
/// let html = router.handle(request).await.into_body().collect().await.unwrap();
/// let html = std::str::from_utf8(&html).unwrap();
/// assert!(html.contains("<title>Basic API</title>"));
/// assert!(html.contains(r#""docExpansion":"none""#));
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
    /// Creates a Swagger UI for `spec_url`, served at `path`.
    ///
    /// # Panics
    ///
    /// Panics if `path` contains a path parameter such as `/docs/:version`.
    /// The UI's routes take no path input, so mounting them below a
    /// parametrised path would build a route whose `:name` cannot be decoded.
    pub fn new(path: &'static str, spec_url: impl Into<String>) -> Self {
        assert!(
            !path.split('/').any(|segment| segment.starts_with(':')),
            "the Swagger UI docs path must not contain path parameters (`:name`): {path}"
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

    /// Sets Swagger UI's syntax-highlighting theme, for example
    /// `"monokai"` or `"agate"`.
    ///
    /// Swagger UI does not have Scalar's page themes; this fills its
    /// `syntaxHighlight.theme` option.
    #[must_use]
    pub fn theme(mut self, theme: impl Into<String>) -> Self {
        self.theme = Some(theme.into());
        self
    }

    /// Merges a Swagger UI configuration object into the page.
    ///
    /// The object is passed to `SwaggerUIBundle` alongside the generated
    /// `url` and `dom_id` defaults. Keys here take precedence, so a custom
    /// configuration can override any of them:
    ///
    /// ```
    /// let router = ruse_openapi::swagger::Docs::new("/docs", "/openapi.json")
    ///     .configuration(serde_json::json!({
    ///         "docExpansion": "none",
    ///         "displayOperationId": true,
    ///         "persistAuthorization": true,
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
            "the Swagger UI configuration must be a JSON object"
        );
        self.configuration = Some(configuration);
        self
    }

    /// Builds the router that serves the page and, in bundled mode, the
    /// stylesheet and the script.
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
            "the Swagger UI docs path must start with `/`"
        );
        let path = ui::normalize_path(self.path);
        let html = self.html(&script_tags(path));
        // The operation ids are namespaced by the docs path, so several docs
        // routers can share a document. The endpoints' paths are relative to
        // the docs root and mounted below.
        let docs = Router::new().with(ui::page_endpoint(
            path,
            "ruseSwaggerDocs",
            "/",
            ui::HTML_CONTENT_TYPE,
            ui::PAGE_CACHE,
            html,
        ));

        #[cfg(all(feature = "swagger-bundled", not(feature = "swagger-cdn")))]
        let docs = docs
            .with(ui::asset_endpoint(
                path,
                "ruseSwaggerStyles",
                "/swagger-ui.css",
                CSS_CONTENT_TYPE,
                ui::IMMUTABLE_CACHE,
                &CSS,
            ))
            .with(ui::asset_endpoint(
                path,
                "ruseSwaggerBundle",
                "/swagger-ui.js",
                JAVASCRIPT_CONTENT_TYPE,
                ui::IMMUTABLE_CACHE,
                &BUNDLE,
            ));

        ui::mount(path, docs)
    }

    /// Builds the page's HTML, with the configuration serialized as JSON so
    /// quotes and line breaks cannot escape the inline script.
    fn html(&self, tags: &str) -> Asset {
        let mut configuration = Map::new();
        configuration.insert("url".into(), Value::String(self.spec_url.clone()));
        configuration.insert("dom_id".into(), Value::String(String::from("#swagger-ui")));
        if let Some(theme) = &self.theme {
            configuration.insert(
                "syntaxHighlight".into(),
                serde_json::json!({"theme": theme}),
            );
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
             <div id=\"swagger-ui\"></div>\n\
             {tags}\n\
             <script>window.ui = SwaggerUIBundle({configuration});</script>\n\
             </body>\n\
             </html>\n"
        )))
    }
}

/// The stylesheet and script tags for the page.
#[cfg(all(feature = "swagger-bundled", not(feature = "swagger-cdn")))]
fn script_tags(docs_path: &str) -> String {
    let version = generated::SWAGGER_VERSION;
    let css = ui::escape_html(&ui::asset_path(docs_path, "swagger-ui.css"));
    let bundle = ui::escape_html(&ui::asset_path(docs_path, "swagger-ui.js"));
    format!(
        "<link rel=\"stylesheet\" href=\"{css}?v={version}\">\n\
         <script src=\"{bundle}?v={version}\"></script>"
    )
}

/// The stylesheet and script tags for the page loaded from the CDN.
#[cfg(feature = "swagger-cdn")]
fn script_tags(_docs_path: &str) -> String {
    format!(
        "<link rel=\"stylesheet\" href=\"{}\" integrity=\"{}\" crossorigin=\"anonymous\">\n\
         <script src=\"{}\" integrity=\"{}\" crossorigin=\"anonymous\"></script>",
        ui::escape_html(generated::CDN_CSS_URL),
        ui::escape_html(generated::CDN_CSS_INTEGRITY),
        ui::escape_html(generated::CDN_BUNDLE_URL),
        ui::escape_html(generated::CDN_BUNDLE_INTEGRITY)
    )
}

#[cfg(test)]
mod tests {
    #[cfg(all(feature = "swagger-bundled", not(feature = "swagger-cdn")))]
    mod bundled {
        use base64::Engine;
        use sha2::{Digest, Sha384};

        use super::super::{BUNDLE, CSS, generated};

        #[test]
        fn the_bundled_assets_match_the_cdn_integrity_hashes() {
            for (asset, integrity) in [
                (&BUNDLE, generated::CDN_BUNDLE_INTEGRITY),
                (&CSS, generated::CDN_CSS_INTEGRITY),
            ] {
                let expected = integrity
                    .strip_prefix("sha384-")
                    .expect("the integrity hash is SHA-384");
                let actual = base64::engine::general_purpose::STANDARD
                    .encode(Sha384::digest(asset.decompressed().unwrap()));
                assert_eq!(actual, expected);
            }
        }
    }

    #[cfg(feature = "swagger-cdn")]
    mod cdn {
        use http::StatusCode;

        use super::super::{docs, generated};

        #[tokio::test]
        async fn serves_the_page_with_the_cdn_assets() {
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
            assert!(html.contains(generated::CDN_BUNDLE_URL));
            assert!(html.contains(generated::CDN_BUNDLE_INTEGRITY));
            assert!(html.contains(generated::CDN_CSS_URL));
            assert!(html.contains(generated::CDN_CSS_INTEGRITY));
            assert!(html.contains(r#"crossorigin="anonymous""#));
            assert!(html.contains(r##""dom_id":"#swagger-ui""##));

            for asset in ["/docs/swagger-ui.js", "/docs/swagger-ui.css"] {
                let request = http::Request::builder()
                    .uri(asset)
                    .body(ruse::Body::empty())
                    .unwrap();
                assert_eq!(router.handle(request).await.status(), StatusCode::NOT_FOUND);
            }
        }
    }
}
