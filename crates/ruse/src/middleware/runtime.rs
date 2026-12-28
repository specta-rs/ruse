//! Running middleware: implementations, the chain and provided values.

use std::{
    any::{Any, TypeId},
    cell::OnceCell,
    fmt,
    future::Future,
    marker::PhantomData,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use futures_util::FutureExt;

use http::{HeaderMap, Method, Response as HttpResponse, StatusCode, Uri};

use crate::{
    body::Body,
    cookie,
    decode_error::DecodeErrors,
    handler::{
        BoxFuture, ErasedHandler, Incoming, Negotiation, NegotiationNeeds, ResponseFuture,
        encode_selected,
    },
    meta::ResponseMeta,
    peer::PeerAddr,
    union::{Errors, ResponseSet},
};

use super::{
    Middleware,
    list::{Cons, Has, Nil, TypeList},
};

/// The values provided so far in one request, by type.
///
/// Middleware insert what they provide and read what they require; the
/// handler takes what it reads from `req.provided`. A request has a handful
/// of values at most, so it's a list rather than a map. Users never see it.
#[doc(hidden)]
#[derive(Default)]
pub struct Context {
    values: Vec<(TypeId, Box<dyn Any + Send + Sync>)>,
}

impl Context {
    /// No values.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn insert<T: Send + Sync + 'static>(&mut self, value: T) {
        self.values.push((TypeId::of::<T>(), Box::new(value)));
    }

    pub(crate) fn get<T: 'static>(&self) -> Option<&T> {
        let id = TypeId::of::<T>();
        self.values
            .iter()
            .find(|(key, _)| *key == id)
            .and_then(|(_, value)| value.downcast_ref())
    }

    fn take<T: 'static>(&mut self) -> Option<T> {
        let id = TypeId::of::<T>();
        let index = self.values.iter().position(|(key, _)| *key == id)?;
        let (_, value) = self.values.swap_remove(index);
        value.downcast().ok().map(|value| *value)
    }
}

impl fmt::Debug for Context {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Context")
            .field("values", &self.values.len())
            .finish()
    }
}

/// A list of values a middleware hands on with [`Next::run`].
///
/// Every value must be `Send + Sync + 'static`, so the handler and later
/// middleware can hold it across an `.await`. Users never implement it.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "a provided value must be `Send + Sync + 'static`",
    label = "can't be provided"
)]
pub trait ProvideValues {
    /// Inserts every value.
    fn provide(self, cx: &mut Context);
}

impl ProvideValues for Nil {
    fn provide(self, _: &mut Context) {}
}

impl<H: Send + Sync + 'static, T: ProvideValues> ProvideValues for Cons<H, T> {
    fn provide(self, cx: &mut Context) {
        cx.insert(self.0);
        self.1.provide(cx);
    }
}

/// A list of values the handler takes out of the request's [`Context`].
/// Users never implement it.
#[doc(hidden)]
pub trait TakeValues: Sized + Send + 'static {
    /// Takes every value, or `None` if one is missing.
    fn take(cx: &mut Context) -> Option<Self>;

    /// The value when no middleware provides anything, if that's the
    /// declaration's whole list.
    fn none() -> Option<Self> {
        None
    }
}

impl TakeValues for Nil {
    fn take(_: &mut Context) -> Option<Self> {
        Some(Nil)
    }

    fn none() -> Option<Self> {
        Some(Nil)
    }
}

impl<H: Send + Sync + 'static, T: TakeValues> TakeValues for Cons<H, T> {
    fn take(cx: &mut Context) -> Option<Self> {
        let head = cx.take::<H>()?;
        Some(Cons(head, T::take(cx)?))
    }
}

