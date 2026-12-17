//! Running middleware: implementations, the chain and provided values.

use std::{
    any::{Any, TypeId},
    fmt,
    future::Future,
    marker::PhantomData,
    sync::Arc,
};

use http::{HeaderMap, Method, Response as HttpResponse, StatusCode, Uri};

use crate::{
    body::Body,
    cookie,
    decode_error::DecodeErrors,
    handler::{BoxFuture, ErasedHandler, Incoming, Negotiation, encode_selected},
    meta::ResponseMeta,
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

    fn get<T: 'static>(&self) -> Option<&T> {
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
}

impl TakeValues for Nil {
    fn take(_: &mut Context) -> Option<Self> {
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
/// handler see.
pub struct LayerRequest(Incoming);

impl LayerRequest {
    /// The request's method.
    pub fn method(&self) -> &Method {
        &self.0.parts.method
    }

    /// The request's URI.
    pub fn uri(&self) -> &Uri {
        &self.0.parts.uri
    }

    /// The request's headers.
    pub fn headers(&self) -> &HeaderMap {
        &self.0.parts.headers
    }

    /// The request's headers, mutably.
    pub fn headers_mut(&mut self) -> &mut HeaderMap {
        &mut self.0.parts.headers
    }

    /// The request's `http::request::Parts`.
    pub fn parts(&self) -> &http::request::Parts {
        &self.0.parts
    }

    /// The request's `http::request::Parts`, mutably.
    pub fn parts_mut(&mut self) -> &mut http::request::Parts {
        &mut self.0.parts
    }

    /// The matched path parameter `name`, percent-decoded.
    pub fn path_param(&self, name: &str) -> Option<&str> {
        self.0
            .path_params
            .iter()
            .find(|(param, _)| param == name)
            .map(|(_, value)| value.as_str())
    }

    /// The value of the request's `name` cookie, if it sent one.
    pub fn cookie(&self, name: &str) -> Option<String> {
        let values = cookie::values(&self.0.parts.headers);
        cookie::find(&values, name).map(str::to_owned)
    }

    /// The request body, as it arrived.
    ///
    /// Reading it consumes it: the handler then decodes what's left, so a
    /// middleware that reads the body must put it back, for example with
    /// `*request.body_mut() = Body::from(bytes)`.
    pub fn body_mut(&mut self) -> &mut Body {
        &mut self.0.body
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
/// A missing or extra layer fails to compile.
///
/// ```ignore
/// struct SessionAuthLayer { sessions: SessionStore }
///
/// impl Layer for SessionAuthLayer {
///     type Middleware = SessionAuth;
///
///     async fn call(
///         &self,
///         request: LayerRequest,
///         next: Next<SessionAuth>,
///     ) -> Result<HttpResponse<Body>, Errors<response::Of<errors::Unauthorized>>> {
///         let Some(session) = self.sessions.find(request.headers()).await else {
///             return Err(Errors::new(errors::Unauthorized));
///         };
///         Ok(next.run(request, (session,)).await)
///     }
/// }
/// ```
///
/// The layer either fails with one of the declaration's errors, which is
/// encoded like a handler's error, or calls [`Next::run`] with every value
/// the declaration provides. Dependencies such as a session store are fields
/// of the layer, not requirements.
pub trait Layer: Send + Sync + 'static {
    /// The declaration this layer implements.
    type Middleware: Middleware;

    /// Handles one request.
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
/// [`get`](Self::get) reads a value the middleware requires, and
/// [`run`](Self::run) continues with the values it provides.
pub struct Next<M> {
    cx: Context,
    rest: Rest,
    _marker: PhantomData<fn() -> M>,
}

impl<M: Middleware> Next<M> {
    /// A value provided by a middleware outside this one.
    ///
    /// `T` must be in the declaration's `Requires`, which the endpoint's
    /// stack guarantees is provided before this middleware runs.
    pub fn get<T: 'static, I>(&self) -> &T
    where
        <M::Requires as TypeList>::List: Has<T, I>,
    {
        self.cx
            .get::<T>()
            .expect("a required value is provided by outer middleware; the stack checks it")
    }

    /// Runs the rest of the stack with the values this middleware provides.
    ///
    /// `provided` is the declaration's `Provides` tuple, so every value has
    /// to be supplied. The response is the encoded result of the rest of the
    /// stack, including the handler's errors; a middleware can add headers to
    /// it.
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
        self.rest.run(request.0, cx)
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
}

impl<L: Layer> ErasedLayer for LayerAdapter<L> {
    fn call(
        self: Arc<Self>,
        request: Incoming,
        cx: Context,
        rest: Rest,
    ) -> BoxFuture<HttpResponse<Body>> {
        Box::pin(async move {
            let negotiation = Negotiation::of(&request);
            let next = Next {
                cx,
                rest,
                _marker: PhantomData,
            };
            match self.layer.call(LayerRequest(request), next).await {
                Ok(response) => response,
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
        Self {
            key: TypeId::of::<L::Middleware>(),
            layer: Arc::new(LayerAdapter {
                layer,
                errors: <L::Middleware as Middleware>::ERRORS.metas(),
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

/// The rest of the chain: layers from `index` on, then the handler.
pub(crate) struct Rest {
    pub(crate) layers: Arc<[Arc<dyn ErasedLayer>]>,
    pub(crate) index: usize,
    pub(crate) handler: Arc<dyn ErasedHandler>,
    pub(crate) decode_errors: DecodeErrors,
}

impl Rest {
    /// Runs the next layer, or the handler after the last one.
    pub(crate) fn run(self, request: Incoming, cx: Context) -> BoxFuture<HttpResponse<Body>> {
        match self.layers.get(self.index).cloned() {
            Some(layer) => layer.call(
                request,
                cx,
                Self {
                    index: self.index + 1,
                    ..self
                },
            ),
            None => self.handler.call(request, self.decode_errors, cx),
        }
    }
}
