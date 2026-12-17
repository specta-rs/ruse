use std::{
    any::Any, borrow::Cow, cell::OnceCell, fmt, future::Future, marker::PhantomData, pin::Pin,
    sync::Arc,
};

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
///
/// A closure handler never names this type: it takes it from the endpoint.
/// A named handler function writes [`RequestOf<Api>`](crate::RequestOf), or
/// `Request<In>` for an endpoint without middleware.
///
/// # Examples
///
/// ```
/// use ruse::{Endpoint, Headers, Json, Path, Query, Responses, Router, response};
///
/// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// struct UserPath {
///     id: u32,
/// }
///
/// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// struct NotifyQuery {
///     dry_run: Option<bool>,
/// }
///
/// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// struct TraceHeaders {
///     #[serde(rename = "x-request-id")]
///     request_id: Option<String>,
/// }
///
/// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// struct Message {
///     text: String,
/// }
///
/// const NOTIFY_USER: Endpoint<
///     (Path<UserPath>, Query<NotifyQuery>, Headers<TraceHeaders>, Json<Message>),
///     response::Accepted,
/// > = Endpoint::post("notifyUser", "/users/:id/notify");
///
/// let notify_user = NOTIFY_USER.handle(|req| async move {
///     // Anything the typed parts don't cover is still available.
///     let _user_agent = req.raw().headers.get("user-agent");
///
///     let id: u32 = req.path.id;
///     let dry_run: bool = req.query.dry_run.unwrap_or(false);
///     let request_id: Option<&str> = req.headers.request_id.as_deref();
///     let text: String = req.payload.text;
///     # let _ = (id, dry_run, request_id, text);
///     Ok(Responses::new(()))
/// });
/// # Router::new().with(notify_user).validate().unwrap();
/// ```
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
    cookies: OnceCell<Vec<(String, String)>>,
}

impl<In: InputType, P> Request<In, P> {
    /// The request's `http::request::Parts`: method, URI, version, headers
    /// and extensions.
    ///
    /// This is the escape hatch for anything the typed parts don't describe,
    /// such as a header the endpoint doesn't declare or an extension an
    /// adapter inserted. The body isn't here: it's already been decoded into
    /// [`payload`](Self::payload), or use [`Raw`](crate::Raw) to receive it
    /// undecoded.
    pub fn raw(&self) -> &http::request::Parts {
        &self.raw
    }

    /// The value of the request's `name` cookie, if it sent one.
    ///
    /// Cookies aren't an input part. This reads the `Cookie` headers, unquotes
    /// a quoted value and percent-decodes it, so a value set with
    /// [`Cookie`](crate::Cookie) round-trips. When the same name is sent
    /// more than once, the first value is returned.
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{Body, Endpoint, Responses, Router, StatusCode, response};
    ///
    /// const THEME: Endpoint<(), response::Ok<String>> = Endpoint::get("theme", "/theme");
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = Router::new().with(THEME.handle(|req| async move {
    ///     let theme = req.cookie("theme").unwrap_or("light").to_owned();
    ///     Ok(Responses::new(theme))
    /// }));
    ///
    /// let request = http::Request::get("/theme")
    ///     .header("cookie", "session=abc; theme=dark")
    ///     .body(Body::empty())
    ///     .unwrap();
    /// let response = router.handle(request).await;
    /// assert_eq!(response.status(), StatusCode::OK);
    /// assert_eq!(response.into_body().collect().await.unwrap(), "\"dark\"");
    /// # }
    /// ```
    pub fn cookie(&self, name: &str) -> Option<&str> {
        let cookies = self
            .cookies
            .get_or_init(|| cookie::values(&self.raw.headers));
        cookie::find(cookies, name)
    }
}

impl<In: InputType, P> fmt::Debug for Request<In, P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Request").finish_non_exhaustive()
    }
}

/// An endpoint with its handler attached and its types erased.
///
/// This is what [`Endpoint::handle`](crate::Endpoint::handle) returns for an
/// endpoint without a group and what [`Router::with`](crate::Router::with)
/// accepts. A grouped endpoint is wrapped in a [`Handled<G>`](crate::Handled)
/// instead, which only [`Group::with`](crate::Group::with) accepts; inside
/// the router it is an `ErasedEndpoint` too.
///
/// The runtime metadata stays available for validation, routing and
/// `OpenAPI` generation: [`Router::endpoints`](crate::Router::endpoints)
/// lists them, which is what [`ruse-openapi`](https://docs.rs/ruse-openapi)
/// and [`ServerLayer`](crate::ServerLayer)s read. The getters return the
/// endpoint as the router serves it, so they reflect group, `nest` and
/// `merge` once the endpoint is in a router.
///
/// # Examples
///
/// ```
/// use ruse::{Endpoint, Method, Path, Responses, Router, response};
///
/// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// struct UserPath {
///     id: u32,
/// }
///
/// const DELETE_USER: Endpoint<Path<UserPath>> = Endpoint::delete("deleteUser", "/users/:id");
///
/// let router = Router::new().nest(
///     "/v1",
///     Router::new().with(DELETE_USER.handle(|_req| async { Ok(Responses::empty()) })),
/// );
///
/// let endpoint = &router.endpoints()[0];
/// assert_eq!(endpoint.method(), Method::Delete);
/// assert_eq!(endpoint.operation_id(), "deleteUser");
/// assert_eq!(endpoint.path(), "/v1/users/:id");
/// assert_eq!(endpoint.endpoint_path(), "/users/:id");
/// assert_eq!(endpoint.path_params().collect::<Vec<_>>(), ["id"]);
/// ```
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
}

