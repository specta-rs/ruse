//! The generated document.

use serde::Serialize;
use serde_json::Value;

/// A generated `OpenAPI` 3.1 document, returned by
/// [`generate`](crate::generate).
///
/// It is a JSON value, so it serializes as-is: hand it to
/// [`json_endpoint`](crate::json_endpoint) to serve it, or write it out with
/// [`serde_json`](https://docs.rs/serde_json). Read or post-process it with
/// [`as_value`](Spec::as_value) and [`into_value`](Spec::into_value); for
/// changes that should live with the router, prefer
/// [`OpenAPI::Override`](crate::OpenAPI::Override) and
/// [`OpenAPI::Transform`](crate::OpenAPI::Transform).
///
/// ```
/// # use ruse::Router;
/// let spec = ruse_openapi::generate(&Router::new(), ruse_openapi::Info::new("Example", "1.0.0"))?;
/// let json = serde_json::to_string_pretty(&spec).expect("a Spec is always serializable");
/// assert!(json.contains(r#""openapi": "3.1.0""#));
/// # Ok::<(), ruse_openapi::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(transparent)]
pub struct Spec(Value);

impl Spec {
    pub(crate) const fn new(value: Value) -> Self {
        Self(value)
    }

    /// Returns the document as JSON.
    ///
    /// ```
    /// # use ruse::Router;
    /// let spec = ruse_openapi::generate(&Router::new(), ruse_openapi::Info::new("Example", "1.0.0"))?;
    /// assert_eq!(spec.as_value()["info"]["version"], "1.0.0");
    /// # Ok::<(), ruse_openapi::Error>(())
    /// ```
    pub const fn as_value(&self) -> &Value {
        &self.0
    }

    /// Consumes the document and returns its JSON.
    ///
    /// ```
    /// # use ruse::Router;
    /// let spec = ruse_openapi::generate(&Router::new(), ruse_openapi::Info::new("Example", "1.0.0"))?;
    /// let mut document = spec.into_value();
    /// document["x-generated-by"] = "ruse".into();
    /// # Ok::<(), ruse_openapi::Error>(())
    /// ```
    pub fn into_value(self) -> Value {
        self.0
    }
}
