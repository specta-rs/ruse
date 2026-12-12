//! The [Scalar](https://scalar.com) API reference UI for Ruse.
//!
//! This module is available only when `scalar-bundled` or `scalar-cdn` is
//! enabled. [`docs`] builds a [`Router`] that serves the UI; merge it into your
//! router after adding the `OpenAPI` document endpoint:
//!
//! ```no_run
//! # use ruse::Router;
//! # fn run(router: Router) {
//! let spec = ruse_openapi::generate(&router, ruse_openapi::Info::new("Basic", "0.1.0")).unwrap();
//! let router = router
//!     .with(ruse_openapi::json_endpoint("/openapi.json", spec))
//!     .merge(ruse_openapi::scalar::docs("/docs", "/openapi.json"));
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
//! ruse-openapi = { version = "0.1.0", features = ["scalar-cdn"] }
//! ```
//!
//! The CDN URL is pinned to an exact version and carries a SHA-384 subresource
//! integrity hash, so a changed bundle is rejected by the browser.
//!
//! When both features are enabled, `scalar-cdn` takes precedence. Bundled
//! assets are served with an immutable cache header and a versioned URL, while
//! the page itself is revalidated every time.
#![forbid(unsafe_code)]

use ruse::{Group, Router};
use serde_json::{Map, Value};

use crate::ui::{self, Asset};

mod generated;

/// The content type of the bundled Scalar script.
#[cfg(all(feature = "scalar-bundled", not(feature = "scalar-cdn")))]
const JAVASCRIPT_CONTENT_TYPE: &str = "application/javascript; charset=utf-8";

/// The pinned Scalar browser bundle.
#[cfg(all(feature = "scalar-bundled", not(feature = "scalar-cdn")))]
const STANDALONE: &str = include_str!("../../assets/scalar/standalone.js");

/// Serves the Scalar API reference at `path`, reading the document from
/// `spec_url`.
///
/// Add the `OpenAPI` document endpoint first, then merge this router:
///
/// ```no_run
/// # use ruse::Router;
/// # fn run(router: Router, spec: ruse_openapi::Spec) {
/// let router = router
///     .with(ruse_openapi::json_endpoint("/openapi.json", spec))
///     .merge(ruse_openapi::scalar::docs("/docs", "/openapi.json"));
/// # }
/// ```
///
/// `path` is the page's route and must start with `/`. In bundled mode the
/// script is served from `${path}/scalar.js` and is kept out of the `OpenAPI`
/// document.
#[must_use]
pub fn docs(path: &'static str, spec_url: impl Into<String>) -> Router {
    Docs::new(path, spec_url).router()
}

/// A configurable Scalar API reference.
///
/// [`docs`] is the short form; use this builder to change the page title,
/// theme or Scalar's own configuration:
///
/// ```no_run
/// # fn run() {
/// let router = ruse_openapi::scalar::Docs::new("/docs", "/openapi.json")
///     .title("Basic API")
///     .theme("purple")
///     .configuration(serde_json::json!({
///         "showDeveloperTools": "always",
///     }))
///     .router();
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
    /// Creates a Scalar UI for `spec_url`, served at `path`.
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

    /// Sets the HTML page title.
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
    /// ```no_run
    /// # fn run() {
    /// let router = ruse_openapi::scalar::Docs::new("/docs", "/openapi.json")
    ///     .configuration(serde_json::json!({
    ///         "showDeveloperTools": "always",
    ///         "defaultOpenAllTags": true,
    ///     }))
    ///     .router();
    /// # }
    /// ```
    ///
    /// The value must be a JSON object.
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
    #[must_use]
    pub fn router(self) -> Router {
        assert!(
            self.path.starts_with('/'),
            "the Scalar docs path must start with `/`"
        );
        let path = ui::normalize_path(self.path);
        let html = self.html(&script_tag(path));
        // The group is named after the docs path, which namespaces the fixed
        // operation ids, so several docs routers can share a document. The
        // endpoints' paths are relative to the docs root and mounted below.
        let docs = Group::new(path).with(ui::asset_endpoint(
            "ruseScalarDocs",
            "/",
            ui::HTML_CONTENT_TYPE,
            ui::PAGE_CACHE,
            html,
        ));

        #[cfg(all(feature = "scalar-bundled", not(feature = "scalar-cdn")))]
        let docs = docs.with(ui::asset_endpoint(
            "ruseScalarBundle",
            "/scalar.js",
            JAVASCRIPT_CONTENT_TYPE,
            ui::IMMUTABLE_CACHE,
            Asset(ruse::bytes::Bytes::from_static(STANDALONE.as_bytes())),
        ));

        ui::mount(path, Router::new().group(docs))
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
                .encode(Sha384::digest(STANDALONE.as_bytes()));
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
