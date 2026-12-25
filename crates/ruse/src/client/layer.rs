//! Client-side middleware: what a client does for the middleware in an
//! endpoint's stack.
//!
//! A server middleware often needs something from the caller: a credential,
//! a request signature, an idempotency key. On the client, each of those is a
//! [`ClientLayer<M>`] for the middleware `M`: it sees every request to an
//! endpoint behind `M`, can change it, send it on with [`ClientNext::run`],
//! and inspect or retry the response. This is Effect's client middleware
//! with `requiredForClient`.
//!
//! A middleware the client must cover is *client-required*: every security
//! middleware, and any other whose [`Security`](crate::Middleware::Security)
//! is [`ClientRequired`](crate::security::ClientRequired). Calling an endpoint
//! with a client that doesn't cover each client-required middleware in its
//! stack fails to compile (see [`Covers`]).
//!
//! [`Client`](super::Client) has one generic way to cover a middleware and
//! sugar on top of it, all of which add a layer:
//!
//! - [`layer::<M>(layer)`](super::Client::layer): any [`ClientLayer<M>`].
//! - [`authenticate::<M>(credential)`](super::Client::authenticate): sends a
//!   fixed credential the way `M`'s scheme says.
//! - [`authenticate_with::<M>(provider)`](super::Client::authenticate_with):
//!   asks an async provider for the credential on every request, for
//!   rotating tokens or proofs bound to the request.
//! - [`authenticate_scheme::<S>(provider)`](super::Client::authenticate_scheme):
//!   one provider for the scheme `S`, covering every middleware that accepts
//!   `S`.
//!
//! [`map_request`](super::Client::map_request) and
//! [`map_response`](super::Client::map_response) stay as untyped hooks that run
//! on every call.

use std::{
    any::TypeId, borrow::Cow, convert::Infallible, fmt, future::Future, marker::PhantomData,
    sync::Arc,
};

use crate::{
    body::Body,
    client::{CallFuture, Transport, error::RequestError},
    middleware::{
        Middleware,
        list::{Cons, Nil},
    },
    security::{CredentialOf, HasScheme, Scheme, SchemeList, SchemeMeta},
};

/// `Send` on native targets, and every type on `wasm32`.
///
/// Client futures are `Send` on native targets so they can be spawned; on
/// `wasm32` browser futures, such as `fetch`, aren't `Send`, so neither
/// are futures that await them. Bounds that use this trait follow that rule.
#[cfg(not(target_arch = "wasm32"))]
pub trait MaybeSend: Send {}
#[cfg(not(target_arch = "wasm32"))]
impl<T: Send + ?Sized> MaybeSend for T {}

/// `Send` on native targets, and every type on `wasm32`.
///
/// Client futures are `Send` on native targets so they can be spawned; on
/// `wasm32` browser futures, such as `fetch`, aren't `Send`, so neither
/// are futures that await them. Bounds that use this trait follow that rule.
#[cfg(target_arch = "wasm32")]
pub trait MaybeSend {}
#[cfg(target_arch = "wasm32")]
impl<T: ?Sized> MaybeSend for T {}

/// `Sync` on native targets, and every type on `wasm32`. See [`MaybeSend`].
#[cfg(not(target_arch = "wasm32"))]
pub trait MaybeSync: Sync {}
#[cfg(not(target_arch = "wasm32"))]
impl<T: Sync + ?Sized> MaybeSync for T {}

/// `Sync` on native targets, and every type on `wasm32`. See [`MaybeSend`].
#[cfg(target_arch = "wasm32")]
pub trait MaybeSync {}
#[cfg(target_arch = "wasm32")]
impl<T: ?Sized> MaybeSync for T {}

