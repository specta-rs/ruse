use std::{fmt, future::Future, marker::PhantomData, sync::Arc};

use specta::Type;

use crate::{
    annotation::{Annotation, Annotations},
    body::{BodyList, ResponseList},
    handler::{ErasedEndpoint, HandlerAdapter, Request},
    input::{Input, InputType},
    method::Method,
    payload::Payload,
    union::{Errors, Responses},
};

/// A typed endpoint definition.
///
/// `In` is an [`Input`] carrying the request parts, and `Out`/`Err` are
/// tuples of response and error body types. An endpoint holds types and
/// metadata only, never handler code; [`Endpoint::handle`] attaches a handler.
///
/// Endpoints are built in `const` values:
///
/// ```ignore
/// pub const GET_USER: Endpoint<GetUserIn, (User,), (UserNotFound,)> =
///     Endpoint::get("getUser", "/users/:id")
///         .path::<UserPath>()
///         .responses((Response::ok::<User>(),))
///         .errors((Response::of::<UserNotFound>(),));
/// ```
///
/// The path is a route pattern where parameters are written `:name`.
pub struct Endpoint<In, Out: BodyList = (), Err: BodyList = ()> {
    method: Method,
    id: &'static str,
    path: &'static str,
    input: In,
    responses: <Out as BodyList>::Responses,
    errors: <Err as BodyList>::Responses,
    annotations: Annotations,
}

impl Endpoint<Input> {
    /// Defines a `GET` endpoint.
    pub const fn get(id: &'static str, path: &'static str) -> Self {
        Self::new(Method::Get, id, path)
    }

    /// Defines a `POST` endpoint.
    pub const fn post(id: &'static str, path: &'static str) -> Self {
        Self::new(Method::Post, id, path)
    }

    /// Defines a `PUT` endpoint.
    pub const fn put(id: &'static str, path: &'static str) -> Self {
        Self::new(Method::Put, id, path)
    }

    /// Defines a `PATCH` endpoint.
    pub const fn patch(id: &'static str, path: &'static str) -> Self {
        Self::new(Method::Patch, id, path)
    }

    /// Defines a `DELETE` endpoint.
    pub const fn delete(id: &'static str, path: &'static str) -> Self {
        Self::new(Method::Delete, id, path)
    }

    /// Defines a `HEAD` endpoint.
    pub const fn head(id: &'static str, path: &'static str) -> Self {
        Self::new(Method::Head, id, path)
    }

    /// Defines an `OPTIONS` endpoint.
    pub const fn options(id: &'static str, path: &'static str) -> Self {
        Self::new(Method::Options, id, path)
    }

    const fn new(method: Method, id: &'static str, path: &'static str) -> Self {
        Self {
            method,
            id,
            path,
            input: Input::EMPTY,
            responses: (),
            errors: (),
            annotations: Annotations::EMPTY,
        }
    }
}

impl<In, Out, Err> Endpoint<In, Out, Err>
where
    Out: BodyList,
    Err: BodyList,
{
    /// Replaces the input type, keeping every other field.
    const fn with_input<NewIn>(self, input: NewIn) -> Endpoint<NewIn, Out, Err>
    where
        In: Copy,
    {
        Endpoint {
            method: self.method,
            id: self.id,
            path: self.path,
            input,
            responses: self.responses,
            errors: self.errors,
            annotations: self.annotations,
        }
    }

    /// Replaces the declared responses, keeping every other field.
    const fn with_responses<NewOut: BodyList>(
        self,
        responses: NewOut::Responses,
    ) -> Endpoint<In, NewOut, Err>
    where
        In: Copy,
    {
        Endpoint {
            method: self.method,
            id: self.id,
            path: self.path,
            input: self.input,
            responses,
            errors: self.errors,
            annotations: self.annotations,
        }
    }

    /// Replaces the declared errors, keeping every other field.
    const fn with_errors<NewErr: BodyList>(
        self,
        errors: NewErr::Responses,
    ) -> Endpoint<In, Out, NewErr>
    where
        In: Copy,
    {
        Endpoint {
            method: self.method,
            id: self.id,
            path: self.path,
            input: self.input,
            responses: self.responses,
            errors,
            annotations: self.annotations,
        }
    }

    /// Replaces the annotations, keeping every other field.
    #[allow(clippy::large_types_passed_by_value)]
    const fn with_annotations(self, annotations: Annotations) -> Self
    where
        In: Copy,
    {
        Endpoint {
            method: self.method,
            id: self.id,
            path: self.path,
            input: self.input,
            responses: self.responses,
            errors: self.errors,
            annotations,
        }
    }
}

