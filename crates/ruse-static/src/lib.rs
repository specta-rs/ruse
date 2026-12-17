//! Static asset serving for Ruse.
//!
//! [`StaticAssets`] serves a built frontend from disk (for development) or from
//! bytes embedded in the binary (for release builds). It handles `GET` and
//! `HEAD`, MIME types, index files, traversal protection, strong `ETag`
//! revalidation, cache tiers and a client-side route fallback.
//!
//! The shared conditional-GET types are also used by `ruse-openapi` for its
//! documentation endpoints.
#![forbid(unsafe_code)]

pub mod conditional;
mod static_assets;

pub use conditional::{ConditionalHeaders, EntityHeaders, etag};
pub use static_assets::{EmbeddedFile, StaticAssets};