/// What a client does for one middleware: changes the requests to endpoints
/// behind it and sees their responses.
///
/// `T` is what the layer covers: a [`Middleware`] such as `SessionAuth`, or
/// [`ByScheme<S>`] for every middleware that accepts the scheme `S`. Add it
/// with [`Client::layer::<T>`](super::Client::layer). The layer runs only
/// for endpoints whose stack has a middleware it covers, in stack order:
/// the outermost middleware's layer first, so it sees the request first and
/// the response last. It runs once per call, even when it covers several
/// middleware in the stack.
///
/// [`call`](Self::call) gets the request with everything the call encoded,
/// and [`ClientNext`], the rest of the chain: inner layers, then
/// [`map_request`](super::Client::map_request), the [`Transport`] and
/// [`map_response`](super::Client::map_response). It can change the request,
/// fail with [`ClientLayerError::Layer`] (which the call returns as
/// [`ClientError::Layer`](super::ClientError::Layer)), or call
/// [`ClientNext::run`] again to retry.
///
/// # Examples
///
/// An idempotency key on every request to endpoints behind `Idempotent`,
/// which the server can't do without, so it's
/// [`ClientRequired`](crate::security::ClientRequired):
///
/// ```
/// use std::sync::atomic::{AtomicU64, Ordering};
///
/// use ruse::{
///     Body, Endpoint, Errors, Input, Layer, LayerRequest, Middleware, Next, Responses, Router,
///     With, client::{Args, ClientCx, ClientLayer, ClientLayerError, ClientNext}, errors,
///     response, security::ClientRequired,
/// };
///
/// struct Idempotent;
/// impl Middleware for Idempotent {
///     type Provides = ();
///     type Requires = ();
///     type Errors = response::Of<errors::BadRequest>;
///     type Security = ClientRequired;
/// }
///
/// // The server side rejects requests without a key.
/// struct IdempotentLayer;
/// impl Layer for IdempotentLayer {
///     type Middleware = Idempotent;
///     async fn call(
///         &self,
///         request: LayerRequest,
///         next: Next<Idempotent>,
///     ) -> Result<http::Response<Body>, Errors<response::Of<errors::BadRequest>>> {
///         if !request.headers().contains_key("idempotency-key") {
///             return Err(Errors::new(errors::BadRequest));
///         }
///         Ok(next.run(request, ()).await)
///     }
/// }
///
/// // The client side adds one.
/// struct IdempotencyKeys(AtomicU64);
/// impl ClientLayer<Idempotent> for IdempotencyKeys {
///     type Error = std::convert::Infallible;
///     async fn call(
///         &self,
///         _cx: &ClientCx,
///         mut request: http::Request<Body>,
///         next: ClientNext<'_>,
///     ) -> Result<http::Response<Body>, ClientLayerError<Self::Error>> {
///         let key = self.0.fetch_add(1, Ordering::Relaxed);
///         request.headers_mut().insert("idempotency-key", key.into());
///         Ok(next.run(request).await?)
///     }
/// }
///
/// const PAY: Endpoint<Input, response::NoContent, (), With<(), (Idempotent,)>> =
///     Endpoint::post("pay", "/pay");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = Router::new()
///     .with(PAY.handle_with((IdempotentLayer,), |_req| async { Ok(Responses::new(())) }));
/// // Without `.layer`, `PAY.call(&client, ..)` doesn't compile.
/// let client = ruse::test::client(router).layer::<Idempotent>(IdempotencyKeys(AtomicU64::new(1)));
/// PAY.call(&client, Args::default()).await.unwrap();
/// # }
/// ```
pub trait ClientLayer<T>: Send + Sync + 'static {
    /// The layer's own failure, returned by the call as
    /// [`ClientError::Layer`](super::ClientError::Layer). Use
    /// [`Infallible`] for a layer that can't fail.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Handles one request: sends it on with [`ClientNext::run`], or fails.
    ///
    /// Write it as an `async fn`. The returned future must be `Send` on
    /// native targets (see [`MaybeSend`]).
    fn call(
        &self,
        cx: &ClientCx,
        request: http::Request<Body>,
        next: ClientNext<'_>,
    ) -> impl Future<Output = Result<http::Response<Body>, ClientLayerError<Self::Error>>> + MaybeSend;
}

