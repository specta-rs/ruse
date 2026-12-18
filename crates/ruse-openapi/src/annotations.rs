//! The `OpenAPI` annotation namespace.

use ruse::{Annotation, ErasedEndpoint, Schema};

/// The annotations `ruse-openapi` understands.
///
/// `OpenAPI` is a namespace, not a value: each associated function returns a
/// [`ruse::Annotation`] to pass to an `annotate` method. Every one is a
/// `const fn`, so annotations can be used inside `const` endpoint
/// definitions:
///
/// ```
/// use ruse::{Endpoint, response, Input};
/// use ruse_openapi::OpenAPI;
/// # #[derive(serde::Deserialize, specta::Type)]
/// # struct UserPath { id: u32 }
/// # #[derive(serde::Serialize, specta::Type)]
/// # struct User { id: u32 }
///
/// const GET_USER: Endpoint<Input<UserPath>, response::Ok<User>> =
///     Endpoint::get("getUser", "/users/:id")
///         .annotate(OpenAPI::Summary("Fetch a user by id"))
///         .annotate(OpenAPI::Tags(&["users"]));
/// ```
///
/// # Where each annotation applies
///
/// An annotation can be attached at several levels, and means something
/// different at each. At a level not listed for it, an annotation is ignored
/// without an error.
///
/// - **Endpoint**: [`Endpoint::annotate`](ruse::Endpoint::annotate),
///   describing the operation.
/// - **Endpoint default**:
///   [`Group::annotate_endpoints`](ruse::Group::annotate_endpoints), or
///   [`Router::annotate`](ruse::Router::annotate) on a router that is then
///   [merged](ruse::Router::merge) or [nested](ruse::Router::nest) into
///   another. It applies to every endpoint inside as if it were the
///   endpoint's own, but an endpoint's own annotation wins.
/// - **Group**: [`Group::annotate`](ruse::Group::annotate), describing the
///   group's tag object, not its endpoints.
/// - **Payload**: [`Payload::annotate`](ruse::Payload::annotate), describing
///   the `requestBody`.
/// - **Response**: [`Response::annotate`](ruse::Response::annotate),
///   describing one response.
/// - **Router**: [`Router::annotate`](ruse::Router::annotate) on the router
///   passed to [`generate`](crate::generate), describing the document. These
///   are *not* applied to that router's own endpoints.
///
/// | Annotation | Endpoint and endpoint default | Group | Payload | Response | Router |
/// | --- | --- | --- | --- | --- | --- |
/// | [`Summary`](OpenAPI::Summary) | operation `summary` | | | | `info.summary` |
/// | [`Description`](OpenAPI::Description) | operation `description` | tag `description` | `requestBody` `description` | response `description` | `info.description` |
/// | [`Tags`](OpenAPI::Tags) | operation `tags` (additive) | | | | |
/// | [`Deprecated`](OpenAPI::Deprecated) | operation `deprecated` | | | | |
/// | [`Exclude`](OpenAPI::Exclude) | leaves the endpoint out | | | | |
/// | [`ExternalDocs`](OpenAPI::ExternalDocs) | operation `externalDocs` | tag `externalDocs` | | | document `externalDocs` |
/// | [`Override`](OpenAPI::Override) | operation object | tag object | | | whole document |
/// | [`Transform`](OpenAPI::Transform) | operation object | tag object | | | whole document |
/// | [`AdditionalSchemas`](OpenAPI::AdditionalSchemas) | extra components (additive) | | | | extra components (additive) |
/// | [`License`](OpenAPI::License) | | | | | `info.license` |
/// | [`Servers`](OpenAPI::Servers) | | | | | top-level `servers` |
///
/// Within one level, a later single-valued annotation replaces an earlier
/// one. [`Tags`](OpenAPI::Tags), [`Override`](OpenAPI::Override),
/// [`Transform`](OpenAPI::Transform) and
/// [`AdditionalSchemas`](OpenAPI::AdditionalSchemas) accumulate instead.
///
/// For an endpoint, the scopes resolve from least to most specific: merged
/// or nested routers from the outermost in, then the group's endpoint
/// defaults, then the endpoint itself. The most specific single-valued
/// annotation wins; lists, overrides and transforms apply from every scope in
/// that order.
#[derive(Debug)]
pub struct OpenAPI;

