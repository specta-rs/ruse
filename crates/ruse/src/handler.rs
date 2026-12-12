use std::{any::Any, borrow::Cow, fmt, future::Future, marker::PhantomData, pin::Pin, sync::Arc};

use http::{HeaderName, HeaderValue, Response as HttpResponse, StatusCode, header};

use crate::{
    annotation::{Annotation, Annotations},
    body::Body,
    codec::{self, DecodeError, DecodeLocation},
    cookie,
    decode_error::{DecodeErrorResponse, DecodeErrors},
    group::{GroupInfo, SharedGroup},
    input::{DecodeCx, InputMeta, InputType, PayloadError, PayloadPart, match_media},
    layer::ServerLayer,
    meta::{BodyKind, PayloadMeta, ResponseMeta},
    method::Method,
    middleware::{Context, Level, Provided, Rest, Slot, Supplied, TakeValues, list::Nil, supply},
    prefix,
    response::{EncodeCx, EncodeError, Encoding},
    state::{self, State, StateEntry, StateKey},
    timer::Timer,
    union::{Errors, ResponseParts, Responses},
    ws,
};

/// A boxed handler future.
pub(crate) type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// The already-decoded values of an endpoint's request parts.
///
/// The fields correspond to the endpoint's input parts, so a handler for
/// `(Path<UserPath>, Query<ListUsersQuery>)` reads
/// `req.path`, `req.query`, `req.headers` and `req.payload` with those
/// exact types. Parts the endpoint doesn't declare are `()`.
///
/// Values are decoded before the handler is called; invalid input never
/// reaches a handler. A streamed payload is the exception: it is read by the
/// handler, so its errors surface there.
///
/// The whole request, including its method, URI, version and extensions, is
/// available through [`Request::raw`].
///
/// `P` lists the values the endpoint's middleware provide, read from
/// [`provided`](Self::provided). It comes from the endpoint's type through
/// [`RequestOf`](crate::RequestOf); an endpoint without middleware has none.
pub struct Request<In: InputType, P = Nil> {
    /// The decoded path parameters.
    pub path: In::Path,
    /// The decoded query parameters.
    pub query: In::Query,
    /// The decoded typed headers.
    pub headers: In::Headers,
    /// The decoded payload.
    pub payload: <In::Payload as PayloadPart>::Value,
    /// The values the endpoint's middleware provide.
    ///
    /// `req.provided.get::<Session, _>()` reads one by type; a type the
    /// endpoint's middleware don't provide fails to compile.
    pub provided: Provided<P>,
    raw: http::request::Parts,
    cookies: Vec<(String, String)>,
}

impl<In: InputType, P> Request<In, P> {
    /// The request's `http::request::Parts`: method, URI, version, headers
    /// and extensions.
    ///
    /// This is the escape hatch for anything the typed parts don't describe,
    /// such as a header the endpoint doesn't declare.
    pub fn raw(&self) -> &http::request::Parts {
        &self.raw
    }

    /// The value of the request's `name` cookie, if it sent one.
    ///
    /// Cookies aren't an input part. This reads the `Cookie` headers, unquotes
    /// a quoted value and percent-decodes it, so a value set with
    /// [`Cookie`](crate::Cookie) round-trips.
    pub fn cookie(&self, name: &str) -> Option<&str> {
        cookie::find(&self.cookies, name)
    }
}

impl<In: InputType, P> fmt::Debug for Request<In, P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Request").finish_non_exhaustive()
    }
}

/// The request a [`handle_raw`](crate::Endpoint::handle_raw) handler receives.
///
/// The path, query and headers are decoded exactly as for [`Request`], but the
/// body is handed over undecoded: the endpoint's payload type is only
/// documentation and the `Content-Type` is never checked. Read the body with
/// [`Body::collect`] or stream it with [`Body::chunk`].
pub struct RawRequest<In: InputType, P = Nil> {
    /// The decoded path parameters.
    pub path: In::Path,
    /// The decoded query parameters.
    pub query: In::Query,
    /// The decoded typed headers.
    pub headers: In::Headers,
    /// The request body, exactly as it arrived.
    pub body: Body,
    /// The values the endpoint's middleware provide, as for
    /// [`Request::provided`].
    pub provided: Provided<P>,
    raw: http::request::Parts,
    cookies: Vec<(String, String)>,
}