/// Covers every middleware whose [`Security`](crate::Middleware::Security)
/// lists the scheme `S`, as the target of a [`ClientLayer`].
///
/// [`Client::authenticate_scheme::<S>`](super::Client::authenticate_scheme)
/// uses it; [`Client::layer::<ByScheme<S>>`](super::Client::layer) takes any
/// layer for it, such as one that chooses between credentials at run time.
pub struct ByScheme<S>(PhantomData<fn() -> S>);

impl<S> fmt::Debug for ByScheme<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ByScheme<{}>", std::any::type_name::<S>())
    }
}

/// What a [`ClientLayer`] can cover: a [`Middleware`], or [`ByScheme<S>`].
///
/// Implemented for both; users never implement it.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't something a client layer can cover",
    label = "expected a `Middleware` or `ByScheme<Scheme>`"
)]
pub trait ClientTarget: 'static {
    /// How the client matches the target against an endpoint's middleware.
    #[doc(hidden)]
    #[allow(private_interfaces)]
    fn target() -> Target;
}

impl<M: Middleware> ClientTarget for M {
    #[allow(private_interfaces)]
    fn target() -> Target {
        Target::Middleware(TypeId::of::<M>())
    }
}

impl<S: Scheme> ClientTarget for ByScheme<S> {
    #[allow(private_interfaces)]
    fn target() -> Target {
        Target::Scheme(TypeId::of::<S>())
    }
}

/// What a client's layer covers, at run time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    /// The middleware with this type id.
    Middleware(TypeId),
    /// Every middleware listing the scheme with this type id.
    Scheme(TypeId),
}

/// The endpoint a [`ClientLayer`] is handling a request for.
///
/// It's cheap to clone: the endpoint's description is shared, and the
/// request's method and URI are reference-counted. Hooks and providers get
/// it by value so their futures can own it.
#[derive(Clone)]
pub struct ClientCx {
    endpoint: Arc<ClientEndpoint>,
    method: http::Method,
    uri: http::Uri,
}

/// The parts of [`ClientCx`] shared by every layer of a call.
#[derive(Debug)]
pub(crate) struct ClientEndpoint {
    pub(crate) id: &'static str,
    pub(crate) group: Option<&'static str>,
    pub(crate) top_level: bool,
    pub(crate) path: String,
    pub(crate) middleware: Vec<ClientMiddleware>,
}

impl ClientCx {
    pub(crate) fn new(endpoint: Arc<ClientEndpoint>, request: &http::Request<Body>) -> Self {
        Self {
            endpoint,
            method: request.method().clone(),
            uri: request.uri().clone(),
        }
    }

    /// The endpoint's id, as written on its const.
    pub fn id(&self) -> &'static str {
        self.endpoint.id
    }

    /// The endpoint's `OpenAPI` operation id: `group.id` in a group that
    /// isn't top level, and `id` otherwise, like
    /// [`ErasedEndpoint::operation_id`](crate::ErasedEndpoint::operation_id).
    pub fn operation_id(&self) -> Cow<'static, str> {
        match self.endpoint.group {
            Some(group) if !self.endpoint.top_level => {
                Cow::Owned(format!("{group}.{}", self.endpoint.id))
            }
            _ => Cow::Borrowed(self.endpoint.id),
        }
    }

    /// The id of the endpoint's group, if it has one.
    pub fn group(&self) -> Option<&'static str> {
        self.endpoint.group
    }

    /// The endpoint's route pattern, with `:name` path parameters, as the
    /// client resolved it (through its [`Routes`](super::Routes) when it has
    /// them).
    pub fn path(&self) -> &str {
        &self.endpoint.path
    }

    /// The request's method.
    pub fn method(&self) -> &http::Method {
        &self.method
    }

    /// The request's URI: absolute when the client has a
    /// [`base_url`](super::Client::base_url). It's the URI when this layer or
    /// hook was called, so it includes changes made by outer layers.
    pub fn uri(&self) -> &http::Uri {
        &self.uri
    }

    /// The middleware in the endpoint's stack, outermost first.
    pub fn middleware(&self) -> &[ClientMiddleware] {
        &self.endpoint.middleware
    }

    /// Whether the middleware `M` is in the endpoint's stack.
    pub fn has_middleware<M: Middleware>(&self) -> bool {
        self.middleware().iter().any(ClientMiddleware::is::<M>)
    }
}

