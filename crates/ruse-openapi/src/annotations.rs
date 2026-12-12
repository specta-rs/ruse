//! The `OpenAPI` annotation namespace.

use ruse::{Annotation, ErasedEndpoint, Schema};

/// The annotations `ruse-openapi` understands.
///
/// Each constructor returns a [`ruse::Annotation`], and every one is a
/// `const fn`, so annotations can be used inside `const` endpoint
/// definitions:
///
/// ```rust
/// # use ruse::{Annotation, Endpoint};
/// use ruse_openapi::OpenAPI;
///
/// const ENDPOINT: Endpoint = Endpoint::get("getUser", "/users/:id")
///     .annotate(OpenAPI::Summary("Fetch a user by id"))
///     .annotate(OpenAPI::Tags(&["users"]));
/// ```
///
/// One annotation can mean different things at different scopes:
///
/// | Annotation | Router | Group | Endpoint, payload, response |
/// | --- | --- | --- | --- |
/// | [`Summary`](OpenAPI::Summary) | `info.summary` | | operation summary |
/// | [`Description`](OpenAPI::Description) | `info.description` | tag description | operation, payload or response description |
/// | [`License`](OpenAPI::License) | `info.license` | | |
/// | [`Servers`](OpenAPI::Servers) | top-level `servers` | | |
/// | [`ExternalDocs`](OpenAPI::ExternalDocs) | document `externalDocs` | tag `externalDocs` | operation `externalDocs` |
/// | [`AdditionalSchemas`](OpenAPI::AdditionalSchemas) | extra components, from every merged or nested scope too | | |
/// | [`Override`](OpenAPI::Override) | whole document | tag object | operation object |
/// | [`Transform`](OpenAPI::Transform) | whole document | tag object | operation object |
/// | [`Deprecated`](OpenAPI::Deprecated) | | | operation `deprecated` |
/// | [`Tags`](OpenAPI::Tags) | | endpoint default | operation tags |
/// | [`Exclude`](OpenAPI::Exclude) | | endpoint default | leaves the endpoint out |
///
/// Router annotations describe the document [`generate`](crate::generate)
/// produces from that router. They are not copied onto its endpoints; when the
/// router is merged or nested into another one they become an endpoint scope,
/// like a group's endpoint defaults.
///
/// Only the top router's [`Summary`](OpenAPI::Summary),
/// [`Description`](OpenAPI::Description), [`License`](OpenAPI::License),
/// [`Servers`](OpenAPI::Servers), [`ExternalDocs`](OpenAPI::ExternalDocs),
/// [`Override`](OpenAPI::Override) and [`Transform`](OpenAPI::Transform)
/// reach the document itself. A merged or nested router's copy of those
/// describes its endpoints instead, or does nothing when the annotation has
/// no endpoint meaning. [`AdditionalSchemas`](OpenAPI::AdditionalSchemas) is
/// the exception: its list is additive across every scope.
#[derive(Debug)]
pub struct OpenAPI;

#[allow(non_snake_case)]
impl OpenAPI {
    /// The operation's short summary.
    ///
    /// On the router it fills `info.summary`. Only the top router's
    /// annotation reaches `info`; on a merged or nested router it describes
    /// that router's operations instead.
    pub const fn Summary(value: &'static str) -> Annotation {
        Annotation::str::<keys::Summary>(value)
    }

    /// The operation's long description.
    ///
    /// On the router it fills `info.description`, on a group it describes the
    /// group's tag, and on a payload or a response it describes that body.
    /// Only the top router's annotation reaches `info`; on a merged or nested
    /// router it describes that router's operations instead.
    pub const fn Description(value: &'static str) -> Annotation {
        Annotation::str::<keys::Description>(value)
    }

    /// The document's `info.license`.
    ///
    /// Only the top router's annotation is used; `Info` keeps the title and
    /// version, and a merged or nested router's `License` has no effect.
    /// Setting both an identifier and a URL is an error from
    /// [`generate`](crate::generate), because `OpenAPI` 3.1 makes them
    /// mutually exclusive.
    pub const fn License(value: &'static License) -> Annotation {
        Annotation::value::<keys::License, _>(value)
    }