/// The request as a middleware sees it: before decoding.
///
/// It has the method, URI, headers, extensions, matched path parameters and
/// the body as it arrived. Middleware runs before the endpoint's parts are
/// decoded, so it can reject a request before its body is read. Changes made
/// here, such as an added header, are what the next middleware and the
/// handler see once it's passed to [`Next::run`].
///
/// # Examples
///
/// A layer that copies an `x-api-version` header into a provided value,
/// defaulting to `1`:
///
/// ```
/// use http::Response as HttpResponse;
/// use ruse::{Body, Errors, Layer, LayerRequest, Middleware, Next, Input};
///
/// struct ApiVersion(u32);
///
/// struct Versioned;
/// impl Middleware for Versioned {
///     type Provides = (ApiVersion,);
///     type Requires = ();
///     type Errors = ();
///     type Security = ();
/// }
///
/// struct VersionedLayer;
/// impl Layer for VersionedLayer {
///     type Middleware = Versioned;
///
///     async fn call(
///         &self,
///         request: LayerRequest,
///         next: Next<Versioned>,
///     ) -> Result<HttpResponse<Body>, Errors<()>> {
///         let version = request
///             .headers()
///             .get("x-api-version")
///             .and_then(|value| value.to_str().ok()?.parse().ok())
///             .unwrap_or(1);
///         Ok(next.run(request, (ApiVersion(version),)).await)
///     }
/// }
/// ```
pub struct LayerRequest {
    request: Incoming,
    decoded_params: OnceCell<Vec<String>>,
    chain: Arc<RequestChain>,
}

impl LayerRequest {
    fn new(request: Incoming, chain: Arc<RequestChain>) -> Self {
        Self {
            request,
            decoded_params: OnceCell::new(),
            chain,
        }
    }

    /// Changes the response once the endpoint's middleware stack has
    /// produced it.
    ///
    /// Hooks run in the order they were registered, after every layer has
    /// returned, on whatever response the stack ends with: the handler's
    /// response, a handler or inner middleware error, a decode error, or
    /// this layer's own error. A hook sees any response produced after it
    /// was registered, including ones that never reached the handler.
    /// [`ServerLayer`](crate::ServerLayer)s wrap the stack, so they see the
    /// changed response. Registering no hooks costs nothing.
    ///
    /// A layer that returns its own error can't add headers to it any other
    /// way, so this is how a `401` gets a `WWW-Authenticate` header:
    ///
    /// ```
    /// use http::{HeaderValue, Response as HttpResponse, header};
    /// use ruse::{Body, Errors, Layer, LayerRequest, Middleware, Next, errors, response};
    ///
    /// struct RequireToken;
    /// impl Middleware for RequireToken {
    ///     type Provides = ();
    ///     type Requires = ();
    ///     type Errors = response::Of<errors::Unauthorized>;
    ///     type Security = ();
    /// }
    ///
    /// struct RequireTokenLayer;
    /// impl Layer for RequireTokenLayer {
    ///     type Middleware = RequireToken;
    ///
    ///     async fn call(
    ///         &self,
    ///         mut request: LayerRequest,
    ///         next: Next<RequireToken>,
    ///     ) -> Result<HttpResponse<Body>, Errors<response::Of<errors::Unauthorized>>> {
    ///         if !request.headers().contains_key(header::AUTHORIZATION) {
    ///             request.on_response(|parts| {
    ///                 parts
    ///                     .headers
    ///                     .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    ///             });
    ///             return Err(Errors::new(errors::Unauthorized));
    ///         }
    ///         Ok(next.run(request, ()).await)
    ///     }
    /// }
    /// ```
    pub fn on_response(&mut self, hook: impl FnOnce(&mut http::response::Parts) + Send + 'static) {
        self.chain.hooks.push(Box::new(hook));
    }

    /// How many hooks the request has so far.
    pub(crate) fn hook_count(&self) -> usize {
        self.chain.hooks.len()
    }

    /// Drops the hooks registered after the first `len`.
    pub(crate) fn truncate_hooks(&self, len: usize) {
        self.chain.hooks.truncate(len);
    }

    /// The request's method.
    pub fn method(&self) -> &Method {
        &self.request.parts.method
    }

    /// The request's URI.
    pub fn uri(&self) -> &Uri {
        &self.request.parts.uri
    }

    /// The request's headers.
    pub fn headers(&self) -> &HeaderMap {
        &self.request.parts.headers
    }

    /// The request's headers, mutably.
    pub fn headers_mut(&mut self) -> &mut HeaderMap {
        &mut self.request.parts.headers
    }

    /// The request's [`http::request::Parts`], including its extensions.
    pub fn parts(&self) -> &http::request::Parts {
        &self.request.parts
    }

    /// The request's [`http::request::Parts`], mutably: use it to insert an
    /// extension or rewrite the URI for the rest of the stack.
    pub fn parts_mut(&mut self) -> &mut http::request::Parts {
        &mut self.request.parts
    }

    /// The address of the client's TCP connection, if an adapter accepted the
    /// request over TCP. See [`PeerAddr`] for what it is and isn't.
    pub fn peer_addr(&self) -> Option<PeerAddr> {
        self.parts().extensions.get::<PeerAddr>().copied()
    }

