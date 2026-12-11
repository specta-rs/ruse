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
//! Document metadata is attached to endpoints with the [`OpenAPI`] annotations,
//! which are ordinary [`ruse::Annotation`] values built in `const` endpoint
//! definitions.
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
#![forbid(unsafe_code)]

mod annotations;
mod endpoint;
mod error;
mod generate;
#[cfg(any(feature = "scalar-bundled", feature = "scalar-cdn"))]
pub mod scalar;
mod schema;
mod spec;

pub use annotations::OpenAPI;
pub use endpoint::json_endpoint;
pub use error::Error;
pub use generate::{Info, generate};
pub use spec::Spec;
