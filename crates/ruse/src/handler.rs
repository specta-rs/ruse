use std::{any::Any, fmt, future::Future, marker::PhantomData, pin::Pin, sync::Arc};

use http::{HeaderMap, HeaderName, HeaderValue, Response as HttpResponse, StatusCode, header};

use crate::{
    annotation::Annotations,
    body::Body,
    codec::{self, DecodeError, DecodeLocation},
    input::{DecodeCx, InputMeta, InputType, PayloadError, PayloadPart, match_media},
    meta::{BodyKind, PayloadMeta, ResponseMeta},
    method::Method,
    response::{EncodeCx, EncodeError, Encoding},
    timer::Timer,
    union::{Errors, Responses},
    ws,
};

/// A boxed handler future.
pub(crate) type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// The already-decoded values of an endpoint's request parts.
///
/// The fields correspond to the endpoint's [`Input`](crate::Input) type
/// parameters, so a handler for `Input<UserPath, ListUsersQuery>` reads
/// `req.path`, `req.query`, `req.headers` and `req.payload` with those
/// exact types. Parts the endpoint doesn't declare are `()`.
///
/// Values are decoded before the handler is called; invalid input never
/// reaches a handler. A streamed payload is the exception: it is read by the
/// handler, so its errors surface there.
pub struct Request<In: InputType> {
    /// The decoded path parameters.
    pub path: In::Path,
    /// The decoded query parameters.
    pub query: In::Query,
    /// The decoded typed headers.
    pub headers: In::Headers,
    /// The decoded payload.
    pub payload: <In::Payload as PayloadPart>::Value,
}

impl<In: InputType> fmt::Debug for Request<In> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Request").finish_non_exhaustive()
    }
}

/// An endpoint with its handler attached and its types erased.
///
/// This is what [`Endpoint::handle`](crate::Endpoint::handle) returns and what
/// [`Router::with`](crate::Router::with) accepts. The runtime metadata stays
/// available for validation, routing and `OpenAPI` generation.
pub struct ErasedEndpoint {
    method: Method,
    id: &'static str,
    path: &'static str,
    annotations: Annotations,
    handler: Arc<dyn ErasedHandler>,
}

impl ErasedEndpoint {
    #[allow(clippy::large_types_passed_by_value)]
    pub(crate) fn new(
        method: Method,
        id: &'static str,
        path: &'static str,
        annotations: Annotations,
        handler: Arc<dyn ErasedHandler>,
    ) -> Self {
        Self {
            method,
            id,
            path,
            annotations,
            handler,
        }
    }

    /// The endpoint's HTTP method.
    pub fn method(&self) -> Method {
        self.method
    }

    /// The endpoint's identifier.
    ///
    /// It becomes the `OpenAPI` `operationId` and must be unique in a router.
    pub fn id(&self) -> &'static str {
        self.id
    }

    /// The endpoint's route pattern, with `:name` path parameters.
    pub fn path(&self) -> &'static str {
        self.path
    }

    /// The `:name` path parameters of the route pattern, in order.
    pub fn path_params(&self) -> impl Iterator<Item = &'static str> {
        self.path
            .split('/')
            .filter_map(|segment| segment.strip_prefix(':'))
    }

    /// The request parts' runtime metadata.
    pub fn input(&self) -> InputMeta {
        self.handler.input()
    }

    /// The declared success responses.
    pub fn responses(&self) -> &[ResponseMeta] {
        self.handler.responses()
    }

    /// The declared errors.
    pub fn errors(&self) -> &[ResponseMeta] {
        self.handler.errors()
    }

    /// The endpoint's annotations.
    pub fn annotations(&self) -> Annotations {
        self.annotations
    }

    /// Decodes a request, calls the handler and encodes the result.
    pub(crate) fn call(&self, request: RawRequest) -> BoxFuture<HttpResponse<Body>> {
        self.handler.clone().call(request)
    }
}

impl fmt::Debug for ErasedEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ErasedEndpoint")
            .field("method", &self.method)
            .field("id", &self.id)
            .field("path", &self.path)
            .field("input", &self.input())
            .field("responses", &self.responses())
            .field("errors", &self.errors())
            .field("annotations", &self.annotations)
            .finish_non_exhaustive()
    }
}