    /// The matched path parameter `name`, percent-decoded, or `None` if the
    /// route has no such parameter.
    ///
    /// For the route `/users/:id` and the request `/users/42`,
    /// `path_param("id")` is `Some("42")`. The value is the raw text; the
    /// endpoint's path part is decoded after middleware runs.
    pub fn path_param(&self, name: &str) -> Option<&str> {
        if let Some(value) = self.request.path_params.owned_param(name) {
            return Some(value);
        }
        let path = self.request.parts.uri.path();
        let raw = self.request.path_params.raw_param(path, name)?;
        if !raw.as_bytes().contains(&b'%') {
            return Some(raw);
        }
        let index = self.request.path_params.index_of(name)?;
        let decoded = self
            .decoded_params
            .get_or_init(|| self.request.path_params.decoded(path));
        decoded.get(index).map(String::as_str)
    }

    /// The value of the request's `name` cookie, if it sent one.
    ///
    /// When the request sends the cookie more than once, the first value is
    /// returned.
    pub fn cookie(&self, name: &str) -> Option<String> {
        let values = cookie::values(&self.request.parts.headers);
        cookie::find(&values, name).map(str::to_owned)
    }

    /// The request body, as it arrived.
    ///
    /// Reading it consumes it: the handler then decodes what's left, so a
    /// middleware that reads the body must put it back, for example with
    /// `*request.body_mut() = Body::from(bytes)`. Payload size limits are
    /// applied when the handler decodes it, not here.
    pub fn body_mut(&mut self) -> &mut Body {
        &mut self.request.body
    }
}

impl fmt::Debug for LayerRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LayerRequest")
            .field("method", self.method())
            .field("uri", self.uri())
            .finish_non_exhaustive()
    }
}

