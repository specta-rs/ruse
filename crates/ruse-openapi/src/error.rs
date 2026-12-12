//! Generation failures.

use std::fmt;

use ruse::ValidationError;

/// A failure from [`generate`](crate::generate).
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The router did not pass validation.
    Validation(ValidationError),
    /// `specta-serde` could not apply the serde attributes to the type graph.
    Format(specta::FormatError),
    /// `specta` could not render a JSON Schema for the collected types.
    Schema(specta_jsonschema::Error),
    /// Two different types want the same component name.
    ///
    /// The document would silently point at the wrong schema, so generation
    /// fails instead.
    DuplicateSchemaName {
        /// The component name both types want.
        name: String,
        /// The module path of the first type.
        first: String,
        /// The module path of the second type.
        second: String,
    },
    /// A type cannot be represented in an `OpenAPI` document.
    UnsupportedType {
        /// A human-readable explanation.
        message: String,
    },
    /// An `OpenAPI::Override` annotation is not a JSON object.
    ///
    /// The message names the scope and includes the JSON parser's error.
    Override {
        /// A human-readable explanation.
        message: String,
    },
    /// The document's license is not valid `OpenAPI` 3.1.
    ///
    /// [`License::identifier`](crate::License) and
    /// [`License::url`](crate::License) are mutually exclusive, so setting
    /// both cannot produce a valid document.
    License {
        /// A human-readable explanation.
        message: String,
    },
    /// Two endpoints document the same `OpenAPI` path and method.
    ///
    /// The second operation would silently replace the first, so generation
    /// fails instead.
    DuplicateOperation {
        /// The `OpenAPI` path, with its parameters as `{name}`.
        path: String,
        /// The lower-case HTTP method.
        method: String,
    },
    /// Two security schemes share a name but are defined differently.
    ///
    /// `components.securitySchemes` is keyed by name, so one definition would
    /// silently replace the other.
    ConflictingSecurityScheme {
        /// The scheme name.
        name: String,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(error) => write!(f, "the router is invalid: {error}"),
            Self::Format(error) => write!(f, "the serde attributes could not be applied: {error}"),
            Self::Schema(error) => write!(f, "a JSON Schema could not be generated: {error}"),
            Self::DuplicateSchemaName {
                name,
                first,
                second,
            } => write!(
                f,
                "the component name `{name}` is used by both `{first}` and `{second}`"
            ),
            Self::UnsupportedType { message } => {
                write!(f, "the type cannot be documented: {message}")
            }
            Self::Override { message } => {
                write!(f, "an Override annotation is invalid: {message}")
            }
            Self::License { message } => {
                write!(f, "the document's license is invalid: {message}")
            }
            Self::DuplicateOperation { path, method } => write!(
                f,
                "two endpoints document the same operation: `{method} {path}`"
            ),
            Self::ConflictingSecurityScheme { name } => write!(
                f,
                "two security schemes are named `{name}` but are defined differently"
            ),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Validation(error) => Some(error),
            Self::Format(error) => Some(error.as_ref()),
            Self::Schema(error) => Some(error),
            Self::DuplicateSchemaName { .. }
            | Self::UnsupportedType { .. }
            | Self::Override { .. }
            | Self::License { .. }
            | Self::DuplicateOperation { .. }
            | Self::ConflictingSecurityScheme { .. } => None,
        }
    }
}

impl From<ValidationError> for Error {
    fn from(error: ValidationError) -> Self {
        Self::Validation(error)
    }
}
