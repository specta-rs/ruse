//! The endpoint that serves the document.

use std::sync::Arc;

use ruse::{Endpoint, ErasedEndpoint, Headers, Response, Responses, WithHeaders, response};
use serde_json::Value;

use ruse_static::conditional::{self, ConditionalHeaders, EntityHeaders};

use crate::{OpenAPI, Spec};

type JsonEndpointApi = Endpoint<
    Headers<ConditionalHeaders>,
    (
        response::Ok<Value, EntityHeaders>,
        response::NotModified<(), EntityHeaders>,
    ),
>;

/// Serves `spec` as JSON at `path`.
///
/// Add the result to the router *after* [`generate`](crate::generate), so the
/// document endpoint is not part of the document itself. It is marked
/// [`OpenAPI::Exclude`] as well, so generating from a router that already has
/// it still leaves it out.
///
/// The response carries an `ETag`. A request whose `If-None-Match` matches it
/// gets `304 Not Modified` with an empty body, so clients that already have the
/// document do not download it again. Every repeated `If-None-Match` field line
/// is checked, because RFC 9110 combines them into one list.
pub fn json_endpoint(path: &'static str, spec: Spec) -> ErasedEndpoint {
    let body = Arc::new(spec.into_value());
    let encoded = serde_json::to_vec(body.as_ref()).expect("a Spec is always serializable");
    let etag = Arc::new(conditional::etag(&encoded));

    JsonEndpointApi::get("ruseOpenAPISpec", path)
        .annotate(OpenAPI::Exclude(true))
        .responses((
            Response::new().header("cache-control", "no-cache"),
            Response::new().header("cache-control", "no-cache"),
        ))
        .handle(move |request| {
            let body = Arc::clone(&body);
            let etag = Arc::clone(&etag);
            async move {
                let headers = EntityHeaders::new((*etag).clone());
                if headers.matches(&request.headers) {
                    return Ok(Responses::new(WithHeaders((), headers)));
                }
                Ok(Responses::new(WithHeaders((*body).clone(), headers)))
            }
        })
}