/// A request whose parts have not been decoded yet.
#[derive(Debug)]
pub(crate) struct RawRequest {
    /// The matched path parameters, already percent-decoded.
    pub(crate) path_params: Vec<(String, String)>,
    /// The raw query string, if the request had one.
    pub(crate) query: Option<String>,
    pub(crate) headers: HeaderMap,
    pub(crate) timer: Option<Timer>,
    pub(crate) body: Body,
}

/// A response with only a status.
pub(crate) fn status_response(status: StatusCode) -> HttpResponse<Body> {
    let mut response = HttpResponse::new(Body::empty());
    *response.status_mut() = status;
    response
}

fn decode_error(error: &DecodeError) -> HttpResponse<Body> {
    let mut response = HttpResponse::new(Body::from(codec::to_json(error).unwrap_or_default()));
    *response.status_mut() = StatusCode::BAD_REQUEST;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
}

/// Turns a part's decode failure into the `400` response.
fn decode_part<T>(
    result: Result<T, String>,
    location: DecodeLocation,
) -> Result<T, HttpResponse<Body>> {
    result.map_err(|message| decode_error(&DecodeError::new(location, message)))
}

/// The request's headers as name/value pairs, for typed headers.
fn header_pairs(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_owned(),
                value.to_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

/// Decodes every request part into the handler's `Request`.
///
/// Parts the endpoint doesn't declare are never looked at, and the payload is
/// decoded last so a bad path or query fails before the body is read.
async fn decode_request<In: InputType>(
    input: &InputMeta,
    request: RawRequest,
) -> Result<Request<In>, HttpResponse<Body>> {
    let RawRequest {
        path_params,
        query,
        headers,
        body,
        ..
    } = request;

    let (alternative, index) = match input.payload() {
        Some(payload) => match_media(&payload, headers.get(header::CONTENT_TYPE))
            .ok_or_else(|| status_response(StatusCode::UNSUPPORTED_MEDIA_TYPE))?,
        None => (0, 0),
    };

    let path = decode_part(
        codec::from_pairs::<In::Path>(path_params),
        DecodeLocation::Path,
    )?;
    let query_pairs = match (input.query(), query.as_deref()) {
        (Some(_), Some(query)) => codec::parse_query(query),
        _ => Vec::new(),
    };
    let query = decode_part(
        codec::from_pairs::<In::Query>(query_pairs),
        DecodeLocation::Query,
    )?;
    let header_values = if input.headers().is_some() {
        header_pairs(&headers)
    } else {
        Vec::new()
    };
    let typed_headers = decode_part(
        codec::from_pairs::<In::Headers>(header_values),
        DecodeLocation::Headers,
    )?;

    let cx = DecodeCx {
        alternative,
        index,
        limits: input.payload().map(PayloadMeta::limits).unwrap_or_default(),
        content_type: headers.get(header::CONTENT_TYPE).cloned(),
    };
    let payload = match In::Payload::decode(body, cx).await {
        Ok(payload) => payload,
        Err(PayloadError::TooLarge) => return Err(status_response(StatusCode::PAYLOAD_TOO_LARGE)),
        Err(PayloadError::Decode(message)) => {
            return Err(decode_error(&DecodeError::new(
                DecodeLocation::Body,
                message,
            )));
        }
        Err(PayloadError::Read(error)) => {
            return Err(decode_error(&DecodeError::new(
                DecodeLocation::Body,
                error.to_string(),
            )));
        }
    };

    Ok(Request {
        path,
        query,
        headers: typed_headers,
        payload,
    })
}

/// What the response encoders need from the request.
struct Negotiation {
    accept: Option<HeaderValue>,
    upgrade: bool,
    protocols: Option<HeaderValue>,
    timer: Option<Timer>,
}

impl Negotiation {
    fn of(request: &RawRequest) -> Self {
        let headers = &request.headers;
        Self {
            accept: headers.get(header::ACCEPT).cloned(),
            upgrade: ws::is_handshake(headers),
            protocols: headers.get(header::SEC_WEBSOCKET_PROTOCOL).cloned(),
            timer: request.timer.clone(),
        }
    }
}

/// Encodes `value` with the metadata for its type.
///
/// Returns `None` when the type is not declared, which happens for
/// `Responses::empty`.
fn encode_selected(
    metas: &[ResponseMeta],
    value: Box<dyn Any + Send>,
    negotiation: &Negotiation,
) -> Option<HttpResponse<Body>> {
    let type_id = value.as_ref().type_id();
    let meta = metas.iter().find(|meta| meta.handed_over == type_id)?;
    let cx = EncodeCx {
        accept: negotiation.accept.as_ref(),
        body: meta.body,
        upgrade: negotiation.upgrade,
        protocols: negotiation.protocols.as_ref(),
        timer: negotiation.timer.as_ref(),
    };
    // A WebSocket has no body, but encoding it is what hands over the upgrade.
    let encode_body = meta.has_body() || matches!(meta.body.kind(), BodyKind::WebSocket { .. });
    Some(match (meta.encode)(value, &cx, encode_body) {
        Ok(encoding) => build_response(meta, encoding),
        Err(EncodeError::Failed(_)) => status_response(StatusCode::INTERNAL_SERVER_ERROR),
        Err(EncodeError::UpgradeRequired) => ws::upgrade_required(),
    })
}

fn build_response(meta: &ResponseMeta, encoding: Encoding) -> HttpResponse<Body> {
    let Encoding {
        content_type,
        headers,
        body,
        upgrade,
    } = encoding;
    let mut response = HttpResponse::new(if meta.has_body() { body } else { Body::empty() });
    *response.status_mut() = meta.status;
    let map = response.headers_mut();
    for (name, value) in meta.static_headers.iter() {
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            map.append(name, value);
        }
    }
    for (name, value) in headers {
        map.append(name, value);
    }
    if meta.has_body()
        && let Some(content_type) = content_type
        && !map.contains_key(header::CONTENT_TYPE)
    {
        map.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    }
    if let Some(upgrade) = upgrade {
        response.extensions_mut().insert(upgrade);
    }
    response
}

