use std::{borrow::Cow, fmt, future::Future, marker::PhantomData, sync::Arc};

use serde::Serialize;

use crate::{
    Reply,
    annotation::{Annotation, Annotations},
    decode_error::DecodeErrorResponse,
    handler::{
        Decoded, ErasedEndpoint, ErasedHandler, HandlerAdapter, RawRequest, Request,
        StateHandlerAdapter, Undecoded,
    },
    input::{DeclaredPayload, InputType},
    meta::ResponseMeta,
    method::Method,
    middleware::{
        Chain, ErrorsWith, Layers, Level, Membership, Middlewares, NoOwnMiddleware, ProvidesOf,
        Stack, Supplied, TakeValues,
        list::{Exactly, Nil, TypeList},
        supply,
    },
    payload::{Payload, PayloadOptions},
    prefix,
    state::State,
    status::HttpStatus,
    union::ResponseSet,
};

/// A typed endpoint definition.
///
/// The type parameters declare everything about the endpoint's shape:
///
/// - `In` lists the request parts: [`Path`](crate::Path),
///   [`Query`](crate::Query), [`Headers`](crate::Headers) and a payload such
///   as [`Json`](crate::Json), alone or in a tuple, in any order. `()` takes
///   nothing. Each part is declared at most once;
/// - `Out` and `Err` are [`Response`](crate::Response) declarations, each
///   one a status, a body and optional typed headers: one alone, or several
///   in a tuple;
/// - `G` is the endpoint's group: `()` for none, a
///   [`GroupDef`](crate::GroupDef), or [`With<G, M>`](crate::With) to add
///   middleware of its own. The group's API and middleware are part of the
///   endpoint's contract, so the endpoint never lists them itself. See
///   [`middleware`](crate::middleware).
///
/// The payload part picks the encoding as well as the type:
///
/// | Payload                     | `req.payload`               |
/// |-----------------------------|-----------------------------|
/// | `Json<T>`                   | `T`, from JSON              |
/// | `Form<T>`, `Xml<T>`         | `T`                         |
/// | `Accepts<T, (Json, Form)>`  | `T`, from either            |
/// | `Text`, `Bytes`             | `String`, `bytes::Bytes`    |
/// | [`Body`](crate::Body)       | the body, as it arrives     |
/// | `Multipart<T>`              | `T`, from a buffered form   |
/// | `MultipartStream<T>`        | the parts, as they arrive   |
/// | `OneOf<(A, B, ..)>`         | the alternative that matched |
///
/// The value holds the method, identifier, path and annotations, never
/// handler code. Builder methods only attach annotations; they never change
/// the type.
///
/// The type parameters come from a `const`'s type or a turbofish. They are
/// never inferred from the handler passed to [`Endpoint::handle`]:
///
/// ```ignore
/// type CreateUserApi = Endpoint<
///     Json<CreateUser>,
///     (response::Created<User, Location>, response::Accepted<Queued>),
///     response::Of<ValidationError>,
/// >;
///
/// // A `const`'s type.
/// pub const CREATE_USER: CreateUserApi = Endpoint::post("createUser", "/users");
///
/// // A turbofish. A closure handler takes its types from the endpoint.
/// CreateUserApi::post("createUser", "/users").handle(|req| async { /* .. */ });
///
/// // Doesn't compile: the handler can't supply the endpoint's types.
/// Endpoint::post("createUser", "/users").handle(create_user);
/// ```
///
/// The path is a route pattern where parameters are written `:name`.
pub struct Endpoint<In = (), Out = (), Err = (), G = ()> {
    method: Method,
    id: &'static str,
    path: &'static str,
    prefix: Option<&'static str>,
    annotations: Annotations,
    payload: PayloadOptions,
    responses: Out,
    errors: Err,
    decode_error: Option<DecodeErrorResponse>,
    uninterruptible: bool,
    _marker: PhantomData<fn() -> (In, G)>,
}