/// An implementation of the middleware declaration
/// [`Middleware`](Self::Middleware).
///
/// A declaration says what a middleware provides, requires and can fail
/// with; a layer does it. Supply one for every declaration an endpoint's
/// stack names: API-wide ones with [`Api::middleware`](crate::Api::middleware),
/// a group's with [`Group::middleware`](crate::Group::middleware) and an
/// endpoint's own with [`Endpoint::handle_with`](crate::Endpoint::handle_with).
/// A missing or extra layer fails to compile. One layer value serves every
/// request, concurrently, so mutable state needs interior mutability.
///
/// The layer either fails with one of the declaration's errors, which is
/// encoded like a handler's error (content negotiation included), or calls
/// [`Next::run`] with every value the declaration provides and returns the
/// response it gets back, changed if it likes. Dependencies such as a session
/// store are fields of the layer, not requirements. A security middleware
/// implements [`SecurityLayer`](crate::security::SecurityLayer) instead: it
/// checks each decoded credential and returns the provided values, and ruse
/// calls [`Next::run`] for it. Either kind can change the final response
/// with [`LayerRequest::on_response`].
///
/// # Examples
///
/// A layer that rejects requests over a fixed budget, with its own declared
/// error:
///
/// ```
/// use std::sync::atomic::{AtomicU32, Ordering};
///
/// use http::Response as HttpResponse;
/// use ruse::{
///     Body, Endpoint, Errors, HttpStatus, Layer, LayerRequest, Middleware, Next, Responses, Router, StatusCode, With, client::{Args, ClientError}, response, Input,
/// };
///
/// #[derive(Debug, serde::Deserialize, serde::Serialize, specta::Type)]
/// struct TooManyRequests {
///     limit: u32,
/// }
///
/// impl HttpStatus for TooManyRequests {
///     const STATUS: StatusCode = StatusCode::TOO_MANY_REQUESTS;
/// }
///
/// struct Budget;
/// impl Middleware for Budget {
///     type Provides = ();
///     type Requires = ();
///     type Errors = response::Of<TooManyRequests>;
///     type Security = ();
/// }
///
/// struct BudgetLayer {
///     limit: u32,
///     used: AtomicU32,
/// }
///
/// impl Layer for BudgetLayer {
///     type Middleware = Budget;
///
///     async fn call(
///         &self,
///         request: LayerRequest,
///         next: Next<Budget>,
///     ) -> Result<HttpResponse<Body>, Errors<response::Of<TooManyRequests>>> {
///         if self.used.fetch_add(1, Ordering::Relaxed) >= self.limit {
///             return Err(Errors::new(TooManyRequests { limit: self.limit }));
///         }
///         Ok(next.run(request, ()).await)
///     }
/// }
///
/// const PING: Endpoint<Input, response::Ok<String>, (), With<(), (Budget,)>> =
///     Endpoint::get("ping", "/ping");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let layer = BudgetLayer { limit: 1, used: AtomicU32::new(0) };
/// let router = Router::new().with(PING.handle_with((layer,), |_req| async {
///     Ok(Responses::new("pong".to_owned()))
/// }));
/// let client = ruse::test::client(router);
/// let none = || Args::new((), (), (), ruse::NoPayload);
///
/// assert!(PING.call(&client, none()).await.is_ok());
/// let Err(ClientError::Declared(errors)) = PING.call(&client, none()).await else {
///     panic!("expected the budget to run out");
/// };
/// assert_eq!(errors.take::<TooManyRequests, _>().unwrap().limit, 1);
/// # }
/// ```
///
/// # Compile errors
///
/// Supplying a layer whose declaration the group or API doesn't list, or
/// already has a layer for, fails with "type mismatch resolving
/// `<RateLimitLayer as Layer>::Middleware == SessionAuth`":
///
/// ```compile_fail,E0271
/// # use http::Response as HttpResponse;
/// # use ruse::{Body, Errors, Group, GroupDef, Layer, LayerRequest, Middleware, Next, Input};
/// struct SessionAuth;
/// impl Middleware for SessionAuth {
///     type Provides = ();
///     type Requires = ();
///     type Errors = ();
///     type Security = ();
/// }
///
/// struct RateLimit;
/// impl Middleware for RateLimit {
///     type Provides = ();
///     type Requires = ();
///     type Errors = ();
///     type Security = ();
/// }
///
/// struct RateLimitLayer;
/// impl Layer for RateLimitLayer {
///     type Middleware = RateLimit;
///     async fn call(&self, request: LayerRequest, next: Next<RateLimit>) -> Result<HttpResponse<Body>, Errors<()>> {
///         Ok(next.run(request, ()).await)
///     }
/// }
///
/// struct Users;
/// impl GroupDef for Users {
///     const ID: &'static str = "users";
///     type Api = ();
///     type Middleware = (SessionAuth,);
/// }
///
/// // `Users` doesn't declare `RateLimit`.
/// let _ = Group::<Users>::new().middleware(RateLimitLayer);
/// ```
///
/// The same mismatch is reported when
/// [`Endpoint::handle_with`](crate::Endpoint::handle_with) is given layers
/// that don't match the endpoint's own middleware exactly.
pub trait Layer: Send + Sync + 'static {
    /// The declaration this layer implements.
    type Middleware: Middleware;

    /// Handles one request: fails with one of the declaration's errors, or
    /// continues with [`Next::run`].
    ///
    /// Write it as an `async fn`; the returned future must be `Send`.
    fn call(
        &self,
        request: LayerRequest,
        next: Next<Self::Middleware>,
    ) -> impl Future<
        Output = Result<HttpResponse<Body>, Errors<<Self::Middleware as Middleware>::Errors>>,
    > + Send;
}

/// The rest of the stack after a middleware: later middleware, then the
/// handler.
///
/// A [`Layer`] receives it with each request. [`get`](Self::get) reads a
/// value the middleware requires, and [`run`](Self::run) continues with the
/// values it provides. Dropping it without calling `run` skips the rest of
/// the stack; a layer that does so should return one of its errors.
pub struct Next<M> {
    cx: Context,
    rest: Rest,
    _marker: PhantomData<fn() -> M>,
}

impl<M: Middleware> Next<M> {
    /// A value provided by a middleware outside this one.
    ///
    /// `T` must be in the declaration's `Requires`, which the endpoint's
    /// stack guarantees is provided before this middleware runs; asking for
    /// anything else fails to compile with "`T` is not in the list `…`".
    /// The index `I` is inferred: `let session: &Session = next.get();`.
    pub fn get<T: 'static, I>(&self) -> &T
    where
        <M::Requires as TypeList>::List: Has<T, I>,
    {
        self.cx
            .get::<T>()
            .expect("a required value is provided by outer middleware; the stack checks it")
    }

    /// The values provided so far.
    pub(crate) fn context(&self) -> &Context {
        &self.cx
    }

    /// The request's chain, for registering a response hook after
    /// [`run`](Self::run) has taken the request.
    pub(crate) fn chain(&self) -> Arc<RequestChain> {
        Arc::clone(&self.rest.chain)
    }