impl<In: InputType, P> RawRequest<In, P> {
    /// The request's `http::request::Parts`: method, URI, version, headers
    /// and extensions.
    pub fn raw(&self) -> &http::request::Parts {
        &self.raw
    }

    /// The value of the request's `name` cookie, if it sent one.
    ///
    /// A value in double quotes is unquoted and percent escapes are decoded,
    /// as for [`Request::cookie`].
    pub fn cookie(&self, name: &str) -> Option<&str> {
        cookie::find(&self.cookies, name)
    }
}

impl<In: InputType, P> fmt::Debug for RawRequest<In, P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawRequest").finish_non_exhaustive()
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
    path: Cow<'static, str>,
    endpoint_path: Cow<'static, str>,
    invalid_prefix: Option<&'static str>,
    annotations: Annotations,
    group: Option<SharedGroup>,
    scopes: Vec<Arc<EndpointScope>>,
    handler: Arc<dyn ErasedHandler>,
    decode_error: Option<DecodeErrorResponse>,
    uninterruptible: bool,
    raw: bool,
    layers: Vec<Arc<dyn ServerLayer>>,
    middleware: Vec<Slot>,
}

/// A merged or nested router's defaults, carried by each of its endpoints.
///
/// Scopes are stored innermost first, so the first one that has a value is
/// the most specific.
pub(crate) struct EndpointScope {
    pub(crate) annotations: Annotations,
    pub(crate) decode_error: Option<DecodeErrorResponse>,
    pub(crate) states: Vec<StateEntry>,
}

impl fmt::Debug for EndpointScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EndpointScope")
            .field("annotations", &self.annotations)
            .field("decode_error", &self.decode_error)
            .field("states", &self.states)
            .finish_non_exhaustive()
    }
}

impl ErasedEndpoint {
    #[allow(clippy::large_types_passed_by_value, clippy::too_many_arguments)]
    pub(crate) fn new(
        method: Method,
        id: &'static str,
        path: Cow<'static, str>,
        endpoint_path: Cow<'static, str>,
        invalid_prefix: Option<&'static str>,
        annotations: Annotations,
        handler: Arc<dyn ErasedHandler>,
        decode_error: Option<DecodeErrorResponse>,
        uninterruptible: bool,
        raw: bool,
        middleware: Vec<Slot>,
    ) -> Self {
        Self {
            method,
            id,
            path,
            endpoint_path,
            invalid_prefix,
            annotations,
            group: None,
            scopes: Vec::new(),
            handler,
            decode_error,
            uninterruptible,
            raw,
            layers: Vec::new(),
            middleware,
        }
    }

    /// The endpoint's HTTP method.
    pub fn method(&self) -> Method {
        self.method
    }