impl fmt::Debug for ClientCx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientCx")
            .field("operation_id", &self.operation_id())
            .field("path", &self.endpoint.path)
            .field("method", &self.method)
            .field("uri", &self.uri)
            .finish_non_exhaustive()
    }
}

/// One middleware in an endpoint's stack, as a client sees it.
#[derive(Clone, Debug)]
pub struct ClientMiddleware {
    pub(crate) key: TypeId,
    pub(crate) name: &'static str,
    pub(crate) security: &'static [SchemeMeta],
    pub(crate) scopes: &'static [&'static str],
    pub(crate) required: bool,
    pub(crate) has_scheme: fn(TypeId) -> bool,
}

impl ClientMiddleware {
    /// The middleware's type name.
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// Its security schemes; empty for an ordinary middleware.
    pub fn security(&self) -> &'static [SchemeMeta] {
        self.security
    }

    /// Its [`SCOPES`](crate::Middleware::SCOPES).
    pub fn scopes(&self) -> &'static [&'static str] {
        self.scopes
    }

    /// Whether a client must cover it to call the endpoint.
    pub fn is_client_required(&self) -> bool {
        self.required
    }

    /// Whether it's the middleware `M`.
    pub fn is<M: Middleware>(&self) -> bool {
        self.key == TypeId::of::<M>()
    }

    /// Whether the client layer for `target` covers it.
    pub(crate) fn covered_by(&self, target: Target) -> bool {
        match target {
            Target::Middleware(key) => self.key == key,
            Target::Scheme(scheme) => (self.has_scheme)(scheme),
        }
    }
}

/// Why a [`ClientLayer`] failed.
pub enum ClientLayerError<E> {
    /// The layer's own failure. The call returns it as
    /// [`ClientError::Layer`](super::ClientError::Layer).
    Layer(E),
    /// The rest of the chain failed: an inner layer or the transport. The
    /// call returns the original failure. `?` on [`ClientNext::run`]
    /// produces it.
    Next(ClientNextError),
}

impl<E> From<ClientNextError> for ClientLayerError<E> {
    fn from(error: ClientNextError) -> Self {
        Self::Next(error)
    }
}

impl<E: fmt::Debug> fmt::Debug for ClientLayerError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Layer(error) => f.debug_tuple("Layer").field(error).finish(),
            Self::Next(error) => f.debug_tuple("Next").field(error).finish(),
        }
    }
}

/// The rest of a call's chain failed: an inner [`ClientLayer`] or the
/// [`Transport`].
///
/// A layer usually returns it with `?`, so the call reports the original
/// failure. Its [`Display`](fmt::Display) describes it.
pub struct ClientNextError(pub(crate) RequestError);

impl ClientNextError {
    /// Whether the transport failed, rather than an inner layer or the
    /// request's encoding. A layer can retry on it.
    pub fn is_transport(&self) -> bool {
        matches!(self.0, RequestError::Transport(_))
    }
}

impl fmt::Debug for ClientNextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ClientNextError").field(&self.0).finish()
    }
}

impl fmt::Display for ClientNextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl std::error::Error for ClientNextError {}

/// The rest of a call's chain after a [`ClientLayer`]: inner layers, then
/// [`map_request`](super::Client::map_request), the [`Transport`] and
/// [`map_response`](super::Client::map_response).
///
/// [`run`](Self::run) takes `&self`, so a layer can call it again to retry;
/// a request body can only be sent once, so build a new request for each
/// attempt.
#[derive(Clone, Copy)]
pub struct ClientNext<'a> {
    chain: &'a Chain<'a>,
    index: usize,
}

