//! Turning endpoints into a plan the client generator can render.

use std::collections::BTreeSet;

use ruse::{BodyKind, BodyMeta, ErasedEndpoint, Format, MediaType, Method, Router, Schema};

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
    /// Whether the default `400 DecodeError` is reachable.
    ///
    /// An `on_decode_error` replacement is a declared error, so the client
    /// types it like any other: this is `false` when one applies.
    pub(crate) decode_error: bool,
}

impl EndpointPlan {
    /// Whether a success response or error declares `status`.
    pub(crate) fn declares(&self, status: u16) -> bool {
        self.responses
            .iter()
            .chain(&self.errors)
            .any(|response| response.status == status)
    }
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
pub(crate) fn plan(router: &Router) -> (Vec<EndpointPlan>, Vec<SkippedEndpoint>) {
    let mut plans = Vec::new();
    let mut skipped = Vec::new();
    for endpoint in router.endpoints() {
        match plan_endpoint(endpoint, router) {
            Ok(plan) => plans.push(plan),
            Err(reason) => skipped.push(SkippedEndpoint {
                operation_id: endpoint.operation_id().into_owned(),
                method: endpoint.method().as_str(),
                path: endpoint.path().to_owned(),
                reason,
            }),
        }
    }
    (plans, skipped)
}

/// Plans one endpoint, or says why the client can't represent it.
fn plan_endpoint(endpoint: &ErasedEndpoint, router: &Router) -> Result<EndpointPlan, String> {
    let input = endpoint.input();
    let payload = plan_payload(input.payload())?;
    let head = endpoint.method() == Method::Head;

    let mut responses = Vec::with_capacity(endpoint.responses().len());
    for meta in endpoint.responses() {
        responses.push(plan_response(meta, head)?);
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
        errors.push(plan_response(meta, head)?);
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
        decode_error: router.on_decode_error_for(endpoint).is_none(),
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
    let (media, encoding) = body_encoding(body)?;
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
    // A content type override hides the codec's own media types, but it only
    // replaces the `Content-Type` header the response is sent with: the
    // runtime still encodes with the body's first codec, and the Rust client
    // decodes with it too, so the generated client lists one entry whose
    // content type is the override and whose encoding is the codec's.
    if body.is_overridden() {
        let (media, encoding) = body_encoding(body)?;
        return Ok(vec![(media.content_type(), encoding)]);
    }
    let mut planned = Vec::with_capacity(media.len());
    for media in media {
        let encoding = media_encoding(media).ok_or_else(|| unsupported_media(media))?;
        planned.push((media.content_type(), encoding));
    }
    Ok(planned)
}

/// The media type a body's value is encoded with, and its encoding.
///
/// A declaration's content type override replaces the media type but not the
/// codec: the runtime and the Rust client still encode and decode with the
/// body's first codec. The encoding therefore comes from that codec's
/// [`Format`], and the media type is only the `Content-Type` header.
///
/// The codec is read from [`BodyMeta::codec_media`], so a `Form` body keeps
/// its form encoding under an override, and an `Xml` one stays unsupported.
fn body_encoding(body: BodyMeta) -> Result<(MediaType, Encoding), String> {
    let media = body
        .media()
        .next()
        .ok_or_else(|| "the body declares no media type".to_owned())?;
    let encoding = if body.is_overridden() {
        let codec = body
            .codec_media()
            .next()
            .ok_or_else(|| "the body declares no media type".to_owned())?;
        media_encoding(codec).ok_or_else(|| unsupported_media(codec))?
    } else {
        media_encoding(media).ok_or_else(|| unsupported_media(media))?
    };
    Ok((media, encoding))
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
