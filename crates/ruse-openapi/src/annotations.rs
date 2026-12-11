//! The `OpenAPI` annotation namespace.

use ruse::{Annotation, ErasedEndpoint, Schema};

/// The annotations `ruse-openapi` understands.
///
/// Each constructor returns a [`ruse::Annotation`]. All but
/// [`Servers`](OpenAPI::Servers) and
/// [`AdditionalSchemas`](OpenAPI::AdditionalSchemas) are `const fn`s, so they
/// can be used inside `const` endpoint definitions:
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
/// | [`AdditionalSchemas`](OpenAPI::AdditionalSchemas) | extra components | | |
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
#[derive(Debug)]
pub struct OpenAPI;

#[allow(non_snake_case)]
impl OpenAPI {
    /// The operation's short summary.
    ///
    /// On the router it fills `info.summary`.
    pub const fn Summary(value: &'static str) -> Annotation {
        Annotation::str::<keys::Summary>(value)
    }

    /// The operation's long description.
    ///
    /// On the router it fills `info.description`, on a group it describes the
    /// group's tag, and on a payload or a response it describes that body.
    pub const fn Description(value: &'static str) -> Annotation {
        Annotation::str::<keys::Description>(value)
    }

    /// The document's `info.license`.
    ///
    /// Only a router annotation; `Info` keeps the title and version. Setting
    /// both an identifier and a URL is an error from
    /// [`generate`](crate::generate), because `OpenAPI` 3.1 makes them
    /// mutually exclusive.
    pub const fn License(value: &'static License) -> Annotation {
        Annotation::value::<keys::License, _>(value)
    }

    /// The document's top-level `servers`.
    ///
    /// Only a router annotation. An empty list is ignored.
    ///
    /// Unlike the other constructors this one is not `const`: the list is
    /// copied and kept for the life of the process, so an inline array works.
    /// Call it once while building the router. Both a `const` array and an
    /// inline array are accepted.
    pub fn Servers(value: impl AsRef<[Server]>) -> Annotation {
        let list = Box::leak(Box::new(ServerList(value.as_ref().into())));
        Annotation::value::<keys::Servers, _>(list)
    }

    /// An `externalDocs` object.
    ///
    /// On the router it documents the API, on a group the group's tag, and on
    /// an endpoint its operation.
    pub const fn ExternalDocs(value: &'static ExternalDocs) -> Annotation {
        Annotation::value::<keys::ExternalDocs, _>(value)
    }

    /// Extra components for types no endpoint references.
    ///
    /// The schemas are added to `components.schemas` even though nothing in
    /// `paths` points at them, and so are the components they reference.
    /// Only a router annotation.
    ///
    /// Every entry has to be a named type, written with
    /// [`Schema::of`](ruse::Schema::of). Both a `const` and an inline slice
    /// work:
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
    /// const SCHEMAS: [Schema; 1] = [Schema::of::<Webhook>()];
    ///
    /// let from_const = OpenAPI::AdditionalSchemas(SCHEMAS);
    /// let inline = OpenAPI::AdditionalSchemas([Schema::of::<Webhook>()]);
    /// # let _ = (from_const, inline);
    /// ```
    ///
    /// Unlike the other constructors this one is not `const`: the schemas are
    /// copied and kept for the life of the process, so an inline array has
    /// something with a `'static` lifetime to point at. Call it once while
    /// building the router.
    pub fn AdditionalSchemas(value: impl AsRef<[Schema]>) -> Annotation {
        let value = Box::leak(value.as_ref().to_vec().into_boxed_slice());
        Annotation::schemas::<keys::AdditionalSchemas>(value)
    }

    /// A JSON object deep-merged into the generated output.
    ///
    /// On the router it merges into the whole document, on a group into the
    /// group's tag object, and on an endpoint into the operation object. An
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
    /// and after the router's own overrides when it applies to the document.
    /// Every transform at a scope runs in annotation order; scopes run from
    /// least to most specific.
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

/// The list [`OpenAPI::Servers`] stores.
///
/// The public constructor takes a slice; an annotation has to hold a sized
/// `'static` value, so the list owns a boxed copy.
pub(crate) struct ServerList(pub(crate) Box<[Server]>);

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