    /// The endpoint's identifier, without its group's namespace.
    ///
    /// [`operation_id`](Self::operation_id) is the identifier that must be
    /// unique in a router and that becomes the `OpenAPI` `operationId`.
    pub fn id(&self) -> &'static str {
        self.id
    }

    /// The identifier the router and `OpenAPI` use.
    ///
    /// It is `"{group}.{id}"` for an endpoint in a group that isn't
    /// [`top_level`](crate::GroupDef::TOP_LEVEL), and just `id` otherwise.
    /// Duplicate operation ids are rejected by
    /// [`Router::validate`](crate::Router::validate).
    pub fn operation_id(&self) -> Cow<'_, str> {
        match &self.group {
            Some(group) if !group.top_level() => Cow::Owned(format!("{}.{}", group.id(), self.id)),
            Some(_) | None => Cow::Borrowed(self.id),
        }
    }

    /// The endpoint's full route pattern, including every prefix.
    ///
    /// It has `:name` path parameters.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The endpoint's own path, before group, `nest` or `merge` prefixes.
    ///
    /// This is the path written on the endpoint, including its
    /// [`Endpoint::prefix`](crate::Endpoint::prefix), and it's what the
    /// client and [`Routes`](crate::client::Routes) identify an endpoint by.
    pub fn endpoint_path(&self) -> &str {
        &self.endpoint_path
    }

    /// The `:name` path parameters of the full route pattern, in order.
    ///
    /// A prefix may declare parameters too; the endpoint's path type has to
    /// cover them, which validation checks.
    pub fn path_params(&self) -> impl Iterator<Item = &str> {
        self.path
            .split('/')
            .filter_map(|segment| segment.strip_prefix(':'))
    }

    /// The group this endpoint belongs to, if any.
    pub fn group(&self) -> Option<&GroupInfo> {
        self.group.as_deref()
    }

    /// The most specific value for the annotation key `K`.
    ///
    /// Scopes are searched from most to least specific: the endpoint's own
    /// annotations, the group's
    /// [`annotate_endpoints`](crate::Group::annotate_endpoints) defaults,
    /// then each router the endpoint's router was merged or nested into,
    /// innermost first.
    pub fn annotation<K: 'static>(&self) -> Option<Annotation> {
        self.annotations
            .get::<K>()
            .or_else(|| {
                self.group
                    .as_ref()
                    .and_then(|group| group.defaults().get::<K>())
            })
            .or_else(|| {
                self.scopes
                    .iter()
                    .find_map(|scope| scope.annotations.get::<K>())
            })
    }

    /// The annotation scopes that apply to this endpoint, least to most
    /// specific.
    ///
    /// They are, in order, merged or nested routers from outermost to
    /// innermost, the group's endpoint defaults, and the endpoint's own
    /// annotations. A consumer that merges list-valued annotations, such as
    /// `OpenAPI` tags, iterates this in order.
    pub fn annotation_scopes(&self) -> impl Iterator<Item = Annotations> + '_ {
        let outer = self.scopes.iter().rev().map(|scope| scope.annotations);
        let group = self.group.as_ref().map(|group| group.defaults());
        outer.chain(group).chain(std::iter::once(self.annotations))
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

    /// The decode failure response declared on this endpoint, if any.
    ///
    /// A group or router default is separate: use
    /// [`Router::on_decode_error_for`](crate::Router::on_decode_error_for) to
    /// resolve the one that applies.
    pub fn on_decode_error(&self) -> Option<DecodeErrorResponse> {
        self.decode_error
    }

    /// Whether the handler runs to completion when the client disconnects.
    ///
    /// Set with [`Endpoint::uninterruptible`](crate::Endpoint::uninterruptible)
    /// or [`Group::uninterruptible`](crate::Group::uninterruptible).
    pub const fn is_uninterruptible(&self) -> bool {
        self.uninterruptible
    }

    /// Whether the handler reads the body itself.
    ///
    /// Set by [`Endpoint::handle_raw`](crate::Endpoint::handle_raw) and
    /// [`Endpoint::handle_raw_state`](crate::Endpoint::handle_raw_state),
    /// which hand the body over undecoded. A raw endpoint never checks the
    /// request's content type or body size, so it never answers `415` or
    /// `413` itself.
    pub const fn is_raw(&self) -> bool {
        self.raw
    }

    /// The name of the state type the handler needs, if any.
    ///
    /// This is the `S` of
    /// [`Endpoint::handle_state`](crate::Endpoint::handle_state).
    pub fn state_type(&self) -> Option<&'static str> {
        self.handler.state().map(|key| key.name)
    }

    /// The decode error replacement most specific to this endpoint: its own,
    /// its group's, then a merged or nested router's.
    pub(crate) fn local_decode_error(&self) -> Option<DecodeErrorResponse> {
        self.decode_error
            .or_else(|| self.group.as_ref().and_then(|group| group.decode_error()))
            .or_else(|| self.scopes.iter().find_map(|scope| scope.decode_error))
    }

    /// An invalid prefix applied to this endpoint, if any.
    pub(crate) fn invalid_prefix(&self) -> Option<&'static str> {
        self.invalid_prefix
    }

    /// Sets the group this endpoint belongs to.
    pub(crate) fn set_group(&mut self, group: SharedGroup) {
        self.group = Some(group);
    }

    /// Adds an enclosing router's defaults, innermost first.
    pub(crate) fn push_scope(&mut self, scope: Arc<EndpointScope>) {
        self.scopes.push(scope);
    }

    /// Marks the endpoint uninterruptible, as a group default does.
    pub(crate) fn set_uninterruptible(&mut self, uninterruptible: bool) {
        self.uninterruptible = uninterruptible;
    }

    /// Adds a server layer outside the ones already attached.
    ///
    /// Layers are stored oldest first, so appending is what lets a router
    /// wrap endpoints it adopted, or endpoints added before it gained the
    /// layer.
    pub(crate) fn push_layer(&mut self, layer: Arc<dyn ServerLayer>) {
        self.layers.push(layer);
    }

    /// The server layers wrapping this endpoint, oldest first.
    pub(crate) fn layers(&self) -> &[Arc<dyn ServerLayer>] {
        &self.layers
    }

    /// Prefixes the endpoint's full path.
    pub(crate) fn prepend_prefix(&mut self, prefix: &'static str) {
        if !prefix::is_valid(prefix) {
            self.invalid_prefix.get_or_insert(prefix);
        }
        self.path = Cow::Owned(prefix::join(prefix, &self.path));
    }

    /// The state type the handler needs, if any.
    pub(crate) fn state_key(&self) -> Option<StateKey> {
        self.handler.state()
    }

    /// Whether this endpoint's group, merged routers or `router_states`
    /// provide `key`.
    pub(crate) fn has_state(&self, key: StateKey, router_states: &[StateEntry]) -> bool {
        self.find_state(key, router_states).is_some()
    }

    /// The most specific clone of the value registered for `key`.
    ///
    /// The search is a linear scan over a handful of entries: no map is built
    /// per request.
    fn find_state(
        &self,
        key: StateKey,
        router_states: &[StateEntry],
    ) -> Option<Arc<dyn Any + Send + Sync>> {
        let value = self
            .group
            .as_ref()
            .and_then(|group| state::find(group.states(), key))
            .or_else(|| {
                self.scopes
                    .iter()
                    .find_map(|scope| state::find(&scope.states, key))
            })
            .or_else(|| state::find(router_states, key))?;
        Some(Arc::clone(value))
    }

    /// Decodes a request, calls the handler and encodes the result.
    pub(crate) fn call(
        &self,
        request: Incoming,
        decode_errors: DecodeErrors,
        router_states: &[StateEntry],
    ) -> BoxFuture<HttpResponse<Body>> {
        let state = self
            .state_key()
            .and_then(|key| self.find_state(key, router_states));
        if self.middleware.is_empty() {
            return self
                .handler
                .clone()
                .call(request, decode_errors, state, Context::new());
        }
        // Validation reports a missing layer; an unvalidated router still
        // answers rather than panicking.
        let Some(layers) = self
            .middleware
            .iter()
            .map(|slot| slot.layer.clone())
            .collect::<Option<Arc<[_]>>>()
        else {
            return Box::pin(std::future::ready(status_response(
                StatusCode::INTERNAL_SERVER_ERROR,
            )));
        };
        Rest {
            layers,
            index: 0,
            handler: Arc::clone(&self.handler),
            decode_errors,
            state,
        }
        .run(request, Context::new())
    }

    /// Supplies the layers for this endpoint's middleware declared at
    /// `level`.
    pub(crate) fn supply(&mut self, level: Level, supplied: &[Supplied]) {
        supply(&mut self.middleware, level, supplied);
    }

    /// The first middleware with no layer, if any.
    pub(crate) fn missing_middleware(&self) -> Option<&'static str> {
        self.middleware
            .iter()
            .find(|slot| slot.layer.is_none())
            .map(|slot| slot.name)
    }

    /// The names of the endpoint's middleware, outermost first.
    pub fn middleware(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.middleware.iter().map(|slot| slot.name)
    }
}

