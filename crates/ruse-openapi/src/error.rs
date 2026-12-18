//! Generation failures.

use std::fmt;

use ruse::ValidationError;

/// A failure from [`generate`](crate::generate).
///
/// Generation fails rather than produce a document that would describe the
/// API wrongly. Every variant's [`Display`](std::fmt::Display) output says
/// what to fix. The enum is `#[non_exhaustive]`, so a `match` needs a
/// wildcard arm.
///
/// # Examples
///
/// Two different types with the same name cannot share a component:
///
/// ```
/// use ruse::{Endpoint, Responses, Router, response, Input};
/// use ruse_openapi::{Error, Info};
///
/// mod api {
///     #[derive(serde::Serialize, specta::Type)]
///     pub struct User { pub id: u32 }
/// }
/// mod db {
///     #[derive(serde::Serialize, specta::Type)]
///     pub struct User { pub id: u64 }
/// }
///
/// const API_USER: Endpoint<Input, response::Ok<api::User>> = Endpoint::get("apiUser", "/api/user");
/// const DB_USER: Endpoint<Input, response::Ok<db::User>> = Endpoint::get("dbUser", "/db/user");
///
/// let router = Router::new()
///     .with(API_USER.handle(|_req| async { Ok(Responses::new(api::User { id: 1 })) }))
///     .with(DB_USER.handle(|_req| async { Ok(Responses::new(db::User { id: 1 })) }));
///
/// match ruse_openapi::generate(&router, Info::new("Example", "1.0.0")) {
///     Err(Error::DuplicateSchemaName { name, .. }) => assert_eq!(name, "User"),
///     other => panic!("expected a duplicate name, got {other:?}"),
/// }
/// ```
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The router did not pass validation.
    ///
    /// [`generate`](crate::generate) runs
    /// [`Router::validate`](ruse::Router::validate) first, the same check a
    /// server runs before serving. The inner error names the endpoint and the
    /// rule it breaks.
    Validation(ValidationError),
    /// [`specta-serde`](https://docs.rs/specta-serde) could not apply the
    /// serde attributes to the type graph.
    ///
    /// Usually a serde attribute that has no JSON Schema equivalent.
    Format(specta::FormatError),
    /// [`specta-jsonschema`](https://docs.rs/specta-jsonschema) could not
    /// render a JSON Schema for the collected types.
    Schema(specta_jsonschema::Error),
    /// Two different types want the same component name.
    ///
    /// Components are named after the type, without its module, so
    /// `api::User` and `db::User` collide. The document would silently point
    /// at the wrong schema, so generation fails instead. Rename one of the
    /// types, for example with `#[specta(rename = "DbUser")]`.
    DuplicateSchemaName {
        /// The component name both types want.
        name: String,
        /// The module path of the first type.
        first: String,
        /// The module path of the second type.
        second: String,
    },
    /// A type cannot be represented in an `OpenAPI` document.
    ///
    /// For example a path, query or header type that is not a flat struct,
    /// or an [`OpenAPI::AdditionalSchemas`](crate::OpenAPI::AdditionalSchemas)
    /// entry that is not a named type.
    UnsupportedType {
        /// A human-readable explanation.
        message: String,
    },
    /// An [`OpenAPI::Override`](crate::OpenAPI::Override) annotation is not
    /// a JSON object.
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
    /// fails instead. Router validation already rejects two endpoints
    /// with the same method and path, so this is a safety net for paths that
    /// only become equal once written in `OpenAPI`'s `{name}` form.
    DuplicateOperation {
        /// The `OpenAPI` path, with its parameters as `{name}`.
        path: String,
        /// The lower-case HTTP method.
        method: String,
    },
    /// Two security schemes share a name but are defined differently.
    ///
    /// `components.securitySchemes` is keyed by
    /// [`Name::NAME`](ruse::security::Name::NAME), so one definition would
    /// silently replace the other. Give each distinct scheme its own name.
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