/// A type-erased handler the router can call.
pub(crate) trait ErasedHandler: Send + Sync + 'static {
    fn input(&self) -> InputMeta;

    fn responses(&self) -> &[ResponseMeta];

    fn errors(&self) -> &[ResponseMeta];

    fn call(self: Arc<Self>, request: RawRequest) -> BoxFuture<HttpResponse<Body>>;
}

#[allow(clippy::large_types_passed_by_value)]
pub(crate) struct HandlerAdapter<F, In, Out, Err> {
    pub(crate) handler: F,
    pub(crate) input: InputMeta,
    pub(crate) responses: Vec<ResponseMeta>,
    pub(crate) errors: Vec<ResponseMeta>,
    pub(crate) _marker: PhantomData<fn(In) -> (Out, Err)>,
}

impl<F, Fut, In, Out, Err> ErasedHandler for HandlerAdapter<F, In, Out, Err>
where
    F: Fn(Request<In>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Responses<Out>, Errors<Err>>> + Send + 'static,
    In: InputType + 'static,
    Out: 'static,
    Err: 'static,
{
    fn input(&self) -> InputMeta {
        self.input
    }

    fn responses(&self) -> &[ResponseMeta] {
        &self.responses
    }

    fn errors(&self) -> &[ResponseMeta] {
        &self.errors
    }

    fn call(self: Arc<Self>, request: RawRequest) -> BoxFuture<HttpResponse<Body>> {
        Box::pin(async move {
            let negotiation = Negotiation::of(&request);
            let request = match decode_request::<In>(&self.input, request).await {
                Ok(request) => request,
                Err(response) => return response,
            };

            match (self.handler)(request).await {
                Ok(responses) => {
                    encode_selected(&self.responses, responses.into_parts(), &negotiation)
                        .unwrap_or_else(|| status_response(StatusCode::NO_CONTENT))
                }
                Err(errors) => encode_selected(&self.errors, errors.into_parts(), &negotiation)
                    .unwrap_or_else(|| status_response(StatusCode::INTERNAL_SERVER_ERROR)),
            }
        })
    }
}
