//! [`CatchPanic`]: answer a panic with a declared error.

use std::{fmt, future::Future, marker::PhantomData};

use http::Response as HttpResponse;

use crate::{
    body::Body,
    errors,
    middleware::{Layer, LayerRequest, Middleware, Next},
    panic::Panicked,
    response,
    union::{At, Contains, Errors, ResponseSet},
};

/// A middleware declaration that turns a panic inside it into the declared
/// error `E`.
///
/// Without it, a panicking handler gets an empty `500` the endpoint's type
/// doesn't mention, so the Rust client sees
/// [`ClientError::Unexpected`](crate::client::ClientError::Unexpected) and
/// `OpenAPI` documents nothing. With it, `response::Of<E>` joins the errors
/// of every endpoint it applies to, like any other middleware error: the
/// handler's type, the `OpenAPI` document and the client all know about it,
/// and a panic is sent as `E` with `E`'s status.
///
/// `E` defaults to [`errors::InternalServerError`], sent as
/// `{"_tag":"InternalServerError"}` with a `500`. Any error body with an
/// [`HttpStatus`](crate::HttpStatus) works. Supply the layer with
/// [`CatchPanicLayer`].
///
/// It catches panics in the middleware listed after it and in the handler,
/// including decoding, so list it first: in
/// [`ApiDef::Middleware`](crate::ApiDef::Middleware) for every endpoint. A
/// middleware outside it that panics still gets the plain `500`. The error
/// response keeps the [`Panicked`] extension, so `ruse-tracing` records the
/// panic either way. The panic message is never sent unless the closure
/// given to [`CatchPanicLayer::new`] puts it in `E`.
///
/// # Examples
///
/// ```
/// use ruse::{
///     CatchPanic, CatchPanicLayer, Endpoint, Responses, Router, With, errors, response, Input,
///     client::{Args, ClientError},
/// };
///
/// type BoomApi = Endpoint<Input, response::Ok<String>, (), With<(), (CatchPanic,)>>;
/// const BOOM: BoomApi = Endpoint::get("boom", "/boom");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = Router::new().with(BOOM.handle_with((CatchPanicLayer::default(),), |_req| async {
///     if true {
///         panic!("the database is on fire");
///     }
///     Ok(Responses::new(String::new()))
/// }));
///
/// let client = ruse::test::client(router);
/// let Err(ClientError::Declared(error)) = BOOM.call(&client, Args::new((), (), (), ruse::NoPayload)).await
/// else {
///     panic!("expected a declared error");
/// };
/// assert!(error.is::<errors::InternalServerError, _>());
/// # }
/// ```
pub struct CatchPanic<E = errors::InternalServerError>(PhantomData<fn() -> E>);

impl<E> fmt::Debug for CatchPanic<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CatchPanic")
    }
}

impl<E: 'static> Middleware for CatchPanic<E>
where
    response::Of<E>: ResponseSet,
{
    type Provides = ();
    type Requires = ();
    type Errors = response::Of<E>;
    type Security = ();
}

/// The layer for [`CatchPanic<E>`]: builds the error from the [`Panicked`]
/// the router caught.
///
/// [`new`](Self::new) takes the closure that builds `E`; for the default
/// [`errors::InternalServerError`], [`CatchPanicLayer::default`] needs none.
///
/// ```
/// use ruse::{CatchPanicLayer, HttpStatus, Panicked, StatusCode};
///
/// #[derive(serde::Serialize, serde::Deserialize, specta::Type)]
/// struct Crashed {
///     /// Safe to show: it's the panic message only in debug builds.
///     detail: Option<String>,
/// }
///
/// impl HttpStatus for Crashed {
///     const STATUS: StatusCode = StatusCode::SERVICE_UNAVAILABLE;
/// }
///
/// let layer = CatchPanicLayer::new(|panicked: &Panicked| Crashed {
///     detail: cfg!(debug_assertions)
///         .then(|| panicked.message().map(str::to_owned))
///         .flatten(),
/// });
/// # let _ = layer;
/// ```
pub struct CatchPanicLayer<E = errors::InternalServerError, F = fn(&Panicked) -> E> {
    map: F,
    _marker: PhantomData<fn() -> E>,
}

impl<E, F> CatchPanicLayer<E, F>
where
    F: Fn(&Panicked) -> E,
{
    /// A layer that answers a panic with `map(&panicked)`.
    pub const fn new(map: F) -> Self {
        Self {
            map,
            _marker: PhantomData,
        }
    }
}

impl Default for CatchPanicLayer {
    /// A layer that answers a panic with [`errors::InternalServerError`].
    fn default() -> Self {
        Self::new(|_| errors::InternalServerError)
    }
}

impl<E, F> fmt::Debug for CatchPanicLayer<E, F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CatchPanicLayer").finish_non_exhaustive()
    }
}

impl<E, F> Layer for CatchPanicLayer<E, F>
where
    E: Send + 'static,
    F: Fn(&Panicked) -> E + Send + Sync + 'static,
    response::Of<E>: ResponseSet + Contains<E, At<0>>,
{
    type Middleware = CatchPanic<E>;

    fn call(
        &self,
        request: LayerRequest,
        next: Next<CatchPanic<E>>,
    ) -> impl Future<Output = Result<HttpResponse<Body>, Errors<response::Of<E>>>> + Send {
        let chain = next.chain();
        let run = next.run(request, ());
        async move {
            // Everything inside this layer has already turned its panic into
            // a `500` with a `Panicked` extension.
            let response = run.await;
            let Some(panicked) = response.extensions().get::<Panicked>() else {
                return Ok(response);
            };
            let error = (self.map)(panicked);
            // Keep the extension on the encoded error for the server layers.
            let panicked = panicked.clone();
            chain.on_response(Box::new(move |parts| {
                parts.extensions.insert(panicked);
            }));
            Err(Errors::new::<E, At<0>>(error))
        }
    }
}
