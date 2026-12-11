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
    /// `specta-typescript` could not export the types or the generated code.
    Typescript(specta_typescript::Error),
    /// Two different types want the same TypeScript name.
    ///
    /// The client would silently refer to the wrong one, so generation fails
    /// instead.
    DuplicateTypeName {
        /// The name both types want.
        name: String,
        /// The module path of the first type.
        first: String,
        /// The module path of the second type.
        second: String,
    },
    /// An endpoint and a group want the same key in the client object.
    NameCollision {
        /// The key both want.
        name: String,
        /// The first item, such as `the endpoint users`.
        first: String,
        /// The second item.
        second: String,
    },
    /// A type cannot be represented in TypeScript.
    UnsupportedType {
        /// A human-readable explanation.
        message: String,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(error) => write!(f, "the router is invalid: {error}"),
            Self::Format(error) => write!(f, "the serde attributes could not be applied: {error}"),
            Self::Typescript(error) => write!(f, "the TypeScript exporter failed: {error}"),
            Self::DuplicateTypeName {
                name,
                first,
                second,
            } => write!(
                f,
                "the TypeScript type name `{name}` is used by both `{first}` and `{second}`"
            ),
            Self::NameCollision {
                name,
                first,
                second,
            } => write!(
                f,
                "the client key `{name}` is used by both {first} and {second}"
            ),
            Self::UnsupportedType { message } => f.write_str(message),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Validation(error) => Some(error),
            _ => None,
        }
    }
}
