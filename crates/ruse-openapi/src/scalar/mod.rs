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

use ruse::{Bytes, Endpoint, ErasedEndpoint, Response, Responses, Router, response};

use crate::OpenAPI;
use serde_json::{Map, Value};
use specta::{Type, Types, datatype::DataType};

mod generated;

/// The content type of the generated HTML page.
const HTML_CONTENT_TYPE: &str = "text/html; charset=utf-8";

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
    pub fn new(path: &'static str, spec_url: impl Into<String>) -> Self {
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
        let path = normalize_path(self.path);
        let docs_id = leak(format!("ruseScalarDocs{path}"));
        let html = self.html(&script_tag(path));
        let router = Router::new().with(html_endpoint(docs_id, path, html));

        #[cfg(all(feature = "scalar-bundled", not(feature = "scalar-cdn")))]
        {
            let asset_path = leak(asset_path(path));
            let asset_id = leak(format!("ruseScalarBundle{path}"));
            router.with(script_endpoint(asset_id, asset_path))
        }
        #[cfg(feature = "scalar-cdn")]
        {
            router
        }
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
        let configuration = serde_json::to_string(&Value::Object(configuration))
            .expect("the Scalar configuration is always serializable");
        let configuration = configuration
            .replace("</", "<\\/")
            .replace('\u{2028}', "\\u2028")
            .replace('\u{2029}', "\\u2029");
        let title = escape_html(&self.title);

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

/// The Scalar browser bundle, or the page's HTML, as a response body.
///
/// The bytes are shared, so serving the page or the bundled script never
/// copies it.
#[derive(Clone, Debug)]
struct Asset(ruse::bytes::Bytes);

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

/// An endpoint serving one [`Asset`].
type AssetApi = Endpoint<(), response::Ok<Bytes<Asset>>>;

fn html_endpoint(id: &'static str, path: &'static str, html: Asset) -> ErasedEndpoint {
    AssetApi::get(id, path)
        .annotate(OpenAPI::Exclude(true))
        .responses(
            Response::new()
                .content_type(HTML_CONTENT_TYPE)
                .header("cache-control", "no-cache"),
        )
        .handle(move |_request| {
            let html = html.clone();
            async move { Ok(Responses::new(html)) }
        })
}

#[cfg(all(feature = "scalar-bundled", not(feature = "scalar-cdn")))]
fn script_endpoint(id: &'static str, path: &'static str) -> ErasedEndpoint {
    AssetApi::get(id, path)
        .annotate(OpenAPI::Exclude(true))
        .responses(
            Response::new()
                .content_type(JAVASCRIPT_CONTENT_TYPE)
                .header("cache-control", "public, max-age=31536000, immutable"),
        )
        .handle(move |_request| async move {
            Ok(Responses::new(Asset(ruse::bytes::Bytes::from_static(
                STANDALONE.as_bytes(),
            ))))
        })
}

#[cfg(all(feature = "scalar-bundled", not(feature = "scalar-cdn")))]
fn script_tag(docs_path: &str) -> String {
    format!(
        "<script src=\"{}?v={}\"></script>",
        escape_html(&asset_path(docs_path)),
        generated::SCALAR_VERSION
    )
}

#[cfg(feature = "scalar-cdn")]
fn script_tag(_docs_path: &str) -> String {
    format!(
        "<script src=\"{}\" integrity=\"{}\" crossorigin=\"anonymous\"></script>",
        escape_html(generated::CDN_URL),
        escape_html(generated::CDN_INTEGRITY)
    )
}

fn normalize_path(path: &'static str) -> &'static str {
    let path = path.trim_end_matches('/');
    if path.is_empty() { "/" } else { path }
}

#[cfg(all(feature = "scalar-bundled", not(feature = "scalar-cdn")))]
fn asset_path(path: &str) -> String {
    if path == "/" {
        String::from("/scalar.js")
    } else {
        format!("{path}/scalar.js")
    }
}

fn leak(value: String) -> &'static str {
    Box::leak(value.into_boxed_str())
}

fn escape_html(value: &str) -> String {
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
