//! The endpoint that serves the document.

use std::sync::Arc;

use ruse::{Endpoint, ErasedEndpoint, Input, Request, Response, Responses};
use serde::Serialize;
use specta::Type;

use crate::{OpenAPI, Spec};

/// A response body that serializes the generated document unchanged.
#[derive(Serialize, Type)]
#[serde(transparent)]
struct JsonBody(serde_json::Value);

/// Serves `spec` as JSON at `path`.
///
/// Add the result to the router *after* [`generate`](crate::generate), so the
/// document endpoint is not part of the document itself. It is marked
/// [`OpenAPI::Exclude`] as well, so generating from a router that already has
/// it still leaves it out.
pub fn json_endpoint(path: &'static str, spec: Spec) -> ErasedEndpoint {
    let body = Arc::new(spec.into_value());

    Endpoint::get("ruseOpenAPISpec", path)
        .annotate(OpenAPI::Exclude(true))
        .responses((Response::ok::<JsonBody>(),))
        .handle(move |_request: Request<Input<()>>| {
            let body = Arc::clone(&body);
            async move { Ok(Responses::new(JsonBody((*body).clone()))) }
        })
}