    /// Runs the rest of the stack with the values this middleware provides.
    ///
    /// `provided` is the declaration's `Provides` tuple, so every value has
    /// to be supplied: `()` for none, `(session,)` for one. The response is
    /// the encoded result of the rest of the stack, including the handler's
    /// and inner middleware's errors; a middleware can add headers to it.
    pub fn run(
        self,
        request: LayerRequest,
        provided: M::Provides,
    ) -> impl Future<Output = HttpResponse<Body>> + Send + 'static
    where
        <M::Provides as TypeList>::List: ProvideValues,
    {
        let mut cx = self.cx;
        provided.into_list().provide(&mut cx);
        self.rest.run(request.request, cx)
    }
}

impl<M> fmt::Debug for Next<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Next").finish_non_exhaustive()
    }
}

/// A type-erased [`Layer`].
pub(crate) trait ErasedLayer: Send + Sync + 'static {
    fn call(
        self: Arc<Self>,
        request: Incoming,
        cx: Context,
        rest: Rest,
    ) -> BoxFuture<HttpResponse<Body>>;
}

struct LayerAdapter<L> {
    layer: L,
    errors: Vec<ResponseMeta>,
    needs: NegotiationNeeds,
}

impl<L: Layer> ErasedLayer for LayerAdapter<L> {
    fn call(
        self: Arc<Self>,
        request: Incoming,
        cx: Context,
        rest: Rest,
    ) -> BoxFuture<HttpResponse<Body>> {
        Box::pin(async move {
            let negotiation = Negotiation::of(&request, self.needs);
            // `rest` starts after this layer, so the outermost layer sees 1.
            let outermost = rest.index == 1;
            let chain = Arc::clone(&rest.chain);
            let next = Next {
                cx,
                rest,
                _marker: PhantomData,
            };
            let request = LayerRequest::new(request, Arc::clone(&chain));
            // A panic in this layer becomes a `500` here, so the layers
            // outside it get a response and the hooks still run.
            let result = match catch_unwind(AssertUnwindSafe(|| self.layer.call(request, next))) {
                Ok(future) => AssertUnwindSafe(future).catch_unwind().await,
                Err(payload) => Err(payload),
            };
            let response = match result {
                Ok(Ok(response)) => response,
                Ok(Err(errors)) => encode_selected::<<L::Middleware as Middleware>::Errors>(
                    &self.errors,
                    errors.into_parts(),
                    negotiation.as_deref(),
                    StatusCode::INTERNAL_SERVER_ERROR,
                ),
                Err(payload) => crate::panic::response(payload),
            };
            // Every inner layer and the handler have returned: this is the
            // stack's final response.
            if outermost {
                chain.hooks.apply(response)
            } else {
                response
            }
        })
    }
}

/// Where a middleware is declared, which decides who supplies its layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Level {
    /// [`ApiDef::Middleware`](super::ApiDef::Middleware).
    Api,
    /// [`GroupDef::Middleware`](super::GroupDef::Middleware).
    Group,
    /// [`With`](super::With) on the endpoint.
    Endpoint,
}

/// One middleware in an endpoint's stack and, once supplied, its layer.
#[derive(Clone)]
pub(crate) struct Slot {
    pub(crate) level: Level,
    pub(crate) key: TypeId,
    pub(crate) name: &'static str,
    pub(crate) security: &'static [crate::security::SchemeMeta],
    /// Whether a client must cover the middleware.
    pub(crate) client_required: bool,
    /// Whether the middleware's schemes include the scheme with a type id.
    pub(crate) has_scheme: fn(TypeId) -> bool,
    pub(crate) scopes: &'static [&'static str],
    pub(crate) layer: Option<Arc<dyn ErasedLayer>>,
}

impl fmt::Debug for Slot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Slot")
            .field("level", &self.level)
            .field("name", &self.name)
            .field("supplied", &self.layer.is_some())
            .finish_non_exhaustive()
    }
}

/// A layer supplied for the declaration `key`. Users never see it.
#[doc(hidden)]
#[derive(Clone)]
pub struct Supplied {
    pub(crate) key: TypeId,
    pub(crate) layer: Arc<dyn ErasedLayer>,
}

impl fmt::Debug for Supplied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Supplied").finish_non_exhaustive()
    }
}