// The bounds make a malformed endpoint type, such as `Endpoint<u32>` or
// `Endpoint<(), (User,)>`, fail where the endpoint is defined rather than
// where it's handled. They don't let the handler fill in the endpoint's types:
// `InputType` and `ResponseSet` each have several impls (`()`, every part
// and tuples of parts; a single `Response` and each tuple length), so they
// narrow nothing on their own. See `handle`.
impl<In, Out, Err, G> Endpoint<In, Out, Err, G>
where
    In: InputType,
    Out: ResponseSet,
    Err: ResponseSet,
    G: Stack,
{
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
            prefix: None,
            annotations: Annotations::EMPTY,
            payload: PayloadOptions::EMPTY,
            responses: Out::EMPTY,
            errors: Err::EMPTY,
            decode_error: None,
            uninterruptible: false,
            _marker: PhantomData,
        }
    }

    /// Makes the handler run to completion when the client disconnects.
    ///
    /// By default a handler's future is dropped when the adapter learns the
    /// client has gone, cancelling it at its next `await`. An uninterruptible
    /// endpoint hands the decode, handler and encode work to the runtime with
    /// [`Spawner`](crate::Spawner) and still waits for its response, so a
    /// dropped response future leaves the work running.
    ///
    /// The guarantee ends with the response: a streaming or WebSocket body is
    /// produced after the handler returns and is still subject to the
    /// connection. Without a spawner in the request's extensions the endpoint
    /// runs inline and cannot be kept alive, so an adapter that means to
    /// honour this must provide one; `ruse-hyper` and `ruse-workers` do.
    #[must_use]
    pub const fn uninterruptible(mut self) -> Self {
        self.uninterruptible = true;
        self
    }

    /// Prefixes the endpoint's path.
    ///
    /// The prefix must start with `/` and must not end with `/`; it is
    /// plainly concatenated with the endpoint's path, and an endpoint path of
    /// `/` becomes the prefix itself. An invalid prefix is reported by
    /// [`Router::validate`](crate::Router::validate), not here.
    ///
    /// The endpoint's full path, including this prefix, is what
    /// [`ErasedEndpoint::path`](crate::ErasedEndpoint::path) returns and what
    /// routing matches on.
    #[must_use]
    pub const fn prefix(mut self, prefix: &'static str) -> Self {
        self.prefix = Some(prefix);
        self
    }

    /// Attaches an annotation to the endpoint.
    ///
    /// A later annotation with the same key replaces an earlier one for
    /// single-valued keys; read it with
    /// [`Annotations::get`](crate::Annotations::get). List-valued consumers
    /// read every annotation with
    /// [`Annotations::get_all`](crate::Annotations::get_all), in insertion
    /// order.
    #[must_use]
    pub const fn annotate(mut self, annotation: Annotation) -> Self {
        self.annotations = self.annotations.push(annotation);
        self
    }

    /// Sets the success responses' annotations.
    ///
    /// The argument has the endpoint's `Out` type: one `Response` value per
    /// declaration, in order. Each value's type is inferred from `Out`, so a
    /// declaration without annotations is just `Response::new()`:
    ///
    /// ```ignore
    /// .responses((
    ///     Response::new().annotate(OpenAPI::Description("Created")),
    ///     Response::new(),
    /// ))
    /// ```
    ///
    /// Calling it again replaces the earlier annotations.
    #[must_use]
    pub const fn responses(mut self, responses: Out) -> Self {
        self.responses = responses;
        self
    }

    /// Sets the errors' annotations.
    ///
    /// Works like [`Endpoint::responses`], with the endpoint's `Err` type.
    #[must_use]
    pub const fn errors(mut self, errors: Err) -> Self {
        self.errors = errors;
        self
    }
}

impl<In, Out, Err, G> Endpoint<In, Out, Err, G>
where
    In: InputType,
    In::Payload: DeclaredPayload,
{
    /// Sets the payload's annotations, content type and limits.
    ///
    /// The payload type comes from the endpoint's input, so
    /// `Payload::new()` needs no type parameter. An endpoint without a
    /// payload ([`NoPayload`](crate::NoPayload)) has nothing to annotate, so
    /// this fails to compile.
    ///
    /// Bodyless methods such as `GET` cannot take a payload. That is checked
    /// when the router is validated, because the method is runtime metadata
    /// rather than part of the type.
    ///
    /// Calling it again replaces the earlier options.
    #[must_use]
    pub const fn payload(mut self, payload: Payload<In::Payload>) -> Self {
        self.payload = payload.options();
        self
    }
}