impl<'a> ClientNext<'a> {
    /// Sends `request` through the rest of the chain and returns the
    /// response.
    ///
    /// # Errors
    ///
    /// When an inner layer or the transport fails. Return it with `?` so the
    /// call reports the original failure.
    pub fn run(
        &self,
        request: http::Request<Body>,
    ) -> CallFuture<'a, Result<http::Response<Body>, ClientNextError>> {
        let chain = self.chain;
        let index = self.index;
        Box::pin(async move { chain.run(index, request).await.map_err(ClientNextError) })
    }
}

impl fmt::Debug for ClientNext<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientNext")
            .field("remaining", &(self.chain.layers.len() - self.index))
            .finish_non_exhaustive()
    }
}

/// A transformation of an outgoing request.
pub(crate) type RequestMap = Box<
    dyn Fn(ClientCx, http::Request<Body>) -> CallFuture<'static, http::Request<Body>> + Send + Sync,
>;

/// A transformation of an incoming response.
pub(crate) type ResponseMap = Box<
    dyn Fn(ClientCx, http::Response<Body>) -> CallFuture<'static, http::Response<Body>>
        + Send
        + Sync,
>;

/// A [`Transport`] the chain can hold across awaits.
pub(crate) trait DynTransport: Transport + MaybeSync {}
impl<T: Transport + MaybeSync> DynTransport for T {}

/// Everything one call runs through.
pub(crate) struct Chain<'a> {
    pub(crate) endpoint: Arc<ClientEndpoint>,
    pub(crate) layers: Vec<&'a dyn ErasedClientLayer>,
    pub(crate) transport: &'a (dyn DynTransport + 'a),
    pub(crate) map_request: &'a [RequestMap],
    pub(crate) map_response: &'a [ResponseMap],
}

impl<'a> Chain<'a> {
    /// Runs the layers from `index` on, then the hooks and the transport.
    pub(crate) fn run(
        &'a self,
        index: usize,
        mut request: http::Request<Body>,
    ) -> CallFuture<'a, Result<http::Response<Body>, RequestError>> {
        Box::pin(async move {
            let cx = ClientCx::new(Arc::clone(&self.endpoint), &request);
            if let Some(layer) = self.layers.get(index) {
                let next = ClientNext {
                    chain: self,
                    index: index + 1,
                };
                return layer.call(&cx, request, next).await;
            }
            for map in self.map_request {
                request = map(cx.clone(), request).await;
            }
            let mut response = self
                .transport
                .send(request)
                .await
                .map_err(RequestError::Transport)?;
            for map in self.map_response {
                response = map(cx.clone(), response).await;
            }
            Ok(response)
        })
    }
}

/// A [`ClientLayer`] with its target erased.
pub(crate) trait ErasedClientLayer: Send + Sync + 'static {
    fn call<'a>(
        &'a self,
        cx: &'a ClientCx,
        request: http::Request<Body>,
        next: ClientNext<'a>,
    ) -> CallFuture<'a, Result<http::Response<Body>, RequestError>>;
}

/// Erases a [`ClientLayer<T>`].
pub(crate) struct Erased<T, L> {
    layer: L,
    _target: PhantomData<fn() -> T>,
}

impl<T, L> Erased<T, L> {
    pub(crate) fn new(layer: L) -> Self {
        Self {
            layer,
            _target: PhantomData,
        }
    }
}

impl<T: 'static, L: ClientLayer<T>> ErasedClientLayer for Erased<T, L> {
    fn call<'a>(
        &'a self,
        cx: &'a ClientCx,
        request: http::Request<Body>,
        next: ClientNext<'a>,
    ) -> CallFuture<'a, Result<http::Response<Body>, RequestError>> {
        Box::pin(async move {
            self.layer
                .call(cx, request, next)
                .await
                .map_err(|error| match error {
                    ClientLayerError::Layer(error) => RequestError::Layer(Box::new(error)),
                    ClientLayerError::Next(ClientNextError(error)) => error,
                })
        })
    }
}

