//! The `OpenAPI` annotation namespace.

use ruse::Annotation;

/// The annotations `ruse-openapi` understands.
///
/// Each constructor is a `const fn` returning a [`ruse::Annotation`], so they
/// can be used inside `const` endpoint definitions:
///
/// ```rust
/// # use ruse::{Annotation, Endpoint, Input};
/// use ruse_openapi::OpenAPI;
///
/// const ENDPOINT: Endpoint<Input> = Endpoint::get("getUser", "/users/:id")
///     .annotate(OpenAPI::Summary("Fetch a user by id"))
///     .annotate(OpenAPI::Tags(&["users"]));
/// ```
///
/// `Summary`, `Description`, `Deprecated`, `Tags` and `Exclude` apply to
/// endpoints, and `Description` also applies to payloads and responses.
#[derive(Debug)]
pub struct OpenAPI;

#[allow(non_snake_case)]
impl OpenAPI {
    /// The operation's short summary.
    pub const fn Summary(value: &'static str) -> Annotation {
        Annotation::str::<keys::Summary>(value)
    }

    /// The operation's long description.
    ///
    /// On a payload or a response it describes that body instead.
    pub const fn Description(value: &'static str) -> Annotation {
        Annotation::str::<keys::Description>(value)
    }

    /// Marks the operation as deprecated.
    pub const fn Deprecated(value: bool) -> Annotation {
        Annotation::bool::<keys::Deprecated>(value)
    }

    /// The operation's tags.
    pub const fn Tags(value: &'static [&'static str]) -> Annotation {
        Annotation::strs::<keys::Tags>(value)
    }

    /// Leaves the endpoint out of the generated document.
    ///
    /// The endpoint is still routed; it just does not appear in the `OpenAPI`
    /// paths.
    pub const fn Exclude(value: bool) -> Annotation {
        Annotation::bool::<keys::Exclude>(value)
    }
}

/// The private marker types behind the annotations.
///
/// Only this crate can name them, so only this crate can create or read the
/// matching annotations.
pub(crate) mod keys {
    /// Backs [`super::OpenAPI::Summary`].
    pub(crate) struct Summary;
    /// Backs [`super::OpenAPI::Description`].
    pub(crate) struct Description;
    /// Backs [`super::OpenAPI::Deprecated`].
    pub(crate) struct Deprecated;
    /// Backs [`super::OpenAPI::Tags`].
    pub(crate) struct Tags;
    /// Backs [`super::OpenAPI::Exclude`].
    pub(crate) struct Exclude;
}