impl fmt::Debug for ErasedEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ErasedEndpoint")
            .field("method", &self.method)
            .field("id", &self.id)
            .field("operation_id", &self.operation_id())
            .field("path", &self.path)
            .field("endpoint_path", &self.endpoint_path)
            .field("group", &self.group)
            .field("input", &self.input())
            .field("responses", &self.responses())
            .field("errors", &self.errors())
            .field("annotations", &self.annotations)
            .field("decode_error", &self.decode_error)
            .field("uninterruptible", &self.uninterruptible)
            .field("raw", &self.raw)
            .finish_non_exhaustive()
    }
}

/// A request whose parts have not been decoded yet.
#[derive(Debug)]
pub(crate) struct Incoming {
    /// The matched path parameters, already percent-decoded.
    pub(crate) path_params: Vec<(String, String)>,
    /// The request's method, URI, version, headers and extensions.
    pub(crate) parts: http::request::Parts,
    /// The request body, as it arrived.
    pub(crate) body: Body,
}

/// A response with only a status.
pub(crate) fn status_response(status: StatusCode) -> HttpResponse<Body> {
    let mut response = HttpResponse::new(Body::empty());
    *response.status_mut() = status;
    response
}

/// Turns a part's decode failure into a [`DecodeError`].
fn decode_part<T>(result: Result<T, String>, location: DecodeLocation) -> Result<T, DecodeError> {
    result.map_err(|message| DecodeError::new(location, message))
}

