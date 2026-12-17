//! `OpenAPI` 3.1 documents generated from [`ruse`](https://crates.io/crates/ruse)
//! endpoint definitions.
//!
//! [`generate`] validates a [`Router`](ruse::Router) and turns exactly the
//! endpoint metadata it routed on into an `OpenAPI` document, so the document
//! cannot drift from the implementation.
//!
//! [`json_endpoint`] serves the generated document from the same router:
//!
//! ```no_run
//! # use ruse::Router;
//! # fn run(router: Router) {
//! let spec = ruse_openapi::generate(&router, ruse_openapi::Info::new("Basic", "0.1.0")).unwrap();
//! let router = router.with(ruse_openapi::json_endpoint("/openapi.json", spec));
//! # }
//! ```
//!
//! Document metadata is attached with the [`OpenAPI`] annotations, which are
//! ordinary [`ruse::Annotation`] values. Endpoint, payload and response
//! annotations are built in `const` endpoint definitions; router annotations
//! ([`Router::annotate`](ruse::Router::annotate)) fill the document's
//! `info`, `servers` and `externalDocs`, add unused components and can
//! [`Override`](OpenAPI::Override) or [`Transform`](OpenAPI::Transform) any
//! part of the output. Only the top router's annotations reach the document
//! metadata, except [`AdditionalSchemas`](OpenAPI::AdditionalSchemas), whose
//! lists are additive across merged and nested routers.
//!
//! # Scalar UI
//!
//! The `scalar-bundled` and `scalar-cdn` features add the `scalar` module, which serves
//! the Scalar API reference. `scalar-bundled` compiles the pinned browser
//! bundle into the binary; `scalar-cdn` loads it from jsDelivr with a pinned
//! URL and a SHA-384 subresource integrity hash. When both are enabled,
//! `scalar-cdn` takes precedence and the bundle is not compiled in.
//!
//! ```toml
//! [dependencies]
//! ruse-openapi = { version = "0.1.0", features = ["scalar-bundled"] }
//! ```
//!
//! # Swagger UI
//!
//! The `swagger-bundled` and `swagger-cdn` features add the [`swagger`]
//! module, which serves Swagger UI with the same bundled, CDN, pinning and
//! integrity rules as Scalar.
#![forbid(unsafe_code)]

mod annotations;
mod conditional;
mod endpoint;
mod error;
mod generate;
#[cfg(any(feature = "scalar-bundled", feature = "scalar-cdn"))]
pub mod scalar;
mod schema;
mod spec;
#[cfg(any(feature = "swagger-bundled", feature = "swagger-cdn"))]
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
