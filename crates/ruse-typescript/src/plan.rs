//! Turning endpoints into a plan the client generator can render.

use std::collections::BTreeSet;

use ruse::{
    BodyKind, BodyMeta, DecodeErrorResponse, ErasedEndpoint, Format, MediaType, Method, Router,
    Schema,
};

use crate::Error;

/// One endpoint that becomes a client method.
pub(crate) struct EndpointPlan {
    /// The method's key in its group object.
    pub(crate) id: String,
    /// The group the method lives in, or `None` for the client's root.
    pub(crate) namespace: Option<String>,
    /// The identifier the router uses, for documentation comments.
    pub(crate) operation_id: String,
    /// The HTTP method.
    pub(crate) method: Method,
    /// The full route pattern, including every prefix.
    pub(crate) path: String,
    /// The path parameters' type.
    pub(crate) path_schema: Option<Schema>,
    /// The query parameters' type.
    pub(crate) query_schema: Option<Schema>,
    /// The typed request headers' type.
    pub(crate) headers_schema: Option<Schema>,
    /// The request body, if the endpoint takes one.
    pub(crate) payload: Option<PayloadPlan>,
    /// The declared success responses.
    pub(crate) responses: Vec<ResponsePlan>,
    /// The declared errors.
    pub(crate) errors: Vec<ResponsePlan>,
    /// The response for a request that can't be decoded.
    pub(crate) decode_error: DecodeErrorPlan,
}

/// How a payload is sent.
pub(crate) struct PayloadPlan {
    /// The handler-side value.
    pub(crate) value: BodyValue,
    /// How the first media type encodes it.
    pub(crate) encoding: Encoding,
    /// The content type the request is sent with.
    pub(crate) content_type: &'static str,
}

/// One declared response or error.
pub(crate) struct ResponsePlan {
    /// The status code.
    pub(crate) status: u16,
    /// The body, or `None` when the response is bodyless.
    pub(crate) value: Option<BodyValue>,
    /// Every media type the body may be sent as.
    pub(crate) media: Vec<(&'static str, Encoding)>,
    /// The typed response headers.
    pub(crate) headers: Option<Schema>,
}

/// What a body's handler-side value is.
#[derive(Clone, Copy)]
pub(crate) enum BodyValue {
    /// A structured value, rendered from `specta`.
    Structured(Schema),
    /// A `String` body.
    Text,
    /// A `Uint8Array` body.
    Binary,
}

/// How a body's bytes are encoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Encoding {
    /// JSON.
    Json,
    /// `application/x-www-form-urlencoded`.
    Form,
    /// Text.
    Text,
    /// Opaque bytes.
    Binary,
}

impl Encoding {
    /// The name the generated decoder switches on.
    pub(crate) const fn kind(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Form => "form",
            Self::Text => "text",
            Self::Binary => "binary",
        }
    }
}

/// The response for a request that can't be decoded.
pub(crate) enum DecodeErrorPlan {
    /// The default `400 DecodeError`.
    Default,
    /// A replacement declared with `on_decode_error`.
    Replacement {
        /// The replacement's status.
        status: u16,
        /// The replacement's body, or `None` when its status is bodyless.
        value: Option<BodyValue>,
    },
}

/// Why an endpoint couldn't be planned.
enum PlanFailure {
    /// The endpoint is valid but the client can't represent it.
    Skip(String),
    /// Generation cannot continue.
    Fatal(Error),
}

/// An endpoint the client can't represent.
pub(crate) struct SkippedEndpoint {
    /// The identifier the router uses.
    pub(crate) operation_id: String,
    /// The HTTP method.
    pub(crate) method: &'static str,
    /// The full route pattern.
    pub(crate) path: String,
    /// Why it was left out.
    pub(crate) reason: String,
}

/// Plans every endpoint, separating the ones the client supports from the
/// rest.
pub(crate) fn plan(router: &Router) -> Result<(Vec<EndpointPlan>, Vec<SkippedEndpoint>), Error> {
    let mut plans = Vec::new();
    let mut skipped = Vec::new();
    for endpoint in router.endpoints() {
        match plan_endpoint(endpoint, router) {
            Ok(plan) => plans.push(plan),
            Err(PlanFailure::Fatal(error)) => return Err(error),
            Err(PlanFailure::Skip(reason)) => skipped.push(SkippedEndpoint {
                operation_id: endpoint.operation_id().into_owned(),
                method: endpoint.method().as_str(),
                path: endpoint.path().to_owned(),
                reason,
            }),
        }
    }
    Ok((plans, skipped))
}

fn plan_endpoint(endpoint: &ErasedEndpoint, router: &Router) -> Result<EndpointPlan, PlanFailure> {
    let input = endpoint.input();
    let payload = plan_payload(input.payload()).map_err(PlanFailure::Skip)?;
    let head = endpoint.method() == Method::Head;

    let mut responses = Vec::with_capacity(endpoint.responses().len());
    for meta in endpoint.responses() {
        responses.push(plan_response(meta, head).map_err(PlanFailure::Skip)?);
    }
    // The runtime answers `204 No Content` when an endpoint declares no
    // success responses.
    if responses.is_empty() {
        responses.push(ResponsePlan {
            status: 204,
            value: None,
            media: Vec::new(),
            headers: None,
        });
    }
    let mut errors = Vec::with_capacity(endpoint.errors().len());
    for meta in endpoint.errors() {
        errors.push(plan_response(meta, head).map_err(PlanFailure::Skip)?);
    }

    Ok(EndpointPlan {
        id: endpoint.id().to_owned(),
        namespace: endpoint
            .group()
            .filter(|group| !group.top_level())
            .map(|group| group.id().to_owned()),
        operation_id: endpoint.operation_id().into_owned(),
        method: endpoint.method(),
        path: endpoint.path().to_owned(),
        path_schema: input.path(),
        query_schema: input.query(),
        headers_schema: input.headers(),
        payload,
        responses,
        errors,
        decode_error: plan_decode_error(router.on_decode_error_for(endpoint))
            .map_err(PlanFailure::Fatal)?,
    })
}