/// The decoded path, query and headers of an input.
#[allow(clippy::type_complexity)]
type DecodedParts<In> = (
    <In as InputType>::Path,
    <In as InputType>::Query,
    <In as InputType>::Headers,
);

/// Decodes the path, query and headers into the handler's values.
///
/// Parts the endpoint doesn't declare are never looked at.
fn decode_parts<In: InputType>(
    input: &InputMeta,
    path_params: Vec<(String, String)>,
    parts: &http::request::Parts,
) -> Result<DecodedParts<In>, DecodeError> {
    let path = decode_part(
        codec::from_pairs::<In::Path>(path_params, input.path()),
        DecodeLocation::Path,
    )?;
    let query_pairs = match (input.query(), parts.uri.query()) {
        (Some(_), Some(query)) => codec::parse_query(query),
        _ => Vec::new(),
    };
    let query = decode_part(
        codec::from_pairs::<In::Query>(query_pairs, input.query()),
        DecodeLocation::Query,
    )?;
    let typed_headers = if input.headers().is_some() {
        decode_part(
            codec::from_headers_with::<In::Headers>(&parts.headers, input.headers()),
            DecodeLocation::Headers,
        )?
    } else {
        decode_part(
            codec::from_pairs::<In::Headers>(Vec::new(), None),
            DecodeLocation::Headers,
        )?
    };
    Ok((path, query, typed_headers))
}

/// Decodes every request part into the handler's [`Request`].
///
/// Parts the endpoint doesn't declare are never looked at, and the payload is
/// decoded last so a bad path or query fails before the body is read.
async fn decode_request<In: InputType>(
    input: &InputMeta,
    incoming: Incoming,
    decode_errors: DecodeErrors,
) -> Result<Request<In>, HttpResponse<Body>> {
    let Incoming {
        path_params,
        parts,
        body,
    } = incoming;

    let (alternative, index) = match input.payload() {
        Some(payload) => match_media(&payload, parts.headers.get(header::CONTENT_TYPE))
            .ok_or_else(|| status_response(StatusCode::UNSUPPORTED_MEDIA_TYPE))?,
        None => (0, 0),
    };

    let (path, query, headers) = decode_parts::<In>(input, path_params, &parts)
        .map_err(|error| decode_errors.response(&error))?;

    let cx = DecodeCx {
        alternative,
        index,
        limits: input.payload().map(PayloadMeta::limits).unwrap_or_default(),
        content_type: parts.headers.get(header::CONTENT_TYPE).cloned(),
    };
    let payload = match In::Payload::decode(body, cx).await {
        Ok(payload) => payload,
        Err(PayloadError::TooLarge) => return Err(status_response(StatusCode::PAYLOAD_TOO_LARGE)),
        Err(PayloadError::Decode(message)) => {
            return Err(decode_errors.response(&DecodeError::new(DecodeLocation::Body, message)));
        }
        Err(PayloadError::Read(error)) => {
            return Err(
                decode_errors.response(&DecodeError::new(DecodeLocation::Body, error.to_string()))
            );
        }
    };

    Ok(Request {
        path,
        query,
        headers,
        payload,
        provided: Provided::new(Nil),
        cookies: cookie::values(&parts.headers),
        raw: parts,
    })
}

/// Decodes the path, query and headers but leaves the body undecoded.
fn decode_raw<In: InputType>(
    input: &InputMeta,
    incoming: Incoming,
    decode_errors: DecodeErrors,
) -> impl Future<Output = Result<RawRequest<In>, HttpResponse<Body>>> + Send {
    let Incoming {
        path_params,
        parts,
        body,
    } = incoming;
    let decoded = decode_parts::<In>(input, path_params, &parts)
        .map_err(|error| decode_errors.response(&error));
    std::future::ready(decoded.map(|(path, query, headers)| RawRequest {
        path,
        query,
        headers,
        body,
        provided: Provided::new(Nil),
        cookies: cookie::values(&parts.headers),
        raw: parts,
    }))
}

