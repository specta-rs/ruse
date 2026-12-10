use std::{any::TypeId, fmt, future::Future, marker::PhantomData, pin::Pin, sync::Arc};

use http::StatusCode;

use crate::{
    annotation::Annotations,
    body::ResponseMeta,
    codec::{self, DecodeError, DecodeLocation},
    input::{InputMeta, InputType},
    method::Method,
    union::{Errors, Responses},
};

/// A boxed handler future.
type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// The already-decoded values of an endpoint's request parts.
///
/// The fields correspond to the endpoint's [`Input`](crate::Input) type
/// parameters, so a handler for `Input<UserPath, ListUsersQuery>` reads
/// `req.path`, `req.query`, `req.headers` and `req.payload` with those
/// exact types. Parts the endpoint doesn't declare are `()`.
///
/// Values are decoded before the handler is called; invalid input never
/// reaches a handler.
pub struct Request<In: InputType> {
    /// The decoded path parameters.
    pub path: In::Path,
    /// The decoded query parameters.
    pub query: In::Query,
    /// The decoded typed headers.
    pub headers: In::Headers,
    /// The decoded payload.
    pub payload: In::Payload,
}

impl<In: InputType> Request<In> {
    /// Builds a request from its decoded parts.
    pub(crate) fn new(
        path: In::Path,
        query: In::Query,
        headers: In::Headers,
        payload: In::Payload,
    ) -> Self {
        Self {
            path,
            query,
            headers,
            payload,
        }
    }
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
    pub(crate) async fn call(&self, request: RawRequest) -> RawResponse {
        self.handler.clone().call(request).await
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
#[derive(Debug, Default)]
pub(crate) struct RawRequest {
    /// The matched path parameters, already percent-decoded.
    pub(crate) path_params: Vec<(String, String)>,
    /// The raw query string, if the request had one.
    pub(crate) query: Option<String>,
    /// The request headers with lowercase names.
    pub(crate) headers: Vec<(String, String)>,
    /// The request body.
    pub(crate) body: Vec<u8>,
}

/// A response that has not been turned into an `http` response yet.
#[derive(Debug)]
pub(crate) struct RawResponse {
    pub(crate) status: StatusCode,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

impl RawResponse {
    fn no_content() -> Self {
        Self {
            status: StatusCode::NO_CONTENT,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    fn internal_error() -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    fn unsupported_media_type() -> Self {
        Self {
            status: StatusCode::UNSUPPORTED_MEDIA_TYPE,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }
}

/// Encodes a declared response, returning a `500` if the body won't serialize.
fn encode_response(meta: &ResponseMeta, value: &(dyn std::any::Any + Send)) -> RawResponse {
    let mut headers = (meta.header_encoder)(value);
    let empty_status =
        meta.status == StatusCode::NO_CONTENT || meta.status == StatusCode::NOT_MODIFIED;
    let unit_body = meta.body.type_id() == TypeId::of::<()>();
    let body = if empty_status || unit_body {
        Vec::new()
    } else {
        match meta.body.encode(value) {
            Some(Ok(body)) => {
                headers.push(("content-type".to_owned(), "application/json".to_owned()));
                body
            }
            Some(Err(_)) | None => return RawResponse::internal_error(),
        }
    };
    RawResponse {
        status: meta.status,
        headers,
        body,
    }
}

fn decode_error(error: &DecodeError) -> RawResponse {
    RawResponse {
        status: StatusCode::BAD_REQUEST,
        headers: vec![("content-type".to_owned(), "application/json".to_owned())],
        body: serde_json::to_vec(error).unwrap_or_default(),
    }
}

fn is_json_content_type(value: &str) -> bool {
    value
        .split(';')
        .next()
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"))
}

/// Decodes every request part into the handler's `Request`.
fn decode_request<In: InputType>(
    input: InputMeta,
    request: RawRequest,
) -> Result<Request<In>, RawResponse> {
    let has_payload = input.payload().is_some();
    if has_payload && !accepts_json(&request.headers) {
        return Err(RawResponse::unsupported_media_type());
    }

    let path = codec::from_pairs::<In::Path>(request.path_params)
        .map_err(|message| decode_error(&DecodeError::new(DecodeLocation::Path, message)))?;
    let query_pairs = request
        .query
        .as_deref()
        .map(codec::parse_query)
        .unwrap_or_default();
    let query = codec::from_pairs::<In::Query>(query_pairs)
        .map_err(|message| decode_error(&DecodeError::new(DecodeLocation::Query, message)))?;
    let headers = codec::from_pairs::<In::Headers>(request.headers)
        .map_err(|message| decode_error(&DecodeError::new(DecodeLocation::Headers, message)))?;
    // A request without a payload still decodes `()` from `null`.
    let body: &[u8] = if has_payload { &request.body } else { b"null" };
    let payload = codec::from_json::<In::Payload>(body)
        .map_err(|message| decode_error(&DecodeError::new(DecodeLocation::Body, message)))?;

    Ok(Request::new(path, query, headers, payload))
}

/// Whether the request's `Content-Type` is JSON.
fn accepts_json(headers: &[(String, String)]) -> bool {
    headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        .map(|(_, value)| value.as_str())
        .is_some_and(is_json_content_type)
}

/// Encodes the body at `index` with its declared metadata.
///
/// Returns `None` when the index is out of range, which happens for
/// `Responses::empty` and for a missing error declaration.
fn encode_selected(
    metas: &[ResponseMeta],
    (value, index): (Box<dyn std::any::Any + Send>, usize),
) -> Option<RawResponse> {
    metas.get(index).map(|meta| encode_response(meta, &*value))
}

/// A type-erased handler the router can call.
pub(crate) trait ErasedHandler: Send + Sync + 'static {
    fn input(&self) -> InputMeta;

    fn responses(&self) -> &[ResponseMeta];

    fn errors(&self) -> &[ResponseMeta];

    fn call(self: Arc<Self>, request: RawRequest) -> BoxFuture<RawResponse>;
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

    fn call(self: Arc<Self>, request: RawRequest) -> BoxFuture<RawResponse> {
        Box::pin(async move {
            let request = match decode_request::<In>(self.input, request) {
                Ok(request) => request,
                Err(response) => return response,
            };

            match (self.handler)(request).await {
                Ok(responses) => encode_selected(&self.responses, responses.into_parts())
                    .unwrap_or_else(RawResponse::no_content),
                Err(errors) => encode_selected(&self.errors, errors.into_parts())
                    .unwrap_or_else(RawResponse::internal_error),
            }
        })
    }
}
