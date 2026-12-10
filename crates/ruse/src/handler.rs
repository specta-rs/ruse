use std::{fmt, future::Future, marker::PhantomData, pin::Pin};

use http::StatusCode;

use crate::{
    annotation::Annotations,
    body::ResponseMeta,
    input::{InputMeta, InputType},
    method::Method,
    union::{Errors, Responses},
};

/// A boxed handler future.
#[allow(dead_code)]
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
    #[allow(dead_code)] // used by the router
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

/// A handler for an endpoint.
///
/// This is implemented automatically for any
/// `Fn(Request<In>) -> impl Future<Output = Result<Responses<Out>, Errors<Err>>> + Send + 'static`
/// that is itself `Send + Sync + 'static`. Plain async functions and closures
/// both qualify.
///
/// The compiler uses this bound to reject a handler whose signature doesn't
/// match its endpoint, or whose result mentions a response or error type the
/// endpoint didn't declare.
pub trait Handler<In: InputType, Out, Err>: Send + Sync + 'static {
    /// Calls the handler, boxing its future.
    #[allow(clippy::type_complexity)]
    fn handle(
        &self,
        request: Request<In>,
    ) -> Pin<Box<dyn Future<Output = Result<Responses<Out>, Errors<Err>>> + Send + 'static>>;
}

impl<F, Fut, In, Out, Err> Handler<In, Out, Err> for F
where
    In: InputType,
    F: Fn(Request<In>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Responses<Out>, Errors<Err>>> + Send + 'static,
{
    #[allow(clippy::type_complexity)]
    fn handle(
        &self,
        request: Request<In>,
    ) -> Pin<Box<dyn Future<Output = Result<Responses<Out>, Errors<Err>>> + Send + 'static>> {
        Box::pin(self(request))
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
    input: InputMeta,
    responses: Vec<ResponseMeta>,
    errors: Vec<ResponseMeta>,
    annotations: Annotations,
    #[allow(dead_code)] // called by the router
    handler: Box<dyn ErasedHandler>,
}

impl ErasedEndpoint {
    #[allow(clippy::too_many_arguments, clippy::large_types_passed_by_value)]
    pub(crate) fn new<F, In, Out, Err>(
        method: Method,
        id: &'static str,
        path: &'static str,
        input: InputMeta,
        responses: Vec<ResponseMeta>,
        errors: Vec<ResponseMeta>,
        annotations: Annotations,
        handler: F,
    ) -> Self
    where
        F: Handler<In, Out, Err>,
        In: InputType + 'static,
        Out: 'static,
        Err: 'static,
    {
        Self {
            method,
            id,
            path,
            input,
            responses,
            errors,
            annotations,
            handler: Box::new(HandlerAdapter {
                handler,
                _marker: PhantomData,
            }),
        }
    }
}

impl fmt::Debug for ErasedEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ErasedEndpoint")
            .field("method", &self.method)
            .field("id", &self.id)
            .field("path", &self.path)
            .field("input", &self.input)
            .field("responses", &self.responses)
            .field("errors", &self.errors)
            .field("annotations", &self.annotations)
            .finish_non_exhaustive()
    }
}

/// A request whose parts have not been decoded yet.
///
/// Decoding and encoding are implemented by the runtime step; this type and
/// [`ErasedHandler`] are the boundary the router and adapters use.
#[allow(dead_code)]
#[derive(Debug, Default)]
pub(crate) struct RawRequest {
    pub(crate) path: String,
    pub(crate) query: Option<String>,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

/// A response that has not been encoded yet.
#[allow(dead_code)]
#[derive(Debug)]
pub(crate) struct RawResponse {
    pub(crate) status: StatusCode,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

/// A type-erased handler the router can call.
#[allow(dead_code)]
trait ErasedHandler: Send + Sync + 'static {
    fn call(&self, request: RawRequest) -> BoxFuture<Result<RawResponse, RawResponse>>;
}

struct HandlerAdapter<F, In, Out, Err> {
    #[allow(dead_code)]
    handler: F,
    _marker: PhantomData<fn(In) -> (Out, Err)>,
}

impl<F, In, Out, Err> ErasedHandler for HandlerAdapter<F, In, Out, Err>
where
    F: Handler<In, Out, Err>,
    In: InputType + 'static,
    Out: 'static,
    Err: 'static,
{
    fn call(&self, _request: RawRequest) -> BoxFuture<Result<RawResponse, RawResponse>> {
        Box::pin(async {
            std::panic::panic_any(
                "request decoding and response encoding are implemented in a later step",
            )
        })
    }
}