impl<In, Out, Err, G> Endpoint<In, Out, Err, G> {
    /// Replaces the default `400 DecodeError` response for this endpoint.
    ///
    /// When the path, query, headers or body fail to decode, `T` is built
    /// from the [`DecodeError`](crate::DecodeError) and sent as JSON with
    /// `T`'s [`HttpStatus`] status, for example a `422` validation error:
    ///
    /// ```ignore
    /// const CREATE_USER: CreateUserApi = Endpoint::post("createUser", "/users")
    ///     .on_decode_error::<ValidationError>();
    /// ```
    ///
    /// Only the `400` failures are replaced. `413` and `415` are decided
    /// before decoding and stay as they are. A [`Router::on_decode_error`](crate::Router::on_decode_error)
    /// default applies to every endpoint that doesn't set its own.
    ///
    /// The replacement is a declared response, so the endpoint's `Err` must
    /// include one with `T`'s status and body type, for example
    /// `response::Of<ValidationError>`. Validation rejects an endpoint that
    /// doesn't declare it, so both clients see the status as an ordinary
    /// declared error. An endpoint under a group or router default declares
    /// that replacement too, not just the one it sets itself.
    ///
    /// `T` must be a JSON body with an `HttpStatus` impl that converts from
    /// [`DecodeError`](crate::DecodeError), such as a `ValidationError`
    /// struct. A predefined error like
    /// [`errors::UnprocessableEntity`](crate::errors::UnprocessableEntity)
    /// also works, but drops the message.
    #[must_use]
    pub const fn on_decode_error<T>(mut self) -> Self
    where
        T: From<crate::DecodeError> + Serialize + specta::Type + HttpStatus + Send + 'static,
    {
        self.decode_error = Some(DecodeErrorResponse::new::<T>());
        self
    }
}