    /// The document's top-level `servers`.
    ///
    /// Only the top router's annotation is used; a merged or nested router's
    /// `Servers` has no effect. An empty list is ignored.
    ///
    /// The array is kept by reference rather than copied, so nothing is
    /// allocated. A `const` or a `static` item works, and so does an inline
    /// array, which Rust promotes to `'static` at the call site:
    ///
    /// ```rust
    /// # use ruse_openapi::{OpenAPI, Server};
    /// const SERVERS: [Server; 1] = [Server {
    ///     url: "https://api.example.com",
    ///     description: Some("Production"),
    /// }];
    ///
    /// let from_const = OpenAPI::Servers(&SERVERS);
    /// let inline = OpenAPI::Servers(&[Server {
    ///     url: "https://staging.example.com",
    ///     description: None,
    /// }]);
    /// # let _ = (from_const, inline);
    /// ```
    pub const fn Servers<const N: usize>(value: &'static [Server; N]) -> Annotation {
        Annotation::list::<keys::Servers, Server, N>(value)
    }

    /// An `externalDocs` object.
    ///
    /// On the router it documents the API, on a group the group's tag, and on
    /// an endpoint its operation. Only the top router's annotation becomes the
    /// document's `externalDocs`; on a merged or nested router it describes
    /// that router's operations instead.
    pub const fn ExternalDocs(value: &'static ExternalDocs) -> Annotation {
        Annotation::value::<keys::ExternalDocs, _>(value)
    }

    /// Extra components for types no endpoint references.
    ///
    /// The schemas are added to `components.schemas` even though nothing in
    /// `paths` points at them, and so are the components they reference.
    /// Lists are additive: the top router's schemas and every merged or nested
    /// router's are all included, each type once.
    ///
    /// Every entry has to be a named type, written with
    /// [`Schema::of`](ruse::Schema::of). The slice is kept by reference
    /// rather than copied, so nothing is allocated. A `const` item works, and
    /// so does an inline one: [`Schema::of`](ruse::Schema::of) is a `const fn`
    /// call, which is not promoted on its own, so the inline form wraps it in
    /// a `const` block.
    ///
    /// ```rust
    /// # use ruse::Schema;
    /// # use ruse_openapi::OpenAPI;
    /// # struct Webhook;
    /// # impl specta::Type for Webhook {
    /// #     fn definition(_types: &mut specta::Types) -> specta::datatype::DataType {
    /// #         specta::datatype::DataType::Primitive(specta::datatype::Primitive::str)
    /// #     }
    /// # }
    /// const SCHEMAS: &[Schema] = &[Schema::of::<Webhook>()];
    ///
    /// let from_const = OpenAPI::AdditionalSchemas(SCHEMAS);
    /// let inline = OpenAPI::AdditionalSchemas(const { &[Schema::of::<Webhook>()] });
    /// # let _ = (from_const, inline);
    /// ```
    pub const fn AdditionalSchemas(value: &'static [Schema]) -> Annotation {
        Annotation::schemas::<keys::AdditionalSchemas>(value)
    }

    /// A JSON object deep-merged into the generated output.
    ///
    /// On the router it merges into the whole document, on a group into the
    /// group's tag object, and on an endpoint into the operation object. Only
    /// the top router's annotation overrides the document; on a merged or
    /// nested router it overrides that router's operations instead. An
    /// endpoint annotation from an enclosing merged router or group applies
    /// too, from least to most specific.
    ///
    /// Keys in the object replace the generated ones; objects merge
    /// recursively and arrays and scalars replace. The string must be a JSON
    /// object, otherwise [`generate`](crate::generate) returns an
    /// [`Error`](crate::Error).
    pub const fn Override(value: &'static str) -> Annotation {
        Annotation::str::<keys::Override>(value)
    }