/// How a handler's request is prepared from the incoming request.
pub(crate) trait HandlerMode<In: InputType>: Send + Sync + 'static {
    /// What the handler receives, with the provided values `P`.
    type Request<P: Send + 'static>: Send + 'static;

    /// Decodes the request, or answers it with an error response.
    fn decode(
        input: &InputMeta,
        incoming: Incoming,
        decode_errors: DecodeErrors,
    ) -> impl Future<Output = Result<Self::Request<Nil>, HttpResponse<Body>>> + Send;

    /// Attaches the values the middleware provided.
    fn provide<P: Send + 'static>(request: Self::Request<Nil>, provided: P) -> Self::Request<P>;
}

/// Decodes every part, including the payload.
pub(crate) struct Decoded;

/// Decodes the path, query and headers, leaving the body as it arrived.
pub(crate) struct Undecoded;

impl<In: InputType + 'static> HandlerMode<In> for Decoded {
    type Request<P: Send + 'static> = Request<In, P>;

    fn decode(
        input: &InputMeta,
        incoming: Incoming,
        decode_errors: DecodeErrors,
    ) -> impl Future<Output = Result<Self::Request<Nil>, HttpResponse<Body>>> + Send {
        decode_request::<In>(input, incoming, decode_errors)
    }

    fn provide<P: Send + 'static>(request: Request<In>, provided: P) -> Request<In, P> {
        let Request {
            path,
            query,
            headers,
            payload,
            provided: _,
            raw,
            cookies,
        } = request;
        Request {
            path,
            query,
            headers,
            payload,
            provided: Provided::new(provided),
            raw,
            cookies,
        }
    }
}

impl<In: InputType + 'static> HandlerMode<In> for Undecoded {
    type Request<P: Send + 'static> = RawRequest<In, P>;

    fn decode(
        input: &InputMeta,
        incoming: Incoming,
        decode_errors: DecodeErrors,
    ) -> impl Future<Output = Result<Self::Request<Nil>, HttpResponse<Body>>> + Send {
        decode_raw::<In>(input, incoming, decode_errors)
    }

    fn provide<P: Send + 'static>(request: RawRequest<In>, provided: P) -> RawRequest<In, P> {
        let RawRequest {
            path,
            query,
            headers,
            body,
            provided: _,
            raw,
            cookies,
        } = request;
        RawRequest {
            path,
            query,
            headers,
            body,
            provided: Provided::new(provided),
            raw,
            cookies,
        }
    }
}

/// What the response encoders need from the request.
pub(crate) struct Negotiation {
    accept: Option<HeaderValue>,
    upgrade: bool,
    protocols: Option<HeaderValue>,
    timer: Option<Timer>,
}

impl Negotiation {
    pub(crate) fn of(request: &Incoming) -> Self {
        let headers = &request.parts.headers;
        Self {
            accept: headers.get(header::ACCEPT).cloned(),
            upgrade: ws::is_handshake(headers),
            protocols: headers.get(header::SEC_WEBSOCKET_PROTOCOL).cloned(),
            timer: request.parts.extensions.get::<Timer>().cloned(),
        }
    }
}

/// Encodes `value` with the metadata for its type.
///
/// A value whose type isn't declared, which happens for `Responses::empty`,
/// is answered with `fallback` and no body. A raw response is sent unchanged.
/// The union's extra headers are appended in every case.
pub(crate) fn encode_selected(
    metas: &[ResponseMeta],
    parts: ResponseParts,
    negotiation: &Negotiation,
    fallback: StatusCode,
) -> HttpResponse<Body> {
    let ResponseParts { value, headers } = parts;

    let mut response = match value.downcast::<crate::union::RawResponse>() {
        Ok(raw) => raw.0,
        Err(value) => {
            encode_typed(metas, value, negotiation).unwrap_or_else(|| status_response(fallback))
        }
    };
    headers.append_to(response.headers_mut());
    response
}

/// Encodes a declared response value, or returns `None` if its type isn't
/// declared.
fn encode_typed(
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

    /// The state type the handler takes, if any.
    fn state(&self) -> Option<StateKey>;

    /// Decodes `request`, calls the handler with the values in `cx` and
    /// encodes the result.
    fn call(
        self: Arc<Self>,
        request: Incoming,
        decode_errors: DecodeErrors,
        state: Option<Arc<dyn Any + Send + Sync>>,
        cx: Context,
    ) -> BoxFuture<HttpResponse<Body>>;
}