#[allow(non_snake_case)]
impl OpenAPI {
    /// Sets a short summary.
    ///
    /// - **Endpoint or endpoint default**: the operation's `summary`.
    /// - **Router** passed to [`generate`](crate::generate): `info.summary`.
    ///
    /// ```
    /// use ruse::{Endpoint, Responses, Router, Input};
    /// use ruse_openapi::{Info, OpenAPI};
    ///
    /// const PING: Endpoint = Endpoint::get("ping", "/ping").annotate(OpenAPI::Summary("Check the API is up"));
    ///
    /// let router = Router::new()
    ///     .annotate(OpenAPI::Summary("The example API"))
    ///     .with(PING.handle(|_req| async { Ok(Responses::empty()) }));
    /// let spec = ruse_openapi::generate(&router, Info::new("Example", "1.0.0"))?;
    /// assert_eq!(spec.as_value()["info"]["summary"], "The example API");
    /// assert_eq!(spec.as_value()["paths"]["/ping"]["get"]["summary"], "Check the API is up");
    /// # Ok::<(), ruse_openapi::Error>(())
    /// ```
    ///
    /// [`summary`](crate::summary) reads an endpoint's resolved summary, for
    /// example to name a tracing span.
    pub const fn Summary(value: &'static str) -> Annotation {
        Annotation::str::<keys::Summary>(value)
    }

    /// Sets a long description, which may use `CommonMark` syntax.
    ///
    /// - **Endpoint or endpoint default**: the operation's `description`.
    /// - **Group**: the group's tag `description`.
    /// - **Payload**: the `requestBody` `description`.
    /// - **Response**: that response's `description`. A response without one
    ///   is described as `"Success"`, because `OpenAPI` requires a
    ///   description on every response.
    /// - **Router** passed to [`generate`](crate::generate):
    ///   `info.description`.
    ///
    /// ```
    /// use ruse::{Endpoint, Json, Payload, Response, Responses, Router, response, Input};
    /// use ruse_openapi::{Info, OpenAPI};
    /// # #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
    /// # struct CreateUser { name: String }
    /// # #[derive(serde::Serialize, specta::Type)]
    /// # struct User { id: u32, name: String }
    ///
    /// const CREATE_USER: Endpoint<Input<(), (), (), Json<CreateUser>>, response::Created<User>> =
    ///     Endpoint::post("createUser", "/users")
    ///         .annotate(OpenAPI::Description("Creates a user."))
    ///         .payload(Payload::new().annotate(OpenAPI::Description("The new user")))
    ///         .responses(Response::new().annotate(OpenAPI::Description("The created user")));
    ///
    /// let router = Router::new().with(CREATE_USER.handle(|req| async move {
    ///     Ok(Responses::new(User { id: 1, name: req.payload.name }))
    /// }));
    /// let spec = ruse_openapi::generate(&router, Info::new("Users", "1.0.0"))?;
    /// let operation = &spec.as_value()["paths"]["/users"]["post"];
    /// assert_eq!(operation["description"], "Creates a user.");
    /// assert_eq!(operation["requestBody"]["description"], "The new user");
    /// assert_eq!(operation["responses"]["201"]["description"], "The created user");
    /// # Ok::<(), ruse_openapi::Error>(())
    /// ```
    pub const fn Description(value: &'static str) -> Annotation {
        Annotation::str::<keys::Description>(value)
    }