impl<In, Out, Err, G> Endpoint<In, Out, Err, G>
where
    Out: ResponseSet,
    Err: ResponseSet,
    G: Stack,
{
    /// Attaches a handler and erases the endpoint's types.
    ///
    /// The handler must be
    /// `Fn(RequestOf<E>) -> impl Future<Output = ReplyOf<E>>` for this
    /// endpoint's type `E`: its request has the endpoint's input and the
    /// values its middleware provide, and its reply has the endpoint's
    /// responses and errors plus its middleware's errors. Plain async
    /// functions and closures both satisfy it.
    ///
    /// The endpoint's types must already be known, from a `const`'s type or a
    /// turbofish. They are never inferred from the handler: the handler is
    /// checked against the endpoint, and a closure takes its argument and
    /// return types from it.
    ///
    /// An endpoint without a group returns an [`ErasedEndpoint`] for
    /// [`Router::with`](crate::Router::with). One in a group returns a
    /// [`Handled<G>`](crate::Handled) that only that group's
    /// [`Group::with`](crate::Group::with) accepts, so its middleware can't be
    /// skipped. An endpoint with middleware of its own, from
    /// [`With`](crate::With), uses [`handle_with`](Self::handle_with) instead,
    /// which takes their layers.
    ///
    /// The endpoint's middleware stack is checked here: every middleware's
    /// `Requires` must be provided by one outside it, and no type may be
    /// provided twice. A duplicate is reported as "type annotations needed"
    /// with "multiple `impl`s satisfying `…: Has<T, _>`" naming the type.
    //
    // CONSTRAINT: type information must only flow from the endpoint to the
    // handler, never back. `Endpoint::get(..).handle(get_user)` must fail with
    // "type annotations needed" rather than infer `In`, `Out`, `Err` and `G`
    // from `get_user`'s signature or from a closure's annotations or body.
    //
    // A plain `F: Fn(Request<In>) -> Fut` bound can't enforce this, because
    // selecting `Fn` for a function item unifies `In` with its argument
    // type. So the handler gets its own type parameters (`HIn`, `HP`, `HOut`,
    // `HErr`), and `Specifies` links each one to the endpoint's. `Specifies`
    // has two impls, `T: Specifies<T>` and `NotInferred<T>: Specifies<T>`:
    //
    // - endpoint type known: only the first impl can match, so the handler's
    //   type is set to it and a closure's signature is deduced from it;
    // - endpoint type unknown: both impls could match, so rustc won't pick
    //   one and reports that the endpoint's types are needed.
    //
    // Keep every use of the endpoint's `In`, `Out`, `Err` and `G` in this
    // function behind `Specifies`. Bounding them directly (for example
    // `In: InputType`) is fine, but anything that unifies them with a
    // handler-side type would reintroduce inference from the handler. The
    // provided values and merged errors are projections of `G` and `Err`, so
    // they're linked through `Specifies` too. The body uses the handler-side
    // types for decoding, which `Specifies` makes equal, and reads the
    // response metadata from `self`, whose `Out: ResponseSet` bound is
    // ambiguous on its own (one impl per tuple length).
    #[allow(clippy::type_complexity)]
    pub fn handle<F, Fut, HIn, HP, HOut, HErr, Idx>(
        self,
        handler: F,
    ) -> <G::Group as Membership>::Handled
    where
        G::Own: NoOwnMiddleware,
        G::Middleware: Chain<Nil, Idx>,
        In: Specifies<HIn>,
        ProvidesOf<Self>: Specifies<HP>,
        Out: Specifies<HOut>,
        MergedErrors<Self>: Specifies<HErr>,
        HIn: InputType + 'static,
        HP: TakeValues,
        HOut: 'static,
        HErr: 'static,
        F: Fn(Request<HIn, HP>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Reply<HOut, HErr>> + Send + 'static,
    {
        let input = HIn::metadata(self.payload);
        self.erase(
            |responses, errors| {
                Arc::new(HandlerAdapter::<_, HIn, HP, HOut, HErr, Decoded> {
                    handler,
                    input,
                    responses,
                    errors,
                    _marker: PhantomData,
                })
            },
            false,
            &[],
        )
    }

    /// Attaches a handler to an endpoint with middleware of its own.
    ///
    /// `layers` is a tuple with one [`Layer`](crate::Layer) for each
    /// middleware in the endpoint's [`With`](crate::With), in any order:
    ///
    /// ```ignore
    /// type CreateUserApi = Endpoint<Json<NewUser>, response::Created<User>, (), With<Users, (RateLimit,)>>;
    ///
    /// users.with(CREATE_USER.handle_with((RateLimitLayer::new(10),), create_user))
    /// ```
    ///
    /// A missing layer, a layer for a middleware the endpoint doesn't
    /// declare, or two for the same one fail to compile. The layers of the
    /// endpoint's group and API come from [`Group::middleware`](crate::Group::middleware)
    /// and [`Api::middleware`](crate::Api::middleware). The handler is
    /// checked exactly like [`handle`](Self::handle)'s.
    #[allow(clippy::type_complexity)]
    pub fn handle_with<L, LI, F, Fut, HIn, HP, HOut, HErr, Idx>(
        self,
        layers: L,
        handler: F,
    ) -> <G::Group as Membership>::Handled
    where
        L: TypeList<List: Layers>,
        G::Own: Exactly<<L::List as Layers>::Middleware, LI>,
        G::Middleware: Chain<Nil, Idx>,
        In: Specifies<HIn>,
        ProvidesOf<Self>: Specifies<HP>,
        Out: Specifies<HOut>,
        MergedErrors<Self>: Specifies<HErr>,
        HIn: InputType + 'static,
        HP: TakeValues,
        HOut: 'static,
        HErr: 'static,
        F: Fn(Request<HIn, HP>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Reply<HOut, HErr>> + Send + 'static,
    {
        let mut supplied = Vec::new();
        layers.into_list().erase(&mut supplied);
        let input = HIn::metadata(self.payload);
        self.erase(
            |responses, errors| {
                Arc::new(HandlerAdapter::<_, HIn, HP, HOut, HErr, Decoded> {
                    handler,
                    input,
                    responses,
                    errors,
                    _marker: PhantomData,
                })
            },
            false,
            &supplied,
        )
    }

    /// Attaches a handler that reads the body itself.
    ///
    /// The handler must be
    /// `Fn(RawRequestOf<E>) -> impl Future<Output = ReplyOf<E>>`. It is
    /// checked against the endpoint exactly like [`Endpoint::handle`].
    ///
    /// The path, query and headers are decoded as usual, but the body is
    /// handed over undecoded as [`RawRequest::body`]: the payload type in
    /// `In` is not decoded and the request's `Content-Type` is not checked,
    /// so a JSON payload accepts any media type. `OpenAPI` still documents
    /// the declared payload.
    ///
    /// Use it for a webhook whose body is verified from its signature, a
    /// proxy, or a body that is decoded with a format Ruse doesn't know.
    ///
    /// Like [`Endpoint::handle`], the endpoint's types must come from a
    /// `const`'s type or a turbofish and are never inferred from the handler.
    #[allow(clippy::type_complexity)]
    pub fn handle_raw<F, Fut, HIn, HP, HOut, HErr, Idx>(
        self,
        handler: F,
    ) -> <G::Group as Membership>::Handled
    where
        G::Own: NoOwnMiddleware,
        G::Middleware: Chain<Nil, Idx>,
        In: Specifies<HIn>,
        ProvidesOf<Self>: Specifies<HP>,
        Out: Specifies<HOut>,
        MergedErrors<Self>: Specifies<HErr>,
        HIn: InputType + 'static,
        HP: TakeValues,
        HOut: 'static,
        HErr: 'static,
        F: Fn(RawRequest<HIn, HP>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Reply<HOut, HErr>> + Send + 'static,
    {
        let input = HIn::metadata(self.payload);
        self.erase(
            |responses, errors| {
                Arc::new(HandlerAdapter::<_, HIn, HP, HOut, HErr, Undecoded> {
                    handler,
                    input,
                    responses,
                    errors,
                    _marker: PhantomData,
                })
            },
            true,
            &[],
        )
    }

    /// Attaches a raw handler to an endpoint with middleware of its own.
    ///
    /// [`handle_raw`](Self::handle_raw) with the layers of
    /// [`handle_with`](Self::handle_with).
    #[allow(clippy::type_complexity)]
    pub fn handle_raw_with<L, LI, F, Fut, HIn, HP, HOut, HErr, Idx>(
        self,
        layers: L,
        handler: F,
    ) -> <G::Group as Membership>::Handled
    where
        L: TypeList<List: Layers>,
        G::Own: Exactly<<L::List as Layers>::Middleware, LI>,
        G::Middleware: Chain<Nil, Idx>,
        In: Specifies<HIn>,
        ProvidesOf<Self>: Specifies<HP>,
        Out: Specifies<HOut>,
        MergedErrors<Self>: Specifies<HErr>,
        HIn: InputType + 'static,
        HP: TakeValues,
        HOut: 'static,
        HErr: 'static,
        F: Fn(RawRequest<HIn, HP>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Reply<HOut, HErr>> + Send + 'static,
    {
        let mut supplied = Vec::new();
        layers.into_list().erase(&mut supplied);
        let input = HIn::metadata(self.payload);
        self.erase(
            |responses, errors| {
                Arc::new(HandlerAdapter::<_, HIn, HP, HOut, HErr, Undecoded> {
                    handler,
                    input,
                    responses,
                    errors,
                    _marker: PhantomData,
                })
            },
            true,
            &supplied,
        )
    }

    /// Builds the erased endpoint around the adapter `make` returns, given
    /// the success and merged error metadata.
    fn erase(
        self,
        make: impl FnOnce(Vec<ResponseMeta>, Vec<ResponseMeta>) -> Arc<dyn ErasedHandler>,
        raw: bool,
        own: &[Supplied],
    ) -> <G::Group as Membership>::Handled {
        let (path, invalid_prefix) = self.resolved_path();
        let mut slots = Vec::new();
        G::slots(&mut slots);
        supply(&mut slots, Level::Endpoint, own);
        let handler = make(self.responses.metas(), self.merged_error_values().metas());
        <G::Group as Membership>::wrap(ErasedEndpoint::new(
            self.method,
            self.id,
            path.clone(),
            path,
            invalid_prefix,
            self.annotations,
            handler,
            self.decode_error,
            self.uninterruptible,
            raw,
            slots,
        ))
    }
}

// State handlers predate typed middleware and only take endpoints whose stack
// has no middleware. They're replaced by a `Provide<T>` middleware in step 6
// of PLAN-MIDDLEWARE.md.
impl<In, Out, Err, G> Endpoint<In, Out, Err, G>
where
    Out: ResponseSet,
    Err: ResponseSet,
    G: Stack<Middleware = Nil, Own = Nil>,
{
    /// Attaches a handler that takes a clone of a registered state value.
    ///
    /// The handler must be
    /// `Fn(State<S>, Request<In>) -> impl Future<Output = Reply<Out, Err>>`.
    /// It is checked against the endpoint exactly like
    /// [`Endpoint::handle`], and the endpoint's types are never inferred from
    /// it.
    ///
    /// `S` is the handler's own type. It is inferred from a typed closure
    /// parameter or an `async fn`, which is the only part of the signature
    /// the endpoint doesn't declare:
    ///
    /// ```ignore
    /// async fn whoami(state: State<AppState>, _req: Request<()>) -> Reply { .. }
    ///
    /// Endpoint::<()>::get("whoami", "/whoami").handle_state(whoami);
    /// ```
    ///
    /// Register the value with [`Router::state`](crate::Router::state) or
    /// [`Group::state`](crate::Group::state). Validation rejects an endpoint
    /// whose state type isn't provided by its group, a merged or nested
    /// router, or the router it was added to.
    pub fn handle_state<F, Fut, HIn, HOut, HErr, S>(
        self,
        handler: F,
    ) -> <G::Group as Membership>::Handled
    where
        In: Specifies<HIn>,
        Out: Specifies<HOut>,
        Err: Specifies<HErr>,
        HIn: InputType + 'static,
        HOut: 'static,
        HErr: 'static,
        S: Clone + Send + Sync + 'static,
        F: Fn(State<S>, Request<HIn>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Reply<HOut, HErr>> + Send + 'static,
    {
        let (path, invalid_prefix) = self.resolved_path();
        <G::Group as Membership>::wrap(ErasedEndpoint::new(
            self.method,
            self.id,
            path.clone(),
            path,
            invalid_prefix,
            self.annotations,
            Arc::new(StateHandlerAdapter::<_, HIn, HOut, HErr, Decoded, S> {
                handler,
                input: HIn::metadata(self.payload),
                responses: self.responses.metas(),
                errors: self.errors.metas(),
                _marker: PhantomData,
            }),
            self.decode_error,
            self.uninterruptible,
            false,
            Vec::new(),
        ))
    }

    /// Attaches a raw handler that also takes a clone of a registered state
    /// value.
    ///
    /// The handler must be
    /// `Fn(State<S>, RawRequest<In>) -> impl Future<Output = Reply<Out, Err>>`.
    /// It combines [`handle_state`](Self::handle_state) with
    /// [`handle_raw`](Self::handle_raw): the body is handed over undecoded
    /// and the rest works like `handle_state`.
    pub fn handle_raw_state<F, Fut, HIn, HOut, HErr, S>(
        self,
        handler: F,
    ) -> <G::Group as Membership>::Handled
    where
        In: Specifies<HIn>,
        Out: Specifies<HOut>,
        Err: Specifies<HErr>,
        HIn: InputType + 'static,
        HOut: 'static,
        HErr: 'static,
        S: Clone + Send + Sync + 'static,
        F: Fn(State<S>, RawRequest<HIn>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Reply<HOut, HErr>> + Send + 'static,
    {
        let (path, invalid_prefix) = self.resolved_path();
        <G::Group as Membership>::wrap(ErasedEndpoint::new(
            self.method,
            self.id,
            path.clone(),
            path,
            invalid_prefix,
            self.annotations,
            Arc::new(StateHandlerAdapter::<_, HIn, HOut, HErr, Undecoded, S> {
                handler,
                input: HIn::metadata(self.payload),
                responses: self.responses.metas(),
                errors: self.errors.metas(),
                _marker: PhantomData,
            }),
            self.decode_error,
            self.uninterruptible,
            true,
            Vec::new(),
        ))
    }
}

impl<In, Out, Err, G> Endpoint<In, Out, Err, G> {
    /// The endpoint's HTTP method.
    pub(crate) const fn method(&self) -> Method {
        self.method
    }

    /// The endpoint's identifier, before any group namespace.
    pub(crate) const fn id(&self) -> &'static str {
        self.id
    }

    /// The payload options set with [`Endpoint::payload`].
    pub(crate) const fn payload_options(&self) -> PayloadOptions {
        self.payload
    }

    /// The success declarations, with their annotations.
    pub(crate) fn response_values(&self) -> Out
    where
        Out: Copy,
    {
        self.responses
    }
}

impl<In, Out, Err, G: Stack> Endpoint<In, Out, Err, G> {
    /// The endpoint's path with its group's and its own prefix, and the
    /// first invalid prefix if there is one.
    pub(crate) fn resolved_path(&self) -> (Cow<'static, str>, Option<&'static str>) {
        let mut path = Cow::Borrowed(self.path);
        let mut invalid = None;
        for prefix in [self.prefix, G::PREFIX].into_iter().flatten() {
            path = Cow::Owned(prefix::join(prefix, &path));
            if invalid.is_none() && !prefix::is_valid(prefix) {
                invalid = Some(prefix);
            }
        }
        (path, invalid)
    }

    /// The endpoint's error declarations followed by its middleware's.
    pub(crate) fn merged_error_values(&self) -> MergedErrors<Self>
    where
        Err: ResponseSet,
    {
        <G::Middleware as Middlewares>::with_errors(self.errors)
    }
}

impl<In, Out: Copy, Err: Copy, G> Copy for Endpoint<In, Out, Err, G> {}

impl<In, Out: Copy, Err: Copy, G> Clone for Endpoint<In, Out, Err, G> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<In, Out, Err, G> fmt::Debug for Endpoint<In, Out, Err, G> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Endpoint")
            .field("method", &self.method)
            .field("id", &self.id)
            .field("path", &self.path)
            .field("prefix", &self.prefix)
            .field("annotations", &self.annotations)
            .field("payload", &self.payload)
            .field("decode_error", &self.decode_error)
            .field("uninterruptible", &self.uninterruptible)
            .finish_non_exhaustive()
    }
}

/// The endpoint's type `Self` fixes the handler's type `T`.
///
/// [`Endpoint::handle`] uses it so the endpoint's types are never inferred
/// from the handler. Users never implement it by hand.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "the handler's `{T}` doesn't match the endpoint's `{Self}`",
    label = "handler doesn't match the endpoint"
)]
pub trait Specifies<T> {}

impl<T> Specifies<T> for T {}

impl<T> Specifies<T> for NotInferred<T> {}

/// Exists only to make [`Specifies`] ambiguous when the endpoint's type is
/// unknown. Seeing it in an error means the endpoint needs its types, from a
/// `const`'s type or a turbofish such as `Endpoint::<In, Out, Err>::get(..)`.
#[doc(hidden)]
#[derive(Debug)]
pub struct NotInferred<T>(PhantomData<T>);

/// Names an endpoint type's parts.
///
/// [`RequestOf`] and [`ReplyOf`] use it so a handler can take its types from
/// an endpoint alias. Users never implement it by hand.
#[doc(hidden)]
pub trait EndpointTypes {
    /// The endpoint's input.
    type In;
    /// The endpoint's success declarations.
    type Out;
    /// The endpoint's error declarations.
    type Err;
    /// The endpoint's group slot: `()`, a [`GroupDef`](crate::GroupDef) or
    /// a [`With`](crate::With).
    type Group;
}

impl<In, Out, Err, G> EndpointTypes for Endpoint<In, Out, Err, G> {
    type In = In;
    type Out = Out;
    type Err = Err;
    type Group = G;
}

/// The [`Request`] a handler for the endpoint type `E` receives.
///
/// ```ignore
/// async fn create_user(req: RequestOf<CreateUserApi>) -> ReplyOf<CreateUserApi> { .. }
/// ```
///
/// Its [`provided`](Request::provided) values come from the endpoint's
/// middleware.
pub type RequestOf<E> = Request<<E as EndpointTypes>::In, ProvidesOf<E>>;

/// The [`RawRequest`] a [`handle_raw`](Endpoint::handle_raw) handler for the
/// endpoint type `E` receives.
///
/// ```ignore
/// async fn webhook(req: RawRequestOf<WebhookApi>) -> ReplyOf<WebhookApi> { .. }
/// ```
pub type RawRequestOf<E> = RawRequest<<E as EndpointTypes>::In, ProvidesOf<E>>;

/// The [`Reply`] a handler for the endpoint type `E` returns.
///
/// Its errors are the endpoint's own followed by its middleware's (see
/// [`MergedErrors`]), so a handler can fail with a middleware's error too.
pub type ReplyOf<E> = Reply<<E as EndpointTypes>::Out, MergedErrors<E>>;

/// The errors the endpoint type `E` can respond with: its `Err`
/// declarations, then those of every middleware in its stack, outermost
/// first.
///
/// An endpoint without middleware keeps `Err` exactly. With middleware it's
/// a [`Merge`](crate::Merge) of the two, which handlers build with
/// [`Errors::new`](crate::Errors::new) and clients read with
/// [`Errors::take`](crate::Errors::take) as usual.
pub type MergedErrors<E> = ErrorsWith<<E as EndpointTypes>::Group, <E as EndpointTypes>::Err>;