    /// A function that rewrites part of the generated output.
    ///
    /// It runs after every [`Override`](OpenAPI::Override) at the same scope,
    /// and after the top router's overrides when it applies to the document.
    /// Only the top router's annotation transforms the document; on a merged
    /// or nested router it transforms that router's operations instead. Every
    /// transform at a scope runs in annotation order; scopes run from least to
    /// most specific.
    ///
    /// ```rust
    /// # use ruse_openapi::OpenAPI;
    /// fn add_contact(document: &mut serde_json::Value) {
    ///     document["info"]["contact"] = serde_json::json!({"email": "api@example.com"});
    /// }
    ///
    /// let annotation = OpenAPI::Transform(add_contact);
    /// ```
    pub const fn Transform(transform: fn(&mut serde_json::Value)) -> Annotation {
        Annotation::json_transform::<keys::Transform>(transform)
    }

    /// Marks the operation as deprecated.
    pub const fn Deprecated(value: bool) -> Annotation {
        Annotation::bool::<keys::Deprecated>(value)
    }

    /// The operation's tags.
    ///
    /// Every `Tags` annotation at a scope applies; the lists merge in
    /// annotation order, after the endpoint's group, and are deduplicated.
    pub const fn Tags(value: &'static [&'static str]) -> Annotation {
        Annotation::strs::<keys::Tags>(value)
    }

    /// Leaves the endpoint out of the generated document.
    ///
    /// The endpoint is still routed; it just does not appear in the `OpenAPI`
    /// paths. Its types are not collected either, so an excluded endpoint
    /// cannot affect the document's components.
    pub const fn Exclude(value: bool) -> Annotation {
        Annotation::bool::<keys::Exclude>(value)
    }
}

/// An endpoint's [`OpenAPI::Summary`], if it declared one.
///
/// This resolves the annotation through the endpoint's scopes, exactly as
/// [`generate`](crate::generate) documents it: the endpoint's own annotation,
/// a group's endpoint defaults, then merged or nested routers. It is the
/// supported way for another crate, such as `ruse-tracing`, to read an
/// annotation whose marker key is private to this crate.
pub fn summary(endpoint: &ErasedEndpoint) -> Option<&'static str> {
    endpoint
        .annotation::<keys::Summary>()
        .and_then(Annotation::as_str)
}
/// The document's `info.license` object.
///
/// Construct one inline, which a `const` or a function call promotes to
/// `'static`:
///
/// ```rust
/// # use ruse_openapi::License;
/// let license = License {
///     name: "MIT",
///     identifier: Some("MIT"),
///     url: None,
/// };
/// # let _ = license;
/// ```
#[derive(Clone, Copy, Debug)]
pub struct License {
    /// The license name, required by `OpenAPI`.
    pub name: &'static str,
    /// An [SPDX](https://spdx.org/licenses/) identifier such as `"MIT"`.
    ///
    /// `identifier` and `url` are mutually exclusive in `OpenAPI` 3.1.
    pub identifier: Option<&'static str>,
    /// The URL of the license text.
    pub url: Option<&'static str>,
}

/// One entry of the document's `servers` list.
#[derive(Clone, Copy, Debug)]
pub struct Server {
    /// The server's base URL.
    pub url: &'static str,
    /// A description of the server.
    pub description: Option<&'static str>,
}

/// An `externalDocs` object.
///
/// Used by [`OpenAPI::ExternalDocs`] on the router, a group and an endpoint.
#[derive(Clone, Copy, Debug)]
pub struct ExternalDocs {
    /// The documentation's URL.
    pub url: &'static str,
    /// A description of the documentation.
    pub description: Option<&'static str>,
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
    /// Backs [`super::OpenAPI::License`].
    pub(crate) struct License;
    /// Backs [`super::OpenAPI::Servers`].
    pub(crate) struct Servers;
    /// Backs [`super::OpenAPI::ExternalDocs`].
    pub(crate) struct ExternalDocs;
    /// Backs [`super::OpenAPI::AdditionalSchemas`].
    pub(crate) struct AdditionalSchemas;
    /// Backs [`super::OpenAPI::Override`].
    pub(crate) struct Override;
    /// Backs [`super::OpenAPI::Transform`].
    pub(crate) struct Transform;
}