impl<Q, H, B, Out, Err> Endpoint<Input<(), Q, H, B>, Out, Err>
where
    Out: BodyList,
    Err: BodyList,
{
    /// Sets the path parameter type.
    pub const fn path<P: Type + 'static>(self) -> Endpoint<Input<P, Q, H, B>, Out, Err> {
        let input = self.input.with_path::<P>();
        self.with_input(input)
    }
}

impl<P, H, B, Out, Err> Endpoint<Input<P, (), H, B>, Out, Err>
where
    Out: BodyList,
    Err: BodyList,
{
    /// Sets the query parameter type.
    pub const fn query<Q: Type + 'static>(self) -> Endpoint<Input<P, Q, H, B>, Out, Err> {
        let input = self.input.with_query::<Q>();
        self.with_input(input)
    }
}

impl<P, Q, B, Out, Err> Endpoint<Input<P, Q, (), B>, Out, Err>
where
    Out: BodyList,
    Err: BodyList,
{
    /// Sets the typed request headers.
    pub const fn headers<H: Type + 'static>(self) -> Endpoint<Input<P, Q, H, B>, Out, Err> {
        let input = self.input.with_headers::<H>();
        self.with_input(input)
    }
}

impl<P, Q, H, Out, Err> Endpoint<Input<P, Q, H, ()>, Out, Err>
where
    Out: BodyList,
    Err: BodyList,
{
    /// Sets the request payload.
    ///
    /// Bodyless methods such as `GET` cannot take a payload. That is checked
    /// when the router is validated, because the method is runtime metadata
    /// rather than part of the type.
    #[allow(clippy::large_types_passed_by_value)]
    pub const fn payload<B: Type + 'static>(
        self,
        payload: Payload<B>,
    ) -> Endpoint<Input<P, Q, H, B>, Out, Err> {
        let input = self.input.with_payload::<B>(payload.meta());
        self.with_input(input)
    }
}

impl<In, Out, Err> Endpoint<In, Out, Err>
where
    In: Copy,
    Out: BodyList,
    Err: BodyList,
{
    /// Declares the successful responses.
    ///
    /// `R` is a tuple of [`Response`](crate::Response) declarations. The endpoint's `Out` type
    /// becomes the matching tuple of body types.
    pub const fn responses<R>(self, responses: R) -> Endpoint<In, R::Bodies, Err>
    where
        R: ResponseList,
        R::Bodies: BodyList<Responses = R>,
    {
        self.with_responses::<R::Bodies>(responses)
    }

    /// Declares the errors.
    ///
    /// `E` is a tuple of [`Response`](crate::Response) declarations. The endpoint's `Err`
    /// type becomes the matching tuple of body types.
    pub const fn errors<E>(self, errors: E) -> Endpoint<In, Out, E::Bodies>
    where
        E: ResponseList,
        E::Bodies: BodyList<Responses = E>,
    {
        self.with_errors::<E::Bodies>(errors)
    }

    /// Attaches an annotation to the endpoint.
    #[must_use]
    pub const fn annotate(self, annotation: Annotation) -> Self {
        let annotations = self.annotations.push(annotation);
        self.with_annotations(annotations)
    }
}

impl<In, Out, Err> Endpoint<In, Out, Err>
where
    In: InputType + 'static,
    Out: BodyList + 'static,
    Err: BodyList + 'static,
{
    /// Attaches a handler and erases the endpoint's types.
    ///
    /// The handler must be
    /// `Fn(Request<In>) -> impl Future<Output = Result<Responses<Out>, Errors<Err>>>`.
    /// Plain async functions and closures both satisfy it.
    pub fn handle<F, Fut>(self, handler: F) -> ErasedEndpoint
    where
        F: Fn(Request<In>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Responses<Out>, Errors<Err>>> + Send + 'static,
    {
        ErasedEndpoint::new(
            self.method,
            self.id,
            self.path,
            self.annotations,
            Arc::new(HandlerAdapter {
                handler,
                input: self.input.metadata(),
                responses: self.responses.metas(),
                errors: self.errors.metas(),
                _marker: PhantomData,
            }),
        )
    }
}

impl<In, Out, Err> fmt::Debug for Endpoint<In, Out, Err>
where
    Out: BodyList,
    Err: BodyList,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Endpoint")
            .field("method", &self.method)
            .field("id", &self.id)
            .field("path", &self.path)
            .field("annotations", &self.annotations)
            .finish_non_exhaustive()
    }
}