/// A client's layer and what it covers.
#[derive(Clone)]
pub(crate) struct Entry {
    pub(crate) target: Target,
    pub(crate) layer: Arc<dyn ErasedClientLayer>,
}

/// Sends a fixed credential for the middleware `M`.
pub(crate) struct StaticCredential<M: Middleware>(pub(crate) CredentialOf<M>);

impl<M: Middleware> ClientLayer<M> for StaticCredential<M> {
    type Error = Infallible;

    async fn call(
        &self,
        _cx: &ClientCx,
        mut request: http::Request<Body>,
        next: ClientNext<'_>,
    ) -> Result<http::Response<Body>, ClientLayerError<Infallible>> {
        <M::Security as SchemeList>::apply(&self.0, &mut request);
        Ok(next.run(request).await?)
    }
}

/// Produces a credential for each request, for
/// [`Client::authenticate_with`](super::Client::authenticate_with) and
/// [`Client::authenticate_scheme`](super::Client::authenticate_scheme).
///
/// Implemented for every `Fn(ClientCx) -> impl Future<Output = Result<C, E>>`
/// closure, so it's rarely implemented by hand. The closure gets the
/// request's [`ClientCx`] by value, with its method and URI, so a proof can
/// be bound to the request, and returns a future that owns what it needs.
/// Annotate the argument (`|cx: ClientCx|`) when the closure reads it.
pub trait CredentialProvider<C>: Send + Sync + 'static {
    /// Why no credential could be produced. The call returns it as
    /// [`ClientError::Layer`](super::ClientError::Layer).
    type Error: std::error::Error + Send + Sync + 'static;

    /// The credential for one request.
    fn provide(
        &self,
        cx: ClientCx,
    ) -> impl Future<Output = Result<C, Self::Error>> + MaybeSend + 'static;
}

impl<C, F, Fut, E> CredentialProvider<C> for F
where
    F: Fn(ClientCx) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<C, E>> + MaybeSend + 'static,
    E: std::error::Error + Send + Sync + 'static,
{
    type Error = E;

    fn provide(
        &self,
        cx: ClientCx,
    ) -> impl Future<Output = Result<C, Self::Error>> + MaybeSend + 'static {
        self(cx)
    }
}

/// Sends the credential a provider produces for the middleware `M`.
pub(crate) struct ProvidedCredential<M, P> {
    pub(crate) provider: P,
    pub(crate) _middleware: PhantomData<fn() -> M>,
}

impl<M, P> ClientLayer<M> for ProvidedCredential<M, P>
where
    M: Middleware,
    P: CredentialProvider<CredentialOf<M>>,
{
    type Error = P::Error;

    async fn call(
        &self,
        cx: &ClientCx,
        mut request: http::Request<Body>,
        next: ClientNext<'_>,
    ) -> Result<http::Response<Body>, ClientLayerError<P::Error>> {
        let credential = self
            .provider
            .provide(cx.clone())
            .await
            .map_err(ClientLayerError::Layer)?;
        <M::Security as SchemeList>::apply(&credential, &mut request);
        Ok(next.run(request).await?)
    }
}

/// Sends the credential a provider produces for the scheme `S`.
pub(crate) struct ProvidedScheme<S, P> {
    pub(crate) provider: P,
    pub(crate) _scheme: PhantomData<fn() -> S>,
}

impl<S, P> ClientLayer<ByScheme<S>> for ProvidedScheme<S, P>
where
    S: Scheme,
    P: CredentialProvider<S::Credential>,
{
    type Error = P::Error;

    async fn call(
        &self,
        cx: &ClientCx,
        mut request: http::Request<Body>,
        next: ClientNext<'_>,
    ) -> Result<http::Response<Body>, ClientLayerError<P::Error>> {
        let credential = self
            .provider
            .provide(cx.clone())
            .await
            .map_err(ClientLayerError::Layer)?;
        S::apply(&credential, &mut request);
        Ok(next.run(request).await?)
    }
}

