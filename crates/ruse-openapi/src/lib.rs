//! [`OpenAPI` 3.1](https://spec.openapis.org/oas/v3.1.0) documents generated
//! from [`ruse`](https://docs.rs/ruse) endpoint definitions.
//!
//! A Ruse endpoint's type already declares its path, query, headers, payload,
//! responses, errors, middleware and security. [`generate`] validates a
//! [`Router`](ruse::Router) and turns exactly that metadata into an `OpenAPI`
//! document, so the document cannot drift from what the router serves.
//! Schemas come from each type's [`specta`](https://docs.rs/specta)
//! definition, with its [`serde`](https://serde.rs) attributes applied.
//!
//! The pieces:
//!
//! - [`generate`] builds a [`Spec`] from a router and an [`Info`] (title and
//!   version).
//! - [`OpenAPI`] holds the annotations that add summaries, descriptions, tags,
//!   servers, a license and raw overrides to the document.
//! - [`json_endpoint`] serves a [`Spec`] from the same router.
//! - [`scalar`](https://docs.rs/ruse-openapi/latest/ruse_openapi/scalar/) and [`swagger`](https://docs.rs/ruse-openapi/latest/ruse_openapi/swagger/) serve interactive documentation pages,
//!   behind the [feature flags](#feature-flags).
//! - [`Error`] is every way generation can fail.
//!
//! # Generating a document
//!
//! Define endpoints as usual, attach [`OpenAPI`] annotations, add them to a
//! router and call [`generate`]. The result is plain JSON:
//!
//! ```
//! use ruse::{Endpoint, ErasedEndpoint, Responses, Router, response, Input};
//! use ruse_openapi::{Info, OpenAPI};
//! use serde::{Deserialize, Serialize};
//! use specta::Type;
//!
//! #[derive(Deserialize, Type)]
//! struct UserPath {
//!     id: u32,
//! }
//!
//! #[derive(Serialize, Type)]
//! struct User {
//!     id: u32,
//!     name: String,
//! }
//!
//! const GET_USER: Endpoint<Input<UserPath>, response::Ok<User>> =
//!     Endpoint::get("getUser", "/users/:id")
//!         .annotate(OpenAPI::Summary("Fetch a user by id"))
//!         .annotate(OpenAPI::Tags(&["users"]));
//!
//! fn get_user() -> ErasedEndpoint {
//!     GET_USER.handle(|req| async move {
//!         Ok(Responses::new(User { id: req.path.id, name: "Ferris".into() }))
//!     })
//! }
//!
//! let router = Router::new().with(get_user());
//! let spec = ruse_openapi::generate(&router, Info::new("Users API", "1.0.0"))?;
//!
//! let document = spec.as_value();
//! assert_eq!(document["openapi"], "3.1.0");
//! assert_eq!(document["info"]["title"], "Users API");
//!
//! // `:id` becomes `{id}`, and the identifier becomes the `operationId`.
//! let operation = &document["paths"]["/users/{id}"]["get"];
//! assert_eq!(operation["operationId"], "getUser");
//! assert_eq!(operation["summary"], "Fetch a user by id");
//! assert_eq!(operation["tags"], serde_json::json!(["users"]));
//! assert_eq!(
//!     operation["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
//!     "#/components/schemas/User",
//! );
//! assert!(document["components"]["schemas"]["User"].is_object());
//! # Ok::<(), ruse_openapi::Error>(())
//! ```
//!
//! Besides the declared responses, every operation documents the responses
//! the runtime itself can send, such as `400` with the `DecodeError`
//! component when the request does not decode, `415` for an unsupported
//! `Content-Type` and `413` for an oversized payload, wherever the endpoint
//! can produce them. Middleware errors and security requirements are part of
//! the endpoint's type, so they are documented too.
//!
//! Endpoints marked [`OpenAPI::Exclude(true)`](OpenAPI::Exclude) are still
//! routed but left out of the document.
//!
//! # Document metadata
//!
//! [`Info`] carries only the required `info.title` and `info.version`. The
//! rest of the document's top level comes from annotations on the router
//! passed to [`generate`], with [`Router::annotate`](ruse::Router::annotate):
//!
//! ```
//! use ruse::Router;
//! use ruse_openapi::{ExternalDocs, Info, License, OpenAPI, Server};
//!
//! fn add_contact(document: &mut serde_json::Value) {
//!     document["info"]["contact"] = serde_json::json!({"email": "api@example.com"});
//! }
//!
//! let router = Router::new()
//!     .annotate(OpenAPI::Summary("The example API"))
//!     .annotate(OpenAPI::Description("Manages users."))
//!     .annotate(OpenAPI::License(&License {
//!         name: "MIT",
//!         identifier: Some("MIT"),
//!         url: None,
//!     }))
//!     .annotate(OpenAPI::Servers(&[Server {
//!         url: "https://api.example.com",
//!         description: Some("Production"),
//!     }]))
//!     .annotate(OpenAPI::ExternalDocs(&ExternalDocs {
//!         url: "https://example.com/docs",
//!         description: None,
//!     }))
//!     // There is no `Contact` type: fields without a typed annotation are
//!     // added with `Transform` or `Override`.
//!     .annotate(OpenAPI::Transform(add_contact));
//!
//! let spec = ruse_openapi::generate(&router, Info::new("Example", "1.0.0"))?;
//! let document = spec.as_value();
//! assert_eq!(document["info"]["summary"], "The example API");
//! assert_eq!(document["info"]["description"], "Manages users.");
//! assert_eq!(document["info"]["license"]["identifier"], "MIT");
//! assert_eq!(document["info"]["contact"]["email"], "api@example.com");
//! assert_eq!(document["servers"][0]["url"], "https://api.example.com");
//! assert_eq!(document["externalDocs"]["url"], "https://example.com/docs");
//! # Ok::<(), ruse_openapi::Error>(())
//! ```
//!
//! Only the router passed to [`generate`] fills the document's top level. A
//! router that is merged or nested into it becomes a scope for its own
//! endpoints instead, like a group's endpoint defaults.
//!
//! # Where each annotation applies
//!
//! [`OpenAPI`]'s constructors return ordinary [`ruse::Annotation`] values.
//! They can be attached at five levels, and each annotation only has an
//! effect at some of them; at any other level it is ignored without an
//! error.
//!
//! | Level | Attached with | Meaningful annotations |
//! | --- | --- | --- |
//! | Endpoint (operation) | [`Endpoint::annotate`](ruse::Endpoint::annotate) | `Summary`, `Description`, `Tags`, `Deprecated`, `Exclude`, `ExternalDocs`, `Override`, `Transform`, `AdditionalSchemas` |
//! | Endpoint default | [`Group::annotate_endpoints`](ruse::Group::annotate_endpoints), or `annotate` on a merged or nested router | the same as an endpoint; the endpoint's own annotation wins |
//! | Group (tag) | [`Group::annotate`](ruse::Group::annotate) | `Description`, `ExternalDocs`, `Override`, `Transform` (all on the tag object) |
//! | Payload | [`Payload::annotate`](ruse::Payload::annotate) | `Description` (the `requestBody` description) |
//! | Response | [`Response::annotate`](ruse::Response::annotate) | `Description` (the response description, `"Success"` by default) |
//! | Router (document) | [`Router::annotate`](ruse::Router::annotate) on the router passed to [`generate`] | `Summary`, `Description`, `License`, `Servers`, `ExternalDocs`, `Override`, `Transform`, `AdditionalSchemas` |
//!
//! [`OpenAPI`] documents each annotation's meaning per level. Two rules are
//! easy to miss:
//!
//! - A group's own [`Group::annotate`](ruse::Group::annotate) describes the
//!   group's tag, not its endpoints. Use
//!   [`Group::annotate_endpoints`](ruse::Group::annotate_endpoints) for a
//!   default such as `Deprecated(true)` or `Exclude(true)` on every endpoint.
//! - An annotation on the router passed to [`generate`] describes the
//!   document, not that router's endpoints.
//!
//! # Groups and tags
//!
//! Every [`Group`](ruse::Group) becomes a tag named after its
//! [`GroupDef::ID`](ruse::GroupDef::ID), listed in the document's `tags` in
//! the order groups first appear. Its endpoints get the tag first, followed
//! by any [`OpenAPI::Tags`]. Unless the group is
//! [`TOP_LEVEL`](ruse::GroupDef::TOP_LEVEL), its operation ids are prefixed
//! with the group id, so `get` in the `users` group is `users.get`.
//!
//! ```
//! use ruse::{Endpoint, Group, GroupDef, Handled, Responses, Router, Input};
//! use ruse_openapi::{Info, OpenAPI};
//!
//! struct Users;
//! impl GroupDef for Users {
//!     const ID: &'static str = "users";
//!     const PREFIX: Option<&'static str> = Some("/users");
//!     type Api = ();
//!     type Middleware = ();
//! }
//!
//! const LIST: Endpoint<Input, (), (), Users> = Endpoint::get("list", "/");
//!
//! fn list() -> Handled<Users> {
//!     LIST.handle(|_req| async { Ok(Responses::empty()) })
//! }
//!
//! let users = Group::<Users>::new()
//!     .annotate(OpenAPI::Description("User management")) // the tag
//!     .annotate_endpoints(OpenAPI::Deprecated(true)) // every endpoint
//!     .with(list());
//!
//! let spec = ruse_openapi::generate(&Router::new().group(users), Info::new("Users", "1.0.0"))?;
//! let document = spec.as_value();
//! assert_eq!(
//!     document["tags"],
//!     serde_json::json!([{"name": "users", "description": "User management"}]),
//! );
//! let operation = &document["paths"]["/users"]["get"];
//! assert_eq!(operation["operationId"], "users.list");
//! assert_eq!(operation["tags"], serde_json::json!(["users"]));
//! assert_eq!(operation["deprecated"], true);
//! # Ok::<(), ruse_openapi::Error>(())
//! ```
//!
//! # Schemas and component names
//!
//! Every named type (a struct or enum deriving
//! [`specta::Type`](https://docs.rs/specta/latest/specta/trait.Type.html))
//! becomes an entry in `components.schemas`, named after the type, and is
//! referenced with `$ref`. Primitives, `Option`, `Vec` and other unnamed
//! types are rendered inline. A field's doc comment becomes its schema
//! `description`, and a path, query or header field's doc comment becomes the
//! parameter's `description`. A generic type is named after its arguments,
//! so `Page<User>` and `Page<String>` are separate components.
//!
//! Request parts and payloads are documented with the shape serde
//! *deserializes*, and responses with the shape it *serializes*. When a
//! type's two shapes differ (for example because of
//! `#[serde(skip_serializing_if)]`) and both are used, the type appears as
//! two components, `<Name>_Serialize` and `<Name>_Deserialize`. If only one
//! direction is used, the component keeps the plain name.
//!
//! Component names are global, so two different types with the same name
//! (for example `api::User` and `db::User`) make [`generate`] fail with
//! [`Error::DuplicateSchemaName`]. Rename one of them, for example with
//! `#[specta(rename = "DbUser")]`.
//!
//! Types that no endpoint references are left out. List them with
//! [`OpenAPI::AdditionalSchemas`] to document them anyway, for example
//! webhook payloads.
//!
//! # Security schemes
//!
//! Security is declared on middleware, not with annotations. Each scheme in a
//! [`Middleware`](ruse::Middleware)'s `Security` type, such as
//! [`Bearer`](ruse::security::Bearer), [`Basic`](ruse::security::Basic),
//! [`ApiKey`](ruse::security::ApiKey), [`OAuth2`](ruse::security::OAuth2) or
//! [`OpenIdConnect`](ruse::security::OpenIdConnect), becomes an entry in
//! `components.securitySchemes`, keyed by its
//! [`Name::NAME`](ruse::security::Name::NAME). Every operation behind that
//! middleware gets a `security` requirement: any one scheme of a middleware
//! satisfies it, and every security middleware in the endpoint's stack has to
//! be satisfied. Two schemes with the same name but different definitions
//! make [`generate`] fail with [`Error::ConflictingSecurityScheme`].
//!
//! ```
//! use ruse::{
//!     Endpoint, Group, GroupDef, Handled, Middleware, Responses, Router, errors, response, security::{AuthCx, AuthResult, Bearer, CredentialOf, Name, SecurityLayer}, Input,
//! };
//! use ruse_openapi::Info;
//!
//! struct SessionToken;
//! impl Name for SessionToken {
//!     const NAME: &'static str = "session";
//!     const DESCRIPTION: Option<&'static str> = Some("A token from `POST /login`");
//! }
//!
//! struct SessionAuth;
//! impl Middleware for SessionAuth {
//!     type Provides = ();
//!     type Requires = ();
//!     type Errors = response::Of<errors::Unauthorized>;
//!     type Security = (Bearer<SessionToken>,);
//! }
//!
//! # struct SessionLayer;
//! # impl SecurityLayer for SessionLayer {
//! #     type Middleware = SessionAuth;
//! #     async fn authenticate(
//! #         &self,
//! #         _token: CredentialOf<SessionAuth>,
//! #         _cx: &mut AuthCx<'_, SessionAuth>,
//! #     ) -> AuthResult<SessionAuth> {
//! #         Ok(())
//! #     }
//! # }
//! struct Account;
//! impl GroupDef for Account {
//!     const ID: &'static str = "account";
//!     type Api = ();
//!     type Middleware = (SessionAuth,);
//! }
//!
//! const ME: Endpoint<Input, response::NoContent, (), Account> = Endpoint::get("me", "/me");
//!
//! fn me() -> Handled<Account> {
//!     ME.handle(|_req| async { Ok(Responses::new(())) })
//! }
//!
//! let router = Router::new().group(Group::<Account>::new().middleware(SessionLayer).with(me()));
//! let spec = ruse_openapi::generate(&router, Info::new("Account", "1.0.0"))?;
//! let document = spec.as_value();
//! assert_eq!(
//!     document["components"]["securitySchemes"]["session"],
//!     serde_json::json!({
//!         "type": "http",
//!         "scheme": "bearer",
//!         "description": "A token from `POST /login`",
//!     }),
//! );
//! let operation = &document["paths"]["/me"]["get"];
//! assert_eq!(operation["security"], serde_json::json!([{"session": []}]));
//! // The middleware's error is documented too.
//! assert!(operation["responses"]["401"].is_object());
//! # Ok::<(), ruse_openapi::Error>(())
//! ```
//!
//! # Serving the document
//!
//! [`json_endpoint`] serves a [`Spec`] as JSON. Add it *after* calling
//! [`generate`], so the document does not describe its own endpoint:
//!
//! ```
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() {
//! use ruse::{Endpoint, Responses, Router, Input};
//! use ruse_openapi::Info;
//!
//! let router = Router::new()
//!     .with(Endpoint::<Input>::get("health", "/health").handle(|_req| async { Ok(Responses::empty()) }));
//! let spec = ruse_openapi::generate(&router, Info::new("Health", "1.0.0")).unwrap();
//! let router = router.with(ruse_openapi::json_endpoint("/openapi.json", spec));
//!
//! let request = http::Request::get("/openapi.json").body(ruse::Body::empty()).unwrap();
//! let response = router.handle(request).await;
//! assert_eq!(response.status(), http::StatusCode::OK);
//! # }
//! ```
//!
//! # Documentation UIs
//!
//! The [`scalar`](https://docs.rs/ruse-openapi/latest/ruse_openapi/scalar/) module serves the [Scalar](https://scalar.com) API
//! reference and the [`swagger`](https://docs.rs/ruse-openapi/latest/ruse_openapi/swagger/) module serves
//! [Swagger UI](https://swagger.io/tools/swagger-ui/). Both read the document
//! from the URL [`json_endpoint`] serves it at, and each `docs` function
//! returns a [`Router`](ruse::Router) to [`merge`](ruse::Router::merge):
//!
//! ```
//! # #[cfg(all(
//! #     any(feature = "scalar-bundled", feature = "scalar-cdn"),
//! #     any(feature = "swagger-bundled", feature = "swagger-cdn"),
//! # ))] {
//! # use ruse::{Endpoint, Responses, Router, Input};
//! # let router = Router::new()
//! #     .with(Endpoint::<Input>::get("health", "/health").handle(|_req| async { Ok(Responses::empty()) }));
//! let spec = ruse_openapi::generate(&router, ruse_openapi::Info::new("Health", "1.0.0")).unwrap();
//! let router = router
//!     .with(ruse_openapi::json_endpoint("/openapi.json", spec))
//!     .merge(ruse_openapi::scalar::docs("/docs", "/openapi.json"))
//!     .merge(ruse_openapi::swagger::docs("/swagger", "/openapi.json"));
//! router.validate().unwrap();
//! # }
//! ```
//!
//! The pages and their assets are marked [`OpenAPI::Exclude`], so generating
//! a document from a router that already serves them leaves them out.
//!
//! # Feature flags
//!
//! No feature is enabled by default. Each UI has a bundled and a CDN variant;
//! enabling either one adds its module.
//!
//! | Feature | Adds | Assets |
//! | --- | --- | --- |
//! | `scalar-bundled` | [`scalar`](https://docs.rs/ruse-openapi/latest/ruse_openapi/scalar/) | The pinned Scalar bundle is compiled into the binary Brotli-compressed and served from `{path}/scalar.js`. Works offline. Enables `ruse-static/brotli`. |
//! | `scalar-cdn` | [`scalar`](https://docs.rs/ruse-openapi/latest/ruse_openapi/scalar/) | The page loads the pinned bundle from jsDelivr with a SHA-384 subresource integrity hash. Nothing is compiled in. |
//! | `swagger-bundled` | [`swagger`](https://docs.rs/ruse-openapi/latest/ruse_openapi/swagger/) | The pinned Swagger UI script and stylesheet are compiled in Brotli-compressed and served from `{path}/swagger-ui.js` and `{path}/swagger-ui.css`. Works offline. Enables `ruse-static/brotli`. |
//! | `swagger-cdn` | [`swagger`](https://docs.rs/ruse-openapi/latest/ruse_openapi/swagger/) | The page loads the pinned assets from jsDelivr with SHA-384 integrity hashes. Nothing is compiled in. |
//!
//! When both variants of one UI are enabled, for example by two crates in the
//! same build, the CDN variant takes precedence and the bundle is not
//! compiled in. Bundled assets are served with an immutable cache header and
//! a versioned URL; the pages themselves are revalidated with an `ETag` on
//! every request.
//!
//! Bundled assets are stored Brotli-compressed, about a quarter of their
//! original size. Browsers that accept `br` get those bytes as they are;
//! other clients get the assets decompressed in memory, once per process, on
//! their first request. This is why the bundled features enable
//! `ruse-static`'s `brotli` feature (and its `brotli-decompressor`
//! dependency); the CDN features add neither.
//!
//! ```toml
//! [dependencies]
//! ruse-openapi = { version = "0.2", features = ["scalar-bundled"] }
//! ```
//!
//! # Writing the document to a file
//!
//! [`Spec`] implements [`serde::Serialize`](https://docs.rs/serde/latest/serde/trait.Serialize.html),
//! so a test, a build step or a small binary can write it to disk for tools
//! that read a file, or to commit it and review changes to the API:
//!
//! ```
//! # use ruse::{Endpoint, Responses, Router, Input};
//! # fn router() -> Router {
//! #     Router::new()
//! #         .with(Endpoint::<Input>::get("health", "/health").handle(|_req| async { Ok(Responses::empty()) }))
//! # }
//! # let dir = std::env::temp_dir().join(format!("ruse-openapi-doc-{}", std::process::id()));
//! # std::fs::create_dir_all(&dir).unwrap();
//! # let path = dir.join("openapi.json");
//! let spec = ruse_openapi::generate(&router(), ruse_openapi::Info::new("My API", "1.0.0"))
//!     .expect("the router is valid");
//! let json = serde_json::to_vec_pretty(&spec).expect("a Spec is always serializable");
//! std::fs::write(&path, json).expect("write openapi.json");
//! # let written: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
//! # assert_eq!(&written, spec.as_value());
//! # std::fs::remove_dir_all(&dir).unwrap();
//! ```
//!
//! # TypeScript clients
//!
//! Ruse does not ship its own TypeScript generator. Any `OpenAPI` 3.1
//! generator turns the document into a typed client; the
//! [TypeScript guide](https://github.com/specta-rs/ruse/blob/main/docs/typescript.md)
//! walks through it with Hey API. Each endpoint's identifier becomes the
//! `operationId`, which generators use to name the client functions.
//!
//! # Errors
//!
//! [`generate`] returns an [`Error`] rather than a document that would be
//! wrong: an invalid router, two types with the same component name, two
//! endpoints documenting the same path and method, conflicting security
//! schemes, an invalid [`License`] or `Override`, or a type that JSON Schema
//! cannot represent. See [`Error`] for each case.
#![forbid(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![doc(
    html_logo_url = "https://github.com/specta-rs/ruse/raw/main/assets/logo-light.svg",
    html_favicon_url = "https://github.com/specta-rs/ruse/raw/main/assets/logo-light.svg"
)]

mod annotations;
mod endpoint;
mod error;
mod generate;
#[cfg(any(feature = "scalar-bundled", feature = "scalar-cdn"))]
#[cfg_attr(
    docsrs,
    doc(cfg(any(feature = "scalar-bundled", feature = "scalar-cdn")))
)]
pub mod scalar;
mod schema;
mod spec;
#[cfg(any(feature = "swagger-bundled", feature = "swagger-cdn"))]
#[cfg_attr(
    docsrs,
    doc(cfg(any(feature = "swagger-bundled", feature = "swagger-cdn")))
)]
pub mod swagger;
#[cfg(any(
    feature = "scalar-bundled",
    feature = "scalar-cdn",
    feature = "swagger-bundled",
    feature = "swagger-cdn"
))]
mod ui;

pub use annotations::{ExternalDocs, License, OpenAPI, Server, summary};
pub use endpoint::json_endpoint;
pub use error::Error;
pub use generate::{Info, generate};
pub use spec::Spec;