    /// Sets the document's `info.license`.
    ///
    /// - **Router** passed to [`generate`](crate::generate) only. On any other
    ///   level it has no effect.
    ///
    /// [`Info`](crate::Info) keeps the title and version. Setting both
    /// [`License::identifier`] and [`License::url`] makes
    /// [`generate`](crate::generate) return [`Error::License`](crate::Error::License),
    /// because `OpenAPI` 3.1 makes them mutually exclusive.
    ///
    /// ```
    /// use ruse::Router;
    /// use ruse_openapi::{Info, License, OpenAPI};
    ///
    /// let router = Router::new().annotate(OpenAPI::License(&License {
    ///     name: "Apache 2.0",
    ///     identifier: None,
    ///     url: Some("https://www.apache.org/licenses/LICENSE-2.0"),
    /// }));
    /// let spec = ruse_openapi::generate(&router, Info::new("Example", "1.0.0"))?;
    /// assert_eq!(spec.as_value()["info"]["license"]["name"], "Apache 2.0");
    /// # Ok::<(), ruse_openapi::Error>(())
    /// ```
    pub const fn License(value: &'static License) -> Annotation {
        Annotation::value::<keys::License, _>(value)
    }

    /// Sets the document's top-level `servers`.
    ///
    /// - **Router** passed to [`generate`](crate::generate) only. On any other
    ///   level it has no effect. An empty list is ignored.
    ///
    /// The array is kept by reference rather than copied, so nothing is
    /// allocated. A `const` or a `static` item works, and so does an inline
    /// array, which Rust promotes to `'static` at the call site:
    ///
    /// ```
    /// use ruse::Router;
    /// use ruse_openapi::{Info, OpenAPI, Server};
    ///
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
    /// # let _ = inline;
    ///
    /// let spec = ruse_openapi::generate(&Router::new().annotate(from_const), Info::new("Example", "1.0.0"))?;
    /// assert_eq!(
    ///     spec.as_value()["servers"],
    ///     serde_json::json!([{"url": "https://api.example.com", "description": "Production"}]),
    /// );
    /// # Ok::<(), ruse_openapi::Error>(())
    /// ```
    pub const fn Servers<const N: usize>(value: &'static [Server; N]) -> Annotation {
        Annotation::list::<keys::Servers, Server, N>(value)
    }

    /// Links to external documentation with an `externalDocs` object.
    ///
    /// - **Endpoint or endpoint default**: the operation's `externalDocs`.
    /// - **Group**: the group's tag `externalDocs`.
    /// - **Router** passed to [`generate`](crate::generate): the document's
    ///   `externalDocs`.
    ///
    /// ```
    /// use ruse::{Endpoint, Responses, Router, Input};
    /// use ruse_openapi::{ExternalDocs, Info, OpenAPI};
    ///
    /// const PING: Endpoint = Endpoint::get("ping", "/ping").annotate(OpenAPI::ExternalDocs(&ExternalDocs {
    ///     url: "https://example.com/docs/ping",
    ///     description: Some("How health checks work"),
    /// }));
    ///
    /// let router = Router::new().with(PING.handle(|_req| async { Ok(Responses::empty()) }));
    /// let spec = ruse_openapi::generate(&router, Info::new("Example", "1.0.0"))?;
    /// assert_eq!(
    ///     spec.as_value()["paths"]["/ping"]["get"]["externalDocs"]["url"],
    ///     "https://example.com/docs/ping",
    /// );
    /// # Ok::<(), ruse_openapi::Error>(())
    /// ```
    pub const fn ExternalDocs(value: &'static ExternalDocs) -> Annotation {
        Annotation::value::<keys::ExternalDocs, _>(value)
    }