/// The index of the list entry that covers a middleware: the head, with
/// how it covers it.
pub struct CoverHere<I>(PhantomData<fn() -> I>);

/// The index of the list entry that covers a middleware: in the tail.
pub struct CoverThere<I>(PhantomData<fn() -> I>);

/// A layer target covers a middleware directly.
#[derive(Debug)]
pub struct Direct(());

/// A [`ByScheme`] target covers a middleware through the scheme at `I`.
pub struct ViaScheme<I>(PhantomData<fn() -> I>);

macro_rules! index_debug {
    ($($name:ident),+) => {$(
        impl<I> fmt::Debug for $name<I> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(stringify!($name))
            }
        }
    )+};
}

index_debug!(CoverHere, CoverThere, ViaScheme);

/// The target `Self` covers the middleware `M`: it's `M`, or a
/// [`ByScheme<S>`] whose scheme `M` accepts. Users never implement it.
pub trait CoversMiddleware<M, I> {}

impl<M: Middleware> CoversMiddleware<M, Direct> for M {}

impl<S, M, I> CoversMiddleware<M, ViaScheme<I>> for ByScheme<S>
where
    S: Scheme,
    M: Middleware,
    M::Security: HasScheme<S, I>,
{
}

/// One of the targets in the list `Self` covers the middleware `M`. Users
/// never implement it.
pub trait FindCover<M, I> {}

impl<E, T, M, I> FindCover<M, CoverHere<I>> for Cons<E, T> where E: CoversMiddleware<M, I> {}

impl<E, T, M, I> FindCover<M, CoverThere<I>> for Cons<E, T> where T: FindCover<M, I> {}

/// The targets in `Self` cover every middleware in `Required`. Users never
/// implement it; see [`Covers`].
pub trait CoversAll<Required, Idx> {}

impl<A> CoversAll<Nil, Nil> for A {}

impl<A, M, Rest, I, Idx> CoversAll<Cons<M, Rest>, Cons<I, Idx>> for A where
    A: FindCover<M, I> + CoversAll<Rest, Idx>
{
}

/// A client whose layers are `Self` can call an endpoint whose stack has the
/// client-required middleware `Required`.
///
/// Each [`Client::layer::<T>`](super::Client::layer) (and
/// [`authenticate`](super::Client::authenticate),
/// [`authenticate_with`](super::Client::authenticate_with) and
/// [`authenticate_scheme`](super::Client::authenticate_scheme)) adds its
/// target to the client's type. An endpoint's `call` requires every
/// middleware in its [`ClientRequiredOf`](crate::middleware::ClientRequiredOf)
/// to be covered by exactly one of them: the middleware itself, or a
/// [`ByScheme<S>`] for a scheme it accepts. Extra layers are fine, and each
/// runs only for endpoints behind a middleware it covers. `Idx` is
/// inferred. Users never implement it.
///
/// # Compile errors
///
/// A missing layer fails with "the client doesn't cover every middleware
/// this endpoint requires", naming what the endpoint needs and what the
/// client has.
///
/// A middleware covered twice, such as by `authenticate::<M>` and an
/// `authenticate_scheme` for one of its schemes, fails with "type
/// annotations needed": rustc can't choose between them. Cover each
/// middleware once, and choose between credentials inside one layer.
#[diagnostic::on_unimplemented(
    message = "the client doesn't cover every middleware this endpoint requires",
    label = "missing client layer or credentials",
    note = "the endpoint requires `{Required}`; the client covers `{Self}`",
    note = "add `.authenticate::<M>(credential)`, `.authenticate_with::<M>(provider)`, `.authenticate_scheme::<Scheme>(provider)` or `.layer::<M>(layer)` to the client for each one"
)]
pub trait Covers<Required, Idx> {}

#[diagnostic::do_not_recommend]
impl<A, Required, Idx> Covers<Required, Idx> for A where A: CoversAll<Required, Idx> {}
