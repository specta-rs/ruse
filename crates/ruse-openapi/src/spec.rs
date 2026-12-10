//! The generated document.

use serde::Serialize;
use serde_json::Value;

/// A generated `OpenAPI` 3.1 document.
///
/// It is JSON, so it serializes as-is and can be handed to
/// [`json_endpoint`](crate::json_endpoint).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(transparent)]
pub struct Spec(Value);

impl Spec {
    pub(crate) const fn new(value: Value) -> Self {
        Self(value)
    }

    /// The document as JSON.
    pub const fn as_value(&self) -> &Value {
        &self.0
    }

    /// Consumes the document and returns its JSON.
    pub fn into_value(self) -> Value {
        self.0
    }
}