    /// Adds components for types no endpoint references.
    ///
    /// - **Router** passed to [`generate`](crate::generate), any merged or
    ///   nested router, an endpoint or an endpoint default. Lists are
    ///   additive across all of them, and each type is added once. A group's
    ///   own [`Group::annotate`](ruse::Group::annotate) is not read.
    ///
    /// The schemas are added to `components.schemas` even though nothing in
    /// `paths` points at them, and so are the components they reference. This
    /// is useful for webhook or event payloads that clients need types for.
    /// An annotation on an [excluded](OpenAPI::Exclude) endpoint is not
    /// collected.
    ///
    /// Every entry has to be a named type, written with
    /// [`Schema::of`](ruse::Schema::of); an unnamed type such as `u32` makes
    /// [`generate`](crate::generate) return
    /// [`Error::UnsupportedType`](crate::Error::UnsupportedType). The slice is
    /// kept by reference rather than copied, so nothing is allocated. A
    /// `const` item works, and so does an inline one:
    /// [`Schema::of`](ruse::Schema::of) is a `const fn` call, which is not
    /// promoted on its own, so the inline form wraps it in a `const` block.
    ///
    /// ```
    /// use ruse::{Router, Schema, Input};
    /// use ruse_openapi::{Info, OpenAPI};
    ///
    /// #[derive(serde::Serialize, specta::Type)]
    /// struct UserCreated {
    ///     id: u32,
    /// }
    ///
    /// const SCHEMAS: &[Schema] = &[Schema::of::<UserCreated>()];
    ///
    /// let from_const = OpenAPI::AdditionalSchemas(SCHEMAS);
    /// let inline = OpenAPI::AdditionalSchemas(const { &[Schema::of::<UserCreated>()] });
    /// # let _ = inline;
    ///
    /// let spec = ruse_openapi::generate(&Router::new().annotate(from_const), Info::new("Example", "1.0.0"))?;
    /// assert!(spec.as_value()["components"]["schemas"]["UserCreated"].is_object());
    /// # Ok::<(), ruse_openapi::Error>(())
    /// ```
    pub const fn AdditionalSchemas(value: &'static [Schema]) -> Annotation {
        Annotation::schemas::<keys::AdditionalSchemas>(value)
    }

    /// Deep-merges a JSON object into the generated output.
    ///
    /// - **Endpoint or endpoint default**: merges into the operation object.
    ///   Overrides from every scope apply, from least to most specific.
    /// - **Group**: merges into the group's tag object.
    /// - **Router** passed to [`generate`](crate::generate): merges into the
    ///   whole document, after everything else has been generated.
    ///
    /// Use it for `OpenAPI` fields Ruse has no annotation for, such as
    /// `x-` extensions or `info.contact`. Keys in the object replace the
    /// generated ones; objects merge recursively, and arrays and scalars
    /// replace. Every `Override` at a scope applies, in annotation order.
    ///
    /// # Errors
    ///
    /// The string must be a JSON object, otherwise
    /// [`generate`](crate::generate) returns
    /// [`Error::Override`](crate::Error::Override).
    ///
    /// ```
    /// use ruse::{Endpoint, Responses, Router, Input};
    /// use ruse_openapi::{Info, OpenAPI};
    ///
    /// const PING: Endpoint = Endpoint::get("ping", "/ping")
    ///     .annotate(OpenAPI::Override(r#"{"x-internal": true}"#));
    ///
    /// let router = Router::new()
    ///     .annotate(OpenAPI::Override(r#"{"info": {"contact": {"name": "API team"}}}"#))
    ///     .with(PING.handle(|_req| async { Ok(Responses::empty()) }));
    /// let spec = ruse_openapi::generate(&router, Info::new("Example", "1.0.0"))?;
    /// let document = spec.as_value();
    /// assert_eq!(document["paths"]["/ping"]["get"]["x-internal"], true);
    /// assert_eq!(document["info"]["contact"]["name"], "API team");
    /// // Generated keys next to the overridden ones are kept.
    /// assert_eq!(document["info"]["title"], "Example");
    /// # Ok::<(), ruse_openapi::Error>(())
    /// ```
    pub const fn Override(value: &'static str) -> Annotation {
        Annotation::str::<keys::Override>(value)
    }

    /// Rewrites part of the generated output with a function.
    ///
    /// - **Endpoint or endpoint default**: receives the operation object.
    /// - **Group**: receives the group's tag object.
    /// - **Router** passed to [`generate`](crate::generate): receives the
    ///   whole document.
    ///
    /// It runs after every [`Override`](OpenAPI::Override) for the same
    /// object, so it sees the final overridden value. Every transform at a
    /// scope runs in annotation order; scopes run from least to most
    /// specific. Use it when a static [`Override`](OpenAPI::Override) is not
    /// enough, for example to edit every operation.
    ///
    /// ```
    /// use ruse::Router;
    /// use ruse_openapi::{Info, OpenAPI};
    ///
    /// fn add_contact(document: &mut serde_json::Value) {
    ///     document["info"]["contact"] = serde_json::json!({"email": "api@example.com"});
    /// }
    ///
    /// let router = Router::new().annotate(OpenAPI::Transform(add_contact));
    /// let spec = ruse_openapi::generate(&router, Info::new("Example", "1.0.0"))?;
    /// assert_eq!(spec.as_value()["info"]["contact"]["email"], "api@example.com");
    /// # Ok::<(), ruse_openapi::Error>(())
    /// ```
    pub const fn Transform(transform: fn(&mut serde_json::Value)) -> Annotation {
        Annotation::json_transform::<keys::Transform>(transform)
    }