impl fmt::Debug for EndpointScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EndpointScope")
            .field("annotations", &self.annotations)
            .field("decode_error", &self.decode_error)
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
    /// It has `:name` path parameters. This is what the router matches
    /// requests against: the endpoint's path behind its own
    /// [`prefix`](crate::Endpoint::prefix), its group's
    /// [`PREFIX`](crate::GroupDef::PREFIX) and every
    /// [`nest`](crate::Router::nest) prefix, outermost first.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The endpoint's path as its type defines it, before `nest` prefixes.
    ///
    /// This is the path written on the endpoint with its
    /// [`Endpoint::prefix`](crate::Endpoint::prefix) and its group's
    /// [`GroupDef::PREFIX`](crate::GroupDef::PREFIX), which the endpoint's
    /// type determines. Routers that adopt the endpoint with
    /// [`nest`](crate::Router::nest) only change [`path`](Self::path). It's
    /// what the client and [`Routes`](crate::client::Routes) identify an
    /// endpoint by.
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
    ///
    /// It's set when the endpoint's [`Group`](crate::Group) is added to a
    /// router, so it's `None` for an ungrouped endpoint.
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

    /// The request parts' runtime metadata: the path, query and header
    /// schemas and the payload's media types and limits.
    pub fn input(&self) -> InputMeta {
        self.handler.input()
    }

    /// The declared success responses, in declaration order.
    pub fn responses(&self) -> &[ResponseMeta] {
        self.handler.responses()
    }

    /// The declared errors: the endpoint's own, then its middleware's,
    /// outermost first.
    ///
    /// A router's or group's [`on_decode_error`](crate::Router::on_decode_error)
    /// replacement isn't added here; the endpoint declares it itself.
    pub fn errors(&self) -> &[ResponseMeta] {
        self.handler.errors()
    }

    /// The endpoint's own annotations, attached with
    /// [`Endpoint::annotate`](crate::Endpoint::annotate).
    ///
    /// Group and router defaults aren't included; use
    /// [`annotation`](Self::annotation) or
    /// [`annotation_scopes`](Self::annotation_scopes) to resolve them.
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
    /// True when the endpoint's payload is [`Raw`](crate::Raw), which hands
    /// the body over undecoded. A raw endpoint never checks the request's
    /// content type or body size, so it never answers `415` or `413` itself.
    pub const fn is_raw(&self) -> bool {
        self.raw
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

    /// Decodes a request, calls the handler and encodes the result.
    pub(crate) fn call(
        &self,
        request: Incoming,
        decode_errors: DecodeErrors,
    ) -> BoxFuture<HttpResponse<Body>> {
        if self.middleware.is_empty() {
            return self
                .handler
                .clone()
                .call(request, decode_errors, Context::new());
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

    /// The endpoint's security requirements, outermost middleware first.
    ///
    /// Each item is one security middleware's schemes, any one of which
    /// satisfies it; every item must be satisfied. An endpoint without
    /// security middleware has none. `OpenAPI` exporters turn this into the
    /// operation's `security` list.
    pub fn security(&self) -> impl Iterator<Item = &'static [crate::security::SchemeMeta]> + '_ {
        self.middleware
            .iter()
            .map(|slot| slot.security)
            .filter(|schemes| !schemes.is_empty())
    }

    /// The OAuth scopes required by this endpoint's middleware, outermost
    /// first.
    ///
    /// They come from each middleware's
    /// [`SCOPES`](crate::Middleware::SCOPES).
    pub fn scopes(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.middleware
            .iter()
            .flat_map(|slot| slot.scopes.iter().copied())
    }

    /// The endpoint's security requirements with the scopes each middleware
    /// requires, outermost middleware first.
    ///
    /// Each item is one security middleware's schemes and its required
    /// scopes. `OpenAPI` exporters turn this into the operation's `security`
    /// list.
    #[doc(hidden)]
    pub fn security_with_scopes(
        &self,
    ) -> impl Iterator<
        Item = (
            &'static [crate::security::SchemeMeta],
            &'static [&'static str],
        ),
    > + '_ {
        self.middleware
            .iter()
            .filter(|slot| !slot.security.is_empty())
            .map(|slot| (slot.security, slot.scopes))
    }

    /// The names of the endpoint's middleware, outermost first.
    ///
    /// The API's middleware come first, then the group's, then the
    /// endpoint's own. Each name is the declaration's
    /// [`type_name`](std::any::type_name), so it's meant for diagnostics
    /// rather than matching.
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

/// Decode metadata derived from an endpoint's schemas once, when the handler
/// is attached, so requests don't rebuild `specta` type definitions.
pub(crate) struct DecodePlan {
    path_lists: Vec<String>,
    query_lists: Vec<String>,
    header_lists: Vec<String>,
    header_fields: Option<Vec<String>>,
}

impl DecodePlan {
    pub(crate) fn new(input: &InputMeta) -> Self {
        Self {
            path_lists: input
                .path()
                .map(crate::validate::list_fields)
                .unwrap_or_default(),
            query_lists: input
                .query()
                .map(crate::validate::list_fields)
                .unwrap_or_default(),
            header_lists: input
                .headers()
                .map(crate::validate::list_fields)
                .unwrap_or_default(),
            header_fields: input.headers().and_then(codec::header_fields),
        }
    }
}

/// Decodes the path, query and headers into the handler's values.
///
/// Parts the endpoint doesn't declare are never looked at.
fn decode_parts<In: InputType>(
    input: &InputMeta,
    plan: &DecodePlan,
    path_params: Vec<(String, String)>,
    parts: &http::request::Parts,
) -> Result<DecodedParts<In>, DecodeError> {
    let path = decode_part(
        codec::from_pairs_with::<In::Path>(path_params, &plan.path_lists),
        DecodeLocation::Path,
    )?;
    let query_pairs = match (input.query(), parts.uri.query()) {
        (Some(_), Some(query)) => codec::parse_query(query),
        _ => Vec::new(),
    };
    let query = decode_part(
        codec::from_pairs_with::<In::Query>(query_pairs, &plan.query_lists),
        DecodeLocation::Query,
    )?;
    let typed_headers = if input.headers().is_some() {
        decode_part(
            codec::from_headers_with_fields::<In::Headers>(
                &parts.headers,
                plan.header_fields.as_deref(),
                &plan.header_lists,
            ),
            DecodeLocation::Headers,
        )?
    } else {
        decode_part(
            codec::from_pairs_with::<In::Headers>(Vec::new(), &[]),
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
    plan: &DecodePlan,
    incoming: Incoming,
    decode_errors: DecodeErrors,
) -> Result<Request<In>, HttpResponse<Body>> {
    let Incoming {
        path_params,
        parts,
        body,
    } = incoming;

    // A raw payload reads the body itself, so the request's content type is
    // not checked (and there is no 415 response to answer with).
    let (alternative, index) = match input.payload() {
        Some(payload) if !input.raw() => {
            match_media(&payload, parts.headers.get(header::CONTENT_TYPE))
                .ok_or_else(|| status_response(StatusCode::UNSUPPORTED_MEDIA_TYPE))?
        }
        Some(_) | None => (0, 0),
    };

    let (path, query, headers) = decode_parts::<In>(input, plan, path_params, &parts)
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
        cookies: OnceCell::new(),
        raw: parts,
    })
}

/// Attaches the values the middleware provided to a decoded request.
fn provide<In: InputType, P: Send + 'static>(request: Request<In>, provided: P) -> Request<In, P> {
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

    /// Decodes `request`, calls the handler with the values in `cx` and
    /// encodes the result.
    fn call(
        self: Arc<Self>,
        request: Incoming,
        decode_errors: DecodeErrors,
        cx: Context,
    ) -> BoxFuture<HttpResponse<Body>>;
}

#[allow(clippy::large_types_passed_by_value)]
pub(crate) struct HandlerAdapter<F, In, P, Out, Err> {
    pub(crate) handler: F,
    pub(crate) input: InputMeta,
    pub(crate) decode: DecodePlan,
    pub(crate) responses: Vec<ResponseMeta>,
    pub(crate) errors: Vec<ResponseMeta>,
    #[allow(clippy::type_complexity)]
    pub(crate) _marker: PhantomData<fn(In, P) -> (Out, Err)>,
}

impl<F, Fut, In, P, Out, Err> ErasedHandler for HandlerAdapter<F, In, P, Out, Err>
where
    F: Fn(Request<In, P>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Responses<Out>, Errors<Err>>> + Send + 'static,
    In: InputType + 'static,
    P: TakeValues,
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

    fn call(
        self: Arc<Self>,
        request: Incoming,
        decode_errors: DecodeErrors,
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
            let request =
                match decode_request::<In>(&self.input, &self.decode, request, decode_errors).await
                {
                    Ok(request) => provide(request, provided),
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