#[allow(clippy::large_types_passed_by_value)]
pub(crate) struct HandlerAdapter<F, In, P, Out, Err, M> {
    pub(crate) handler: F,
    pub(crate) input: InputMeta,
    pub(crate) responses: Vec<ResponseMeta>,
    pub(crate) errors: Vec<ResponseMeta>,
    #[allow(clippy::type_complexity)]
    pub(crate) _marker: PhantomData<fn(In, P, M) -> (Out, Err)>,
}

impl<F, Fut, In, P, Out, Err, M> ErasedHandler for HandlerAdapter<F, In, P, Out, Err, M>
where
    F: Fn(M::Request<P>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Responses<Out>, Errors<Err>>> + Send + 'static,
    In: InputType + 'static,
    P: TakeValues,
    M: HandlerMode<In>,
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

    fn state(&self) -> Option<StateKey> {
        None
    }

    fn call(
        self: Arc<Self>,
        request: Incoming,
        decode_errors: DecodeErrors,
        _state: Option<Arc<dyn Any + Send + Sync>>,
        mut cx: Context,
    ) -> BoxFuture<HttpResponse<Body>> {
        Box::pin(async move {
            let negotiation = Negotiation::of(&request);
            // The endpoint's stack provides every value `P` names: `handle`
            // checks the stack and every layer has to call `Next::run` with
            // what it provides.
            let Some(provided) = P::take(&mut cx) else {
                return status_response(StatusCode::INTERNAL_SERVER_ERROR);
            };
            let request = match M::decode(&self.input, request, decode_errors).await {
                Ok(request) => M::provide(request, provided),
                Err(response) => return response,
            };

            match (self.handler)(request).await {
                Ok(responses) => encode_selected(
                    &self.responses,
                    responses.into_parts(),
                    &negotiation,
                    StatusCode::NO_CONTENT,
                ),
                Err(errors) => encode_selected(
                    &self.errors,
                    errors.into_parts(),
                    &negotiation,
                    StatusCode::INTERNAL_SERVER_ERROR,
                ),
            }
        })
    }
}

/// A handler adapter that takes a state value before the request.
#[allow(clippy::large_types_passed_by_value)]
pub(crate) struct StateHandlerAdapter<F, In, Out, Err, M, S> {
    pub(crate) handler: F,
    pub(crate) input: InputMeta,
    pub(crate) responses: Vec<ResponseMeta>,
    pub(crate) errors: Vec<ResponseMeta>,
    #[allow(clippy::type_complexity)]
    pub(crate) _marker: PhantomData<fn(In, S, M) -> (Out, Err)>,
}

impl<F, Fut, In, Out, Err, M, S> ErasedHandler for StateHandlerAdapter<F, In, Out, Err, M, S>
where
    F: Fn(State<S>, M::Request<Nil>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Responses<Out>, Errors<Err>>> + Send + 'static,
    In: InputType + 'static,
    M: HandlerMode<In>,
    Out: 'static,
    Err: 'static,
    S: Clone + Send + Sync + 'static,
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

    fn state(&self) -> Option<StateKey> {
        Some(StateKey::of::<S>())
    }

    fn call(
        self: Arc<Self>,
        request: Incoming,
        decode_errors: DecodeErrors,
        state: Option<Arc<dyn Any + Send + Sync>>,
        _cx: Context,
    ) -> BoxFuture<HttpResponse<Body>> {
        Box::pin(async move {
            let negotiation = Negotiation::of(&request);
            let request = match M::decode(&self.input, request, decode_errors).await {
                Ok(request) => request,
                Err(response) => return response,
            };
            // Validation catches a missing state before a router is served.
            // An unvalidated router still answers rather than panicking.
            let Some(state) = state else {
                return status_response(StatusCode::INTERNAL_SERVER_ERROR);
            };
            let Ok(state) = state.downcast::<S>() else {
                return status_response(StatusCode::INTERNAL_SERVER_ERROR);
            };
            let state = State((*state).clone());

            match (self.handler)(state, request).await {
                Ok(responses) => encode_selected(
                    &self.responses,
                    responses.into_parts(),
                    &negotiation,
                    StatusCode::NO_CONTENT,
                ),
                Err(errors) => encode_selected(
                    &self.errors,
                    errors.into_parts(),
                    &negotiation,
                    StatusCode::INTERNAL_SERVER_ERROR,
                ),
            }
        })
    }
}