impl Supplied {
    /// Erases `layer`.
    pub(crate) fn new<L: Layer>(layer: L) -> Self {
        let errors = <L::Middleware as Middleware>::ERRORS.metas();
        let needs = NegotiationNeeds::of(&[], &errors);
        Self {
            key: TypeId::of::<L::Middleware>(),
            layer: Arc::new(LayerAdapter {
                layer,
                errors,
                needs,
            }),
        }
    }
}

/// Fills the empty slots at `level` whose declaration one of `supplied`
/// implements.
pub(crate) fn supply(slots: &mut [Slot], level: Level, supplied: &[Supplied]) {
    for slot in slots.iter_mut().filter(|slot| slot.level == level) {
        if slot.layer.is_none()
            && let Some(found) = supplied.iter().find(|found| found.key == slot.key)
        {
            slot.layer = Some(Arc::clone(&found.layer));
        }
    }
}

/// A tuple of layers given to
/// [`Endpoint::handle_with`](crate::Endpoint::handle_with), as a cons list.
/// Users never implement it.
#[doc(hidden)]
pub trait Layers {
    /// The declarations the layers implement, in order.
    type Middleware;

    /// Erases every layer.
    fn erase(self, out: &mut Vec<Supplied>);
}

impl Layers for Nil {
    type Middleware = Nil;

    fn erase(self, _: &mut Vec<Supplied>) {}
}

impl<L: Layer, T: Layers> Layers for Cons<L, T> {
    type Middleware = Cons<L::Middleware, T::Middleware>;

    fn erase(self, out: &mut Vec<Supplied>) {
        out.push(Supplied::new(self.0));
        self.1.erase(out);
    }
}

/// A response hook registered with [`LayerRequest::on_response`].
type ResponseHook = Box<dyn FnOnce(&mut http::response::Parts) + Send>;

/// The response hooks of one request, in registration order. An empty list
/// doesn't allocate.
#[derive(Default)]
pub(crate) struct ResponseHooks(Mutex<Vec<ResponseHook>>);

impl ResponseHooks {
    fn hooks(&self) -> MutexGuard<'_, Vec<ResponseHook>> {
        // Hooks run outside the lock, so even a poisoned lock holds a
        // consistent list.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn push(&self, hook: ResponseHook) {
        self.hooks().push(hook);
    }

    fn len(&self) -> usize {
        self.hooks().len()
    }

    fn truncate(&self, len: usize) {
        self.hooks().truncate(len);
    }

    /// Runs and removes every hook, in order.
    fn apply(&self, response: HttpResponse<Body>) -> HttpResponse<Body> {
        let hooks = std::mem::take(&mut *self.hooks());
        if hooks.is_empty() {
            return response;
        }
        let (mut parts, body) = response.into_parts();
        for hook in hooks {
            hook(&mut parts);
        }
        HttpResponse::from_parts(parts, body)
    }
}

/// One request's trip through an endpoint's middleware: the layers, shared
/// by every [`Rest`], and the response hooks they register.
pub(crate) struct RequestChain {
    layers: Vec<Arc<dyn ErasedLayer>>,
    hooks: ResponseHooks,
}

impl RequestChain {
    pub(crate) fn new(layers: Vec<Arc<dyn ErasedLayer>>) -> Arc<Self> {
        Arc::new(Self {
            layers,
            hooks: ResponseHooks::default(),
        })
    }

    /// Registers a response hook, like [`LayerRequest::on_response`].
    pub(crate) fn on_response(&self, hook: ResponseHook) {
        self.hooks.push(hook);
    }
}

/// The rest of the chain: layers from `index` on, then the handler.
pub(crate) struct Rest {
    pub(crate) chain: Arc<RequestChain>,
    pub(crate) index: usize,
    pub(crate) handler: Arc<dyn ErasedHandler>,
    pub(crate) decode_errors: DecodeErrors,
}

impl Rest {
    /// Runs the next layer, or the handler after the last one.
    pub(crate) fn run(self, request: Incoming, cx: Context) -> ResponseFuture<'static> {
        match self.chain.layers.get(self.index).cloned() {
            Some(layer) => ResponseFuture::from_boxed(layer.call(
                request,
                cx,
                Self {
                    index: self.index + 1,
                    ..self
                },
            )),
            // Decoding and a handler closure's synchronous part run here, in
            // the poll of whichever layer called `Next::run`: catch them so
            // that layer sees a `500` rather than the panic.
            None => crate::panic::guard(
                || self.handler.call(request, self.decode_errors, cx),
                ResponseFuture::ready,
            ),
        }
    }
}
