//! The endpoint that serves the document.

use std::{fmt::Write, sync::Arc};

use ruse::{Endpoint, ErasedEndpoint, Headers, Response, Responses, WithHeaders, response};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use specta::Type;

use crate::{OpenAPI, Spec};

type JsonEndpointApi = Endpoint<
    Headers<ConditionalHeaders>,
    (
        response::Ok<Value, EntityHeaders>,
        response::NotModified<(), EntityHeaders>,
    ),
>;

/// The request header used to revalidate a cached document.
#[derive(Deserialize, Type)]
struct ConditionalHeaders {
    /// Every `If-None-Match` field line.
    ///
    /// RFC 9110 combines repeated field lines into one comma-separated list,
    /// which is why this is a list rather than one string.
    #[serde(rename = "if-none-match")]
    if_none_match: Option<Vec<String>>,
}

/// The headers every document response carries.
#[derive(Serialize, Type)]
struct EntityHeaders {
    etag: String,
}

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
    let etag = Arc::new(format!("\"{}\"", hex(&Sha256::digest(&encoded))));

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
                let headers = EntityHeaders {
                    etag: (*etag).clone(),
                };
                let matches = request
                    .headers
                    .if_none_match
                    .as_deref()
                    .is_some_and(|values| {
                        values
                            .iter()
                            .any(|value| etag_matches(value, etag.as_str()))
                    });
                if matches {
                    return Ok(Responses::new(WithHeaders((), headers)));
                }
                Ok(Responses::new(WithHeaders((*body).clone(), headers)))
            }
        })
}

/// Whether an `If-None-Match` value matches the current strong `ETag`.
fn etag_matches(if_none_match: &str, etag: &str) -> bool {
    if_none_match.split(',').any(|candidate| {
        let candidate = candidate.trim();
        candidate == "*" || candidate.strip_prefix("W/").unwrap_or(candidate) == etag
    })
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(&mut out, "{byte:02x}").expect("writing to a String cannot fail");
    }
    out
}