    /// Marks the operation as deprecated, or explicitly not.
    ///
    /// - **Endpoint or endpoint default**: the operation's `deprecated`.
    ///
    /// The endpoint is still routed and served. `Deprecated(false)` on an
    /// endpoint overrides a group's `Deprecated(true)` default.
    ///
    /// ```
    /// use ruse::{Endpoint, Responses, Router, Input};
    /// use ruse_openapi::{Info, OpenAPI};
    ///
    /// const OLD: Endpoint = Endpoint::get("oldPing", "/v1/ping").annotate(OpenAPI::Deprecated(true));
    ///
    /// let router = Router::new().with(OLD.handle(|_req| async { Ok(Responses::empty()) }));
    /// let spec = ruse_openapi::generate(&router, Info::new("Example", "1.0.0"))?;
    /// assert_eq!(spec.as_value()["paths"]["/v1/ping"]["get"]["deprecated"], true);
    /// # Ok::<(), ruse_openapi::Error>(())
    /// ```
    pub const fn Deprecated(value: bool) -> Annotation {
        Annotation::bool::<keys::Deprecated>(value)
    }

    /// Adds tags to the operation.
    ///
    /// - **Endpoint or endpoint default**: appended to the operation's
    ///   `tags`.
    ///
    /// Tags are additive: the endpoint's group comes first, then every `Tags`
    /// annotation from the least to the most specific scope, and within a
    /// scope in annotation order. Duplicates are removed. To describe a tag,
    /// put it in a [`Group`](ruse::Group) and annotate the group with
    /// [`Description`](OpenAPI::Description); a tag only named here does not
    /// get an entry in the document's `tags` list.
    ///
    /// ```
    /// use ruse::{Endpoint, Responses, Router, Input};
    /// use ruse_openapi::{Info, OpenAPI};
    ///
    /// const PING: Endpoint = Endpoint::get("ping", "/ping")
    ///     .annotate(OpenAPI::Tags(&["health"]))
    ///     .annotate(OpenAPI::Tags(&["internal", "health"]));
    ///
    /// let router = Router::new().with(PING.handle(|_req| async { Ok(Responses::empty()) }));
    /// let spec = ruse_openapi::generate(&router, Info::new("Example", "1.0.0"))?;
    /// assert_eq!(
    ///     spec.as_value()["paths"]["/ping"]["get"]["tags"],
    ///     serde_json::json!(["health", "internal"]),
    /// );
    /// # Ok::<(), ruse_openapi::Error>(())
    /// ```
    pub const fn Tags(value: &'static [&'static str]) -> Annotation {
        Annotation::strs::<keys::Tags>(value)
    }

    /// Leaves the endpoint out of the generated document.
    ///
    /// - **Endpoint or endpoint default**: excludes the endpoint. On a group,
    ///   use [`Group::annotate_endpoints`](ruse::Group::annotate_endpoints);
    ///   on a merged or nested router, it excludes all of that router's
    ///   endpoints. An endpoint's own `Exclude(false)` includes it again.
    ///
    /// The endpoint is still validated, routed and served; it does not
    /// appear in `paths`. Its types are not collected either, so an excluded
    /// endpoint cannot affect the document's components, tags or security
    /// schemes. [`json_endpoint`](crate::json_endpoint) and the UI routers are
    /// excluded this way.
    ///
    /// ```
    /// use ruse::{Endpoint, Responses, Router, Input};
    /// use ruse_openapi::{Info, OpenAPI};
    ///
    /// const DEBUG: Endpoint = Endpoint::get("debug", "/debug").annotate(OpenAPI::Exclude(true));
    ///
    /// let router = Router::new().with(DEBUG.handle(|_req| async { Ok(Responses::empty()) }));
    /// let spec = ruse_openapi::generate(&router, Info::new("Example", "1.0.0"))?;
    /// assert!(spec.as_value()["paths"]["/debug"].is_null());
    /// # Ok::<(), ruse_openapi::Error>(())
    /// ```
    pub const fn Exclude(value: bool) -> Annotation {
        Annotation::bool::<keys::Exclude>(value)
    }
}