#[allow(clippy::large_types_passed_by_value)]
fn plan_payload(payload: Option<ruse::PayloadMeta>) -> Result<Option<PayloadPlan>, String> {
    let Some(payload) = payload else {
        return Ok(None);
    };
    let bodies = payload.bodies().collect::<Vec<_>>();
    if bodies.len() != 1 {
        return Err("`OneOf` payloads aren't supported by the TypeScript client".into());
    }
    let body = bodies[0];
    match body.kind() {
        BodyKind::Encoded => {}
        BodyKind::Stream => return Err("streamed payloads aren't supported".into()),
        BodyKind::Multipart { .. } => return Err("multipart payloads aren't supported".into()),
        BodyKind::EventStream { .. } => return Err("event streams aren't payloads".into()),
        BodyKind::WebSocket { .. } => return Err("WebSocket payloads aren't supported".into()),
        _ => return Err("this payload kind isn't supported".into()),
    }
    let Some(media) = body.media().next() else {
        return Err("the payload declares no media type".into());
    };
    let encoding = media_encoding(media).ok_or_else(|| unsupported_media(media))?;
    let value = match encoding {
        Encoding::Json | Encoding::Form => BodyValue::Structured(
            body.schema()
                .ok_or_else(|| "a structured payload has no schema".to_owned())?,
        ),
        Encoding::Text => BodyValue::Text,
        Encoding::Binary => BodyValue::Binary,
    };
    Ok(Some(PayloadPlan {
        value,
        encoding,
        content_type: media.content_type(),
    }))
}

fn plan_response(meta: &ruse::ResponseMeta, head: bool) -> Result<ResponsePlan, String> {
    let status = meta.status().as_u16();
    let headers = meta.headers();
    if head || !meta.has_body() {
        return Ok(ResponsePlan {
            status,
            value: None,
            media: Vec::new(),
            headers,
        });
    }

    let body = meta.body();
    match body.kind() {
        BodyKind::Encoded => {}
        BodyKind::Stream => return Err("streamed response bodies aren't supported".into()),
        BodyKind::EventStream { .. } => {
            return Err("server-sent events aren't supported".into());
        }
        BodyKind::Multipart { .. } => return Err("multipart responses aren't supported".into()),
        BodyKind::WebSocket { .. } => return Err("WebSockets aren't supported".into()),
        _ => return Err("this response body kind isn't supported".into()),
    }

    let media = plan_media(body)?;
    let kinds = media.iter().map(|(_, kind)| *kind).collect::<BTreeSet<_>>();
    let binary = kinds.contains(&Encoding::Binary);
    let structured = kinds
        .iter()
        .any(|kind| matches!(kind, Encoding::Json | Encoding::Form));
    let text = kinds.contains(&Encoding::Text);
    if binary && (structured || text) {
        return Err("a body that mixes binary and non-binary media types isn't supported".into());
    }
    let value = if binary {
        BodyValue::Binary
    } else if structured {
        BodyValue::Structured(
            body.schema()
                .ok_or_else(|| "a structured response has no schema".to_owned())?,
        )
    } else {
        BodyValue::Text
    };
    Ok(ResponsePlan {
        status,
        value: Some(value),
        media,
        headers,
    })
}

fn plan_media(body: BodyMeta) -> Result<Vec<(&'static str, Encoding)>, String> {
    let media = body.media().collect::<Vec<_>>();
    if media.is_empty() {
        return Err("the body declares no media type".into());
    }
    let mut planned = Vec::with_capacity(media.len());
    for media in media {
        let encoding = media_encoding(media).ok_or_else(|| unsupported_media(media))?;
        planned.push((media.content_type(), encoding));
    }
    Ok(planned)
}

fn plan_decode_error(replacement: Option<DecodeErrorResponse>) -> Result<DecodeErrorPlan, Error> {
    let Some(replacement) = replacement else {
        return Ok(DecodeErrorPlan::Default);
    };
    let status = replacement.status().as_u16();
    if !replacement.has_body() {
        return Ok(DecodeErrorPlan::Replacement {
            status,
            value: None,
        });
    }
    let Some(schema) = replacement.body().schema() else {
        return Err(Error::UnsupportedType {
            message: "the decode error replacement has no schema".into(),
        });
    };
    Ok(DecodeErrorPlan::Replacement {
        status,
        value: Some(BodyValue::Structured(schema)),
    })
}

/// Maps a media type to the encoding the client understands.
fn media_encoding(media: MediaType) -> Option<Encoding> {
    match media.format() {
        Format::Text => Some(Encoding::Text),
        Format::Binary => Some(Encoding::Binary),
        Format::Structured => {
            let essence = essence(media.content_type());
            if essence == "application/json" || essence.ends_with("+json") {
                Some(Encoding::Json)
            } else if essence == "application/x-www-form-urlencoded" {
                Some(Encoding::Form)
            } else {
                None
            }
        }
    }
}

fn unsupported_media(media: MediaType) -> String {
    format!(
        "the content type `{}` isn't supported by the TypeScript client",
        media.content_type()
    )
}

/// The part of a content type before `;`, lowercase.
pub(crate) fn essence(content_type: &str) -> String {
    content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}
