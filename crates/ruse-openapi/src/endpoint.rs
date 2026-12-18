//! The endpoint that serves the document.

use std::sync::Arc;

use ruse::{Endpoint, ErasedEndpoint, Input, Response, Responses, WithHeaders, response};
use serde_json::Value;

use ruse_static::conditional::{self, ConditionalHeaders, EntityHeaders};

use crate::{OpenAPI, Spec};

type JsonEndpointApi = Endpoint<
    Input<(), (), ConditionalHeaders>,
    (
        response::Ok<Value, EntityHeaders>,
        response::NotModified<(), EntityHeaders>,
    ),
>;

/// Builds a `GET` endpoint that serves `spec` as JSON at `path`.
///
/// Add the result to the router with [`Router::with`](ruse::Router::with)
/// *after* [`generate`](crate::generate), so the document endpoint is not
/// part of the document itself. It is marked [`OpenAPI::Exclude`] as well,
/// so generating again from a router that already has it still leaves it
/// out. Point `scalar::docs`, `swagger::docs` or a client generator at the
/// same `path`.
///
/// The endpoint's operation id is `ruseOpenAPISpec`, so a router can only
/// serve one document this way; a second one fails validation with a
/// duplicate identifier. The response is `200 OK` with
/// `Content-Type: application/json`, `Cache-Control: no-cache` and an
/// `ETag`. A request whose `If-None-Match` matches the `ETag` gets
/// `304 Not Modified` with an empty body, so clients that already have the
/// document do not download it again. Every repeated `If-None-Match` field
/// line is checked, because RFC 9110 combines them into one list.
///
/// `path` follows the usual route rules; an invalid one is reported when the
/// router is validated.
///
/// # Examples
///
/// ```
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// use ruse::{Endpoint, Responses, Router, Input};
/// use ruse_openapi::Info;
///
/// let router = Router::new()
///     .with(Endpoint::<Input>::get("health", "/health").handle(|_req| async { Ok(Responses::empty()) }));
/// let spec = ruse_openapi::generate(&router, Info::new("Health", "1.0.0")).unwrap();
/// let router = router.with(ruse_openapi::json_endpoint("/openapi.json", spec.clone()));
///
/// let request = http::Request::get("/openapi.json").body(ruse::Body::empty()).unwrap();
/// let response = router.handle(request).await;
/// assert_eq!(response.status(), http::StatusCode::OK);
/// let etag = response.headers()["etag"].clone();
/// let body = response.into_body().collect().await.unwrap();
/// let served: serde_json::Value = serde_json::from_slice(&body).unwrap();
/// assert_eq!(&served, spec.as_value());
///
/// // A client that already has this version gets `304 Not Modified`.
/// let request = http::Request::get("/openapi.json")
///     .header("if-none-match", etag)
///     .body(ruse::Body::empty())
///     .unwrap();
/// assert_eq!(router.handle(request).await.status(), http::StatusCode::NOT_MODIFIED);
///
/// // Generating again still leaves the document endpoint out.
/// let again = ruse_openapi::generate(&router, Info::new("Health", "1.0.0")).unwrap();
/// assert!(again.as_value()["paths"]["/openapi.json"].is_null());
/// # }
/// ```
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