/// Returns an endpoint's [`OpenAPI::Summary`], if it has one.
///
/// This resolves the annotation through the endpoint's scopes, exactly as
/// [`generate`](crate::generate) documents it: the endpoint's own annotation,
/// a group's endpoint defaults, then merged or nested routers. It is the
/// supported way for another crate, such as
/// [`ruse-tracing`](https://docs.rs/ruse-tracing), to read an annotation whose
/// marker key is private to this crate.
///
/// ```
/// use ruse::{Endpoint, Responses, Input};
/// use ruse_openapi::OpenAPI;
///
/// const PING: Endpoint = Endpoint::get("ping", "/ping").annotate(OpenAPI::Summary("Check the API is up"));
///
/// let endpoint = PING.handle(|_req| async { Ok(Responses::empty()) });
/// assert_eq!(ruse_openapi::summary(&endpoint), Some("Check the API is up"));
/// ```
pub fn summary(endpoint: &ErasedEndpoint) -> Option<&'static str> {
    endpoint
        .annotation::<keys::Summary>()
        .and_then(Annotation::as_str)
}

/// The document's `info.license` object, set with [`OpenAPI::License`].
///
/// Construct one inline, which Rust promotes to `'static` when it is only
/// made of constants, or as a `const` item:
///
/// ```
/// use ruse_openapi::{License, OpenAPI};
///
/// const LICENSE: License = License {
///     name: "MIT",
///     identifier: Some("MIT"),
///     url: None,
/// };
///
/// let annotation = OpenAPI::License(&LICENSE);
/// # let _ = annotation;
/// ```
#[derive(Clone, Copy, Debug)]
pub struct License {
    /// The license name, required by `OpenAPI`.
    pub name: &'static str,
    /// An [SPDX](https://spdx.org/licenses/) identifier such as `"MIT"`.
    ///
    /// `identifier` and `url` are mutually exclusive in `OpenAPI` 3.1; set
    /// at most one, or [`generate`](crate::generate) returns
    /// [`Error::License`](crate::Error::License).
    pub identifier: Option<&'static str>,
    /// The URL of the license text.
    pub url: Option<&'static str>,
}

/// One entry of the document's `servers` list, set with
/// [`OpenAPI::Servers`].
///
/// Clients and documentation UIs send requests to these base URLs.
///
/// ```
/// use ruse_openapi::{OpenAPI, Server};
///
/// let annotation = OpenAPI::Servers(&[
///     Server { url: "https://api.example.com", description: Some("Production") },
///     Server { url: "http://localhost:3000", description: Some("Local") },
/// ]);
/// # let _ = annotation;
/// ```
#[derive(Clone, Copy, Debug)]
pub struct Server {
    /// The server's base URL. Operation paths are appended to it.
    pub url: &'static str,
    /// A description of the server.
    pub description: Option<&'static str>,
}

/// An `externalDocs` object, set with [`OpenAPI::ExternalDocs`].
///
/// Used on the router, a group or an endpoint; see
/// [`OpenAPI::ExternalDocs`] for what each one describes.
///
/// ```
/// use ruse_openapi::{ExternalDocs, OpenAPI};
///
/// let annotation = OpenAPI::ExternalDocs(&ExternalDocs {
///     url: "https://example.com/docs",
///     description: Some("The user guide"),
/// });
/// # let _ = annotation;
/// ```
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
