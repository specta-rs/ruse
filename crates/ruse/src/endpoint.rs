use std::{borrow::Cow, fmt, future::Future, marker::PhantomData, sync::Arc};

use serde::Serialize;

use crate::{
    Reply,
    annotation::{Annotation, Annotations},
    body::Body,
    decode_error::DecodeErrorResponse,
    handler::{
        DecodePlan, ErasedEndpoint, ErasedHandler, HandlerAdapter, NegotiationNeeds, Request,
    },
    input::{DeclaredPayload, Input, InputType},
    meta::ResponseMeta,
    method::Method,
    middleware::{
        Admits, ErrorsWith, Layers, Level, NoOwnMiddleware, ProvidesOf, Stack, Supplied,
        TakeValues,
        list::{Exactly, Nil, TypeList},
        supply,
    },
    payload::{Payload, PayloadOptions},
    prefix,
    status::HttpStatus,
    union::{Errors, ResponseSet, Responses},
};

/// A typed endpoint definition.
///
/// An endpoint is the first step of every Ruse application:
///
/// 1. an `Endpoint` `const` declares the method, path, request parts,
///    responses, errors and group;
/// 2. [`Endpoint::handle`] (or [`handle_with`](Endpoint::handle_with))
///    attaches a handler, checked against that type, and erases the types
///    into an [`ErasedEndpoint`] (or a [`Handled<G>`](crate::Handled) for a
///    grouped endpoint);
/// 3. a [`Router`](crate::Router) collects erased endpoints, directly with
///    [`Router::with`](crate::Router::with) or through a
///    [`Group`](crate::Group) and [`Api`](crate::Api);
/// 4. an adapter such as [`ruse-hyper`](https://docs.rs/ruse-hyper) or
///    [`ruse-workers`](https://docs.rs/ruse-workers) serves the router, and
///    the same `const` drives the typed [`client`](crate::client) and
///    [`ruse-openapi`](https://docs.rs/ruse-openapi).
///
/// The type parameters declare everything about the endpoint's shape:
///
/// - `In` is an [`Input<P, Q, H, B>`](crate::Input): the path, query and
///   headers types and a payload such as [`Json`](crate::Json), by
///   position. A part the endpoint doesn't take is `()` (or
///   [`NoPayload`](crate::NoPayload)), so plain `Input` takes nothing;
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
/// | [`Raw<P>`](crate::Raw)      | the body, undecoded, as `P` documents it |
/// | `Multipart<T>`              | `T`, from a buffered form   |
/// | `MultipartStream<T>`        | the parts, as they arrive   |
/// | `OneOf<(A, B, ..)>`         | the alternative that matched |
///
/// The value holds the method, identifier, path and annotations, never
/// handler code. Builder methods are `const fn`s that only attach metadata;
/// they never change the type, so an endpoint is usually a `const` shared by
/// the server, the client and documentation generators.
///
/// The path is a route pattern starting with `/`, where parameters are
/// written `:name` and each one is a field of the path type, `P` in [`Input`](crate::Input)
/// type. A group's [`GroupDef::PREFIX`](crate::GroupDef::PREFIX),
/// [`Endpoint::prefix`] and [`Router::nest`](crate::Router::nest) can put
/// more segments in front of it; see [`Router`](crate::Router) for how
/// prefixes combine.
///
/// # Examples
///
/// The type parameters come from a `const`'s type or a turbofish, and a
/// closure handler takes its argument and return types from them:
///
/// ```
/// use ruse::{
///     Endpoint, Errors, HttpStatus, Json, NoPayload, Responses, Router, StatusCode, client::{Args, ClientError}, response, Input,
/// };
///
/// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// struct CreateUser {
///     name: String,
/// }
///
/// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// struct User {
///     id: u32,
///     name: String,
/// }
///
/// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// struct ValidationError {
///     message: String,
/// }
///
/// impl HttpStatus for ValidationError {
///     const STATUS: StatusCode = StatusCode::UNPROCESSABLE_ENTITY;
/// }
///
/// type CreateUserApi =
///     Endpoint<Input<(), (), (), Json<CreateUser>>, response::Created<User>, response::Of<ValidationError>>;
///
/// // A `const`'s type.
/// const CREATE_USER: CreateUserApi = Endpoint::post("createUser", "/users");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let create_user = CREATE_USER.handle(|req| async move {
///     if req.payload.name.is_empty() {
///         return Err(Errors::new(ValidationError {
///             message: "name is required".into(),
///         }));
///     }
///     Ok(Responses::new(User {
///         id: 1,
///         name: req.payload.name,
///     }))
/// });
///
/// // A turbofish on an inline definition works the same way.
/// let ping = Endpoint::<Input, response::Ok<String>>::get("ping", "/ping")
///     .handle(|_req| async { Ok(Responses::new("pong".to_owned())) });
///
/// let client = ruse::test::client(Router::new().with(create_user).with(ping));
///
/// let created = CREATE_USER
///     .call(&client, Args::new((), (), (), CreateUser { name: "Ferris".into() }))
///     .await
///     .unwrap();
/// assert_eq!(created.take::<User, _>().unwrap().name, "Ferris");
///
/// let Err(ClientError::Declared(errors)) = CREATE_USER
///     .call(&client, Args::new((), (), (), CreateUser { name: String::new() }))
///     .await
/// else {
///     panic!("expected a validation error");
/// };
/// assert_eq!(errors.take::<ValidationError, _>().unwrap().message, "name is required");
/// # let _ = NoPayload;
/// # }
/// ```
///
/// # Compile errors
///
/// The types are never inferred from the handler passed to
/// [`Endpoint::handle`]. Without a `const`'s type or a turbofish the
/// compiler reports "type annotations needed"; give the endpoint its type:
///
/// ```compile_fail
/// use ruse::{Endpoint, Request, Responses, response, Input};
///
/// async fn ping(_req: Request<Input>) -> ruse::Result<Responses<response::Ok<String>>> {
///     Ok(Responses::new("pong".to_owned()))
/// }
///
/// // Doesn't compile: the handler can't supply the endpoint's types.
/// let ping = Endpoint::get("ping", "/ping").handle(ping);
/// ```
///
/// A malformed type, such as a body type in the `In` slot
/// (`Endpoint<u32>`) or a non-response in `Out`, fails where the endpoint
/// is defined.
pub struct Endpoint<In = Input, Out = (), Err = (), G = ()> {
    method: Method,
    id: &'static str,
    path: &'static str,
    prefix: Option<&'static str>,
    annotations: Option<Annotations>,
    payload: Option<PayloadOptions>,
    responses: Option<Out>,
    errors: Option<Err>,
    decode_error: Option<DecodeErrorResponse>,
    uninterruptible: bool,
    _marker: PhantomData<fn() -> (In, G)>,
}

// The bounds make a malformed endpoint type, such as `Endpoint<u32>` or
// `Endpoint<Input, (User,)>`, fail where the endpoint is defined rather than
// where it's handled. They don't let the handler fill in the endpoint's types:
// `InputType` and `ResponseSet` each have several impls (`()`, every part
// a single `Response` and each tuple length), so they
// narrow nothing on their own. See `handle`.
macro_rules! endpoint_value {
    ($method:expr, $id:expr, $path:expr) => {
        Self {
            method: $method,
            id: $id,
            path: $path,
            prefix: None,
            annotations: None,
            payload: None,
            responses: None,
            errors: None,
            decode_error: None,
            uninterruptible: false,
            _marker: PhantomData,
        }
    };
}

impl<In, Out, Err, G> Endpoint<In, Out, Err, G>
where
    In: InputType,
    Out: ResponseSet,
    Err: ResponseSet,
    G: Stack,
{
    /// Defines a `GET` endpoint.
    ///
    /// `id` names the endpoint. It's the `OpenAPI` `operationId`, namespaced
    /// by the endpoint's group as `"{group}.{id}"` unless the group is
    /// [`TOP_LEVEL`](crate::GroupDef::TOP_LEVEL), and it must be unique in
    /// a router. `path` is the route pattern, with `:name` parameters that
    /// match the fields of the endpoint's path type.
    ///
    /// Neither is checked here: [`Router::validate`](crate::Router::validate)
    /// rejects duplicate identifiers or routes, a malformed pattern and
    /// parameters that don't match the path type. The other constructors take
    /// the same arguments.
    ///
    /// A `GET`, `HEAD` or `OPTIONS` endpoint can't take a payload; put its
    /// input in the query instead. A router also answers
    /// `HEAD` requests for a `GET` endpoint's path; see
    /// [`Router::handle`](crate::Router::handle).
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{Endpoint, response, Input};
    ///
    /// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
    /// struct UserPath {
    ///     id: u32,
    /// }
    ///
    /// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
    /// struct User {
    ///     id: u32,
    ///     name: String,
    /// }
    ///
    /// const GET_USER: Endpoint<Input<UserPath>, response::Ok<User>> =
    ///     Endpoint::get("getUser", "/users/:id");
    /// ```
    pub const fn get(id: &'static str, path: &'static str) -> Self {
        endpoint_value!(Method::Get, id, path)
    }

    /// Defines a `POST` endpoint.
    ///
    /// See [`Endpoint::get`] for the arguments.
    pub const fn post(id: &'static str, path: &'static str) -> Self {
        endpoint_value!(Method::Post, id, path)
    }

    /// Defines a `PUT` endpoint.
    ///
    /// See [`Endpoint::get`] for the arguments.
    pub const fn put(id: &'static str, path: &'static str) -> Self {
        endpoint_value!(Method::Put, id, path)
    }

    /// Defines a `PATCH` endpoint.
    ///
    /// See [`Endpoint::get`] for the arguments.
    pub const fn patch(id: &'static str, path: &'static str) -> Self {
        endpoint_value!(Method::Patch, id, path)
    }

    /// Defines a `DELETE` endpoint.
    ///
    /// See [`Endpoint::get`] for the arguments.
    pub const fn delete(id: &'static str, path: &'static str) -> Self {
        endpoint_value!(Method::Delete, id, path)
    }

    /// Defines a `HEAD` endpoint.
    ///
    /// See [`Endpoint::get`] for the arguments. An explicit `HEAD` endpoint
    /// takes precedence over the implicit one a `GET` endpoint on the same
    /// path provides. It can't take a payload.
    pub const fn head(id: &'static str, path: &'static str) -> Self {
        endpoint_value!(Method::Head, id, path)
    }

    /// Defines an `OPTIONS` endpoint.
    ///
    /// See [`Endpoint::get`] for the arguments. It can't take a payload.
    pub const fn options(id: &'static str, path: &'static str) -> Self {
        endpoint_value!(Method::Options, id, path)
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
    /// [`Group::uninterruptible`](crate::Group::uninterruptible) sets it for
    /// every endpoint in a group.
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{Endpoint, Responses, Input};
    ///
    /// // Charging a card must not stop halfway because the client went away.
    /// const CHARGE: Endpoint = Endpoint::post("charge", "/charge").uninterruptible();
    ///
    /// let charge = CHARGE.handle(|_req| async { Ok(Responses::empty()) });
    /// assert!(charge.is_uninterruptible());
    /// ```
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
    ///
    /// The endpoint's prefix sits inside its group's
    /// [`GroupDef::PREFIX`](crate::GroupDef::PREFIX), which sits inside any
    /// [`Router::nest`](crate::Router::nest) prefixes. A prefix may declare
    /// `:name` parameters; the endpoint's path type must
    /// then have those fields too.
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{Endpoint, Responses, Router, response, Input};
    ///
    /// const VERSION: Endpoint<Input, response::Ok<String>> =
    ///     Endpoint::get("version", "/version").prefix("/api");
    ///
    /// let version = VERSION.handle(|_req| async { Ok(Responses::new("1.0".to_owned())) });
    /// assert_eq!(version.path(), "/api/version");
    ///
    /// // A nested router adds its prefix outside the endpoint's.
    /// let router = Router::new().nest("/v1", Router::new().with(version));
    /// assert_eq!(router.endpoints()[0].path(), "/v1/api/version");
    /// ```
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
    /// order. An item carries at most 16 annotations.
    ///
    /// Annotations are inert metadata for consumers such as
    /// [`ruse-openapi`](https://docs.rs/ruse-openapi); they never change
    /// routing or what the handler receives.
    ///
    /// # Panics
    ///
    /// Panics when the endpoint already carries 16 annotations. In a `const`
    /// this is a compile error.
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{Annotation, Endpoint, Responses, Input};
    /// use ruse_openapi::OpenAPI;
    ///
    /// /// A marker for an annotation this application defines.
    /// struct Owner;
    ///
    /// const HEALTH: Endpoint = Endpoint::get("health", "/health")
    ///     .annotate(OpenAPI::Summary("Liveness check"))
    ///     .annotate(Annotation::str::<Owner>("platform-team"));
    ///
    /// let health = HEALTH.handle(|_req| async { Ok(Responses::empty()) });
    /// let owner = health.annotation::<Owner>().and_then(Annotation::as_str);
    /// assert_eq!(owner, Some("platform-team"));
    /// ```
    #[must_use]
    pub const fn annotate(mut self, annotation: Annotation) -> Self {
        let mut annotations = match self.annotations {
            Some(annotations) => annotations,
            None => Annotations::EMPTY,
        };
        assert!(
            annotations.len < crate::annotation::CAPACITY,
            "an item can carry at most 16 annotations"
        );
        annotations.items[annotations.len] = Some(annotation);
        annotations.len += 1;
        self.annotations = Some(annotations);
        self
    }

    /// Sets the success responses' annotations.
    ///
    /// The argument has the endpoint's `Out` type: one
    /// [`Response`](crate::Response) value per declaration, in order (a single
    /// value when `Out` is one declaration). Each value's type is inferred
    /// from `Out`, so a declaration without annotations is
    /// `Response::new()`. Calling it again replaces the earlier annotations.
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{Endpoint, Json, Response, response, Input};
    /// use ruse_openapi::OpenAPI;
    ///
    /// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
    /// struct CreateUser {
    ///     name: String,
    /// }
    ///
    /// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
    /// struct User {
    ///     id: u32,
    /// }
    ///
    /// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
    /// struct Queued {
    ///     job_id: u32,
    /// }
    ///
    /// const CREATE_USER: Endpoint<
    ///     Input<(), (), (), Json<CreateUser>>,
    ///     (response::Created<User>, response::Accepted<Queued>),
    /// > = Endpoint::post("createUser", "/users").responses((
    ///     Response::new().annotate(OpenAPI::Description("Created")),
    ///     Response::new(),
    /// ));
    /// ```
    #[must_use]
    pub const fn responses(mut self, responses: Out) -> Self {
        self.responses = Some(responses);
        self
    }

    /// Sets the errors' annotations.
    ///
    /// Works like [`Endpoint::responses`], with the endpoint's `Err` type.
    /// Errors added by the endpoint's middleware are annotated by the
    /// middleware's [`ERRORS`](crate::Middleware::ERRORS), not here.
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{Endpoint, Response, errors, response, Input};
    /// use ruse_openapi::OpenAPI;
    ///
    /// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
    /// struct UserPath {
    ///     id: u32,
    /// }
    ///
    /// const DELETE_USER: Endpoint<Input<UserPath>, (), response::Of<errors::NotFound>> =
    ///     Endpoint::delete("deleteUser", "/users/:id")
    ///         .errors(Response::new().annotate(OpenAPI::Description("No such user")));
    /// ```
    #[must_use]
    pub const fn errors(mut self, errors: Err) -> Self {
        self.errors = Some(errors);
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
    /// Calling it again replaces the earlier options. See
    /// [`Payload`](crate::Payload) for the content type and limit options; a
    /// buffered payload is limited to [`DEFAULT_MAX_SIZE`](crate::DEFAULT_MAX_SIZE)
    /// unless set otherwise, and a larger body is answered with `413`.
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{Endpoint, Json, Payload, response, Input};
    /// use ruse_openapi::OpenAPI;
    ///
    /// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
    /// struct CreateUser {
    ///     name: String,
    /// }
    ///
    /// const CREATE_USER: Endpoint<Input<(), (), (), Json<CreateUser>>, response::Created> =
    ///     Endpoint::post("createUser", "/users").payload(
    ///         Payload::new()
    ///             .max_size(16 * 1024)
    ///             .annotate(OpenAPI::Description("The new user")),
    ///     );
    /// ```
    ///
    /// # Compile errors
    ///
    /// An endpoint without a payload has nothing to configure:
    ///
    /// ```compile_fail
    /// use ruse::{Endpoint, Payload, Input};
    ///
    /// const PING: Endpoint = Endpoint::get("ping", "/ping").payload(Payload::new());
    /// ```
    #[must_use]
    pub const fn payload(mut self, payload: Payload<In::Payload>) -> Self {
        self.payload = Some(payload.options());
        self
    }
}

impl<In, Out, Err, G> Endpoint<In, Out, Err, G> {
    /// Replaces the default `400 DecodeError` response for this endpoint.
    ///
    /// When the path, query, headers or body fail to decode, `T` is built
    /// from the [`DecodeError`](crate::DecodeError) and sent as JSON with
    /// `T`'s [`HttpStatus`] status, for example a `422` validation error.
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
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{
    ///     Body, DecodeError, Endpoint, HttpStatus, Json, Responses, Router, StatusCode, response, Input,
    /// };
    ///
    /// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
    /// struct CreateUser {
    ///     name: String,
    /// }
    ///
    /// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
    /// struct User {
    ///     name: String,
    /// }
    ///
    /// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
    /// struct ValidationError {
    ///     message: String,
    /// }
    ///
    /// impl HttpStatus for ValidationError {
    ///     const STATUS: StatusCode = StatusCode::UNPROCESSABLE_ENTITY;
    /// }
    ///
    /// impl From<DecodeError> for ValidationError {
    ///     fn from(error: DecodeError) -> Self {
    ///         Self { message: error.message }
    ///     }
    /// }
    ///
    /// // The replacement is declared in `Err`, so clients know the `422`.
    /// const CREATE_USER: Endpoint<
    ///     Input<(), (), (), Json<CreateUser>>,
    ///     response::Created<User>,
    ///     response::Of<ValidationError>,
    /// > = Endpoint::post("createUser", "/users").on_decode_error::<ValidationError>();
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = Router::new().with(CREATE_USER.handle(|req| async move {
    ///     Ok(Responses::new(User { name: req.payload.name }))
    /// }));
    /// router.validate().unwrap();
    ///
    /// let request = http::Request::post("/users")
    ///     .header("content-type", "application/json")
    ///     .body(Body::from(r#"{"name": 42}"#))
    ///     .unwrap();
    /// let response = router.handle(request).await;
    /// assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    /// # }
    /// ```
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
    ///
    /// The handler is called once per request, after the path, query, headers
    /// and buffered payload have decoded and the endpoint's middleware have
    /// run. Invalid input never reaches it: it's answered `400` (or the
    /// [`on_decode_error`](Self::on_decode_error) replacement), `413` or
    /// `415` before the handler is called. What the handler returns is
    /// encoded with the declaration it matches.
    ///
    /// # Examples
    ///
    /// A named `async fn` takes its types from an endpoint alias through
    /// [`RequestOf`] and [`ReplyOf`]:
    ///
    /// ```
    /// use ruse::{
    ///     Endpoint, Errors, HttpStatus, NoPayload, ReplyOf, RequestOf, Responses, Router, StatusCode, client::{Args, ClientError}, response, Input,
    /// };
    ///
    /// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
    /// struct UserPath {
    ///     id: u32,
    /// }
    ///
    /// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
    /// struct User {
    ///     id: u32,
    ///     name: String,
    /// }
    ///
    /// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
    /// struct UserNotFound {
    ///     id: u32,
    /// }
    ///
    /// impl HttpStatus for UserNotFound {
    ///     const STATUS: StatusCode = StatusCode::NOT_FOUND;
    /// }
    ///
    /// type GetUserApi = Endpoint<Input<UserPath>, response::Ok<User>, response::Of<UserNotFound>>;
    /// const GET_USER: GetUserApi = Endpoint::get("getUser", "/users/:id");
    ///
    /// async fn get_user(req: RequestOf<GetUserApi>) -> ReplyOf<GetUserApi> {
    ///     match req.path.id {
    ///         0 => Err(Errors::new(UserNotFound { id: 0 })),
    ///         id => Ok(Responses::new(User { id, name: "Ferris".into() })),
    ///     }
    /// }
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let client = ruse::test::client(Router::new().with(GET_USER.handle(get_user)));
    ///
    /// let user = GET_USER
    ///     .call(&client, Args::new(UserPath { id: 7 }, (), (), NoPayload))
    ///     .await
    ///     .unwrap()
    ///     .take::<User, _>()
    ///     .unwrap();
    /// assert_eq!(user.id, 7);
    ///
    /// let Err(ClientError::Declared(errors)) = GET_USER
    ///     .call(&client, Args::new(UserPath { id: 0 }, (), (), NoPayload))
    ///     .await
    /// else {
    ///     panic!("expected a declared error");
    /// };
    /// assert!(errors.is::<UserNotFound, _>());
    /// # }
    /// ```
    ///
    /// # Compile errors
    ///
    /// A handler whose request or reply doesn't match the endpoint fails to
    /// compile. Here the handler returns a body no declaration takes; return
    /// one of the declared types, or add a declaration for it:
    ///
    /// ```compile_fail
    /// use ruse::{Endpoint, Responses, response, Input};
    ///
    /// const PING: Endpoint<Input, response::Ok<String>> = Endpoint::get("ping", "/ping");
    ///
    /// let ping = PING.handle(|_req| async { Ok(Responses::new(42_u32)) });
    /// ```
    ///
    /// An endpoint with middleware of its own (`With<G, M>` with a non-empty
    /// `M`) needs its layers, so `handle` doesn't accept it; use
    /// [`handle_with`](Self::handle_with):
    ///
    /// ```compile_fail
    /// use ruse::{Endpoint, Provide, Responses, With, Input};
    ///
    /// #[derive(Clone)]
    /// struct Config;
    ///
    /// const PING: Endpoint<Input, (), (), With<(), (Provide<Config>,)>> =
    ///     Endpoint::get("ping", "/ping");
    ///
    /// let ping = PING.handle(|_req| async { Ok(Responses::empty()) });
    /// ```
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
    pub fn handle<F, Fut, HIn, HP, HOut, HErr, Idx>(self, handler: F) -> G::Handled
    where
        G::Own: NoOwnMiddleware,
        G::Policy: Admits<G::Own>,
        G::Middleware: crate::middleware::ValidStack<Nil, Idx>,
        In: Specifies<HIn>,
        G::Provides: Specifies<HP>,
        Out: Specifies<HOut>,
        G::WithErrors<Err>: Specifies<HErr>,
        HIn: InputType + 'static,
        HP: TakeValues,
        HOut: ResponseSet + 'static,
        HErr: ResponseSet + 'static,
        F: Fn(Request<HIn, HP>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Reply<HOut, HErr>> + Send + 'static,
    {
        let input = HIn::metadata(self.payload.unwrap_or(PayloadOptions::EMPTY));
        let decode = DecodePlan::new(&input);
        let raw = input.raw();
        let has_payload = input.payload().is_some();
        self.erase(
            |responses, errors| {
                let needs = NegotiationNeeds::of(&responses, &errors);
                Arc::new(HandlerAdapter::<_, HIn, HP, HOut, HErr> {
                    handler,
                    input,
                    decode,
                    responses,
                    errors,
                    needs,
                    _marker: PhantomData,
                })
            },
            raw,
            has_payload,
            &[],
        )
    }

    /// Attaches a raw handler to an endpoint.
    ///
    /// This is the escape hatch for responses that bypass the endpoint's
    /// declared encoding entirely, such as a proxy response, a redirect or a
    /// protocol endpoint that writes its own HTTP response. The handler still
    /// receives the endpoint's typed request parts and middleware-provided
    /// values, and the endpoint still validates its input and appears in
    /// validation and `OpenAPI` exactly as its declarations describe.
    ///
    /// The handler returns an `http::Response<Body>` directly instead of
    /// wrapping it in `Ok(Responses::raw(..))` or `Err(Errors::raw(..))`.
    /// Because the response is raw, its status, headers and body are sent as
    /// returned and are not checked against the endpoint's declared response
    /// types.
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{Body, Endpoint, Input, Router};
    ///
    /// const HEALTH: Endpoint<Input, ruse::response::Ok<Body>> =
    ///     Endpoint::get("health", "/health");
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = Router::new().with(HEALTH.handle_raw(|_req| async {
    ///     http::Response::builder()
    ///         .status(200)
    ///         .header("content-type", "text/plain")
    ///         .body(Body::from("ok"))
    ///         .unwrap()
    /// }));
    /// let response = router.handle(http::Request::get("/health").body(Body::empty()).unwrap()).await;
    /// assert_eq!(response.status(), 200);
    /// assert_eq!(response.into_body().collect().await.unwrap(), "ok");
    /// # }
    /// ```
    #[allow(clippy::type_complexity)]
    pub fn handle_raw<F, Fut, HIn, HP, HOut, HErr, Idx>(self, handler: F) -> G::Handled
    where
        G::Own: NoOwnMiddleware,
        G::Policy: Admits<G::Own>,
        G::Middleware: crate::middleware::ValidStack<Nil, Idx>,
        In: Specifies<HIn>,
        G::Provides: Specifies<HP>,
        Out: Specifies<HOut>,
        G::WithErrors<Err>: Specifies<HErr>,
        HIn: InputType + 'static,
        HP: TakeValues,
        HOut: ResponseSet + 'static,
        HErr: ResponseSet + 'static,
        F: Fn(Request<HIn, HP>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = http::Response<Body>> + Send + 'static,
    {
        self.handle(move |req| {
            let response = handler(req);
            async move { Ok::<Responses<HOut>, Errors<HErr>>(Responses::raw(response.await)) }
        })
    }

    /// Attaches a raw handler to an endpoint with middleware of its own.
    ///
    /// Combines [`handle_raw`](Self::handle_raw) with
    /// [`handle_with`](Self::handle_with): `layers` supplies one layer for
    /// each middleware in the endpoint's [`With`], in any order, and the
    /// handler receives the typed request and provided values and returns an
    /// `http::Response<Body>` directly.
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{Body, Endpoint, Input, Provide, Router, State, With, response};
    ///
    /// #[derive(Clone)]
    /// struct Greeting(&'static str);
    ///
    /// const HELLO: Endpoint<Input, response::Ok<Body>, (), With<(), (Provide<Greeting>,)>> =
    ///     Endpoint::get("hello", "/hello");
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = Router::new().with(HELLO.handle_raw_with(
    ///     (State(Greeting("hello")),),
    ///     |req| async move {
    ///         let greeting: &Greeting = req.provided.get();
    ///         http::Response::builder()
    ///             .status(200)
    ///             .body(Body::from(greeting.0))
    ///             .unwrap()
    ///     },
    /// ));
    /// let response = router.handle(http::Request::get("/hello").body(Body::empty()).unwrap()).await;
    /// assert_eq!(response.into_body().collect().await.unwrap(), "hello");
    /// # }
    /// ```
    #[allow(clippy::type_complexity)]
    pub fn handle_raw_with<L, LI, F, Fut, HIn, HP, HOut, HErr, Idx>(
        self,
        layers: L,
        handler: F,
    ) -> G::Handled
    where
        L: TypeList<List: Layers>,
        G::Own: Exactly<<L::List as Layers>::Middleware, LI>,
        G::Policy: Admits<G::Own>,
        G::Middleware: crate::middleware::ValidStack<Nil, Idx>,
        In: Specifies<HIn>,
        G::Provides: Specifies<HP>,
        Out: Specifies<HOut>,
        G::WithErrors<Err>: Specifies<HErr>,
        HIn: InputType + 'static,
        HP: TakeValues,
        HOut: ResponseSet + 'static,
        HErr: ResponseSet + 'static,
        F: Fn(Request<HIn, HP>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = http::Response<Body>> + Send + 'static,
    {
        self.handle_with(layers, move |req| {
            let response = handler(req);
            async move { Ok::<Responses<HOut>, Errors<HErr>>(Responses::raw(response.await)) }
        })
    }

    /// Attaches a handler to an endpoint with middleware of its own.
    ///
    /// `layers` is a tuple with one [`Layer`](crate::Layer) for each
    /// middleware in the endpoint's [`With`](crate::With), in any order. A
    /// [`Provide<T>`](crate::Provide) middleware takes a
    /// [`State(value)`](crate::State).
    ///
    /// A missing layer, a layer for a middleware the endpoint doesn't
    /// declare, or two for the same one fail to compile. The layers of the
    /// endpoint's group and API come from [`Group::middleware`](crate::Group::middleware)
    /// and [`Api::middleware`](crate::Api::middleware). The handler is
    /// checked exactly like [`handle`](Self::handle)'s, and the return type
    /// is the same: an [`ErasedEndpoint`] for `With<(), M>`, a
    /// [`Handled<G>`](crate::Handled) for `With<G, M>`.
    ///
    /// # Examples
    ///
    /// An ungrouped endpoint with its own state:
    ///
    /// ```
    /// use ruse::{
    ///     Endpoint, NoPayload, Provide, Responses, Router, State, With, client::Args, response, Input,
    /// };
    ///
    /// #[derive(Clone)]
    /// struct ServerInfo {
    ///     version: &'static str,
    /// }
    ///
    /// const VERSION: Endpoint<Input, response::Ok<String>, (), With<(), (Provide<ServerInfo>,)>> =
    ///     Endpoint::get("version", "/version");
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let version = VERSION.handle_with((State(ServerInfo { version: "1.2.3" }),), |req| async move {
    ///     let info: &ServerInfo = req.provided.get();
    ///     Ok(Responses::new(info.version.to_owned()))
    /// });
    ///
    /// let client = ruse::test::client(Router::new().with(version));
    /// let responses = VERSION.call(&client, Args::new((), (), (), NoPayload)).await.unwrap();
    /// assert_eq!(responses.take::<String, _>().unwrap(), "1.2.3");
    /// # }
    /// ```
    #[allow(clippy::type_complexity)]
    pub fn handle_with<L, LI, F, Fut, HIn, HP, HOut, HErr, Idx>(
        self,
        layers: L,
        handler: F,
    ) -> G::Handled
    where
        L: TypeList<List: Layers>,
        G::Own: Exactly<<L::List as Layers>::Middleware, LI>,
        G::Policy: Admits<G::Own>,
        G::Middleware: crate::middleware::ValidStack<Nil, Idx>,
        In: Specifies<HIn>,
        G::Provides: Specifies<HP>,
        Out: Specifies<HOut>,
        G::WithErrors<Err>: Specifies<HErr>,
        HIn: InputType + 'static,
        HP: TakeValues,
        HOut: ResponseSet + 'static,
        HErr: ResponseSet + 'static,
        F: Fn(Request<HIn, HP>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Reply<HOut, HErr>> + Send + 'static,
    {
        let mut supplied = Vec::new();
        layers.into_list().erase(&mut supplied);
        let input = HIn::metadata(self.payload.unwrap_or(PayloadOptions::EMPTY));
        let decode = DecodePlan::new(&input);
        let raw = input.raw();
        let has_payload = input.payload().is_some();
        self.erase(
            |responses, errors| {
                let needs = NegotiationNeeds::of(&responses, &errors);
                Arc::new(HandlerAdapter::<_, HIn, HP, HOut, HErr> {
                    handler,
                    input,
                    decode,
                    responses,
                    errors,
                    needs,
                    _marker: PhantomData,
                })
            },
            raw,
            has_payload,
            &supplied,
        )
    }

    /// Builds the erased endpoint around the adapter `make` returns, given
    /// the success and merged error metadata.
    fn erase(
        self,
        make: impl FnOnce(Vec<ResponseMeta>, Vec<ResponseMeta>) -> Arc<dyn ErasedHandler>,
        raw: bool,
        has_payload: bool,
        own: &[Supplied],
    ) -> G::Handled {
        let (path, invalid_prefix) = self.resolved_path();
        let mut slots = Vec::new();
        G::slots(&mut slots);
        supply(&mut slots, Level::Endpoint, own);
        let responses = self.responses.unwrap_or(Out::EMPTY);
        let handler = make(responses.metas(), self.merged_error_values().metas());
        G::wrap(ErasedEndpoint::new(
            self.method,
            self.id,
            path.clone(),
            path,
            invalid_prefix,
            self.annotations.unwrap_or(Annotations::EMPTY),
            handler,
            self.decode_error,
            self.uninterruptible,
            raw,
            has_payload,
            slots,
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
        match self.payload {
            Some(payload) => payload,
            None => PayloadOptions::EMPTY,
        }
    }

    /// The success declarations, with their annotations.
    pub(crate) fn response_values(&self) -> Out
    where
        Out: ResponseSet,
    {
        self.responses.unwrap_or(Out::EMPTY)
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
    pub(crate) fn merged_error_values(&self) -> G::WithErrors<Err>
    where
        Err: ResponseSet,
    {
        G::with_errors(self.errors.unwrap_or(Err::EMPTY))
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
            .field(
                "annotations",
                &self.annotations.unwrap_or(Annotations::EMPTY),
            )
            .field("payload", &self.payload_options())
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
/// Use it with [`ReplyOf`] to write a named handler function for an
/// endpoint alias without repeating its parts. Its
/// [`provided`](Request::provided) values come from the endpoint's
/// middleware.
///
/// # Examples
///
/// ```
/// use ruse::{Endpoint, Json, ReplyOf, RequestOf, Responses, Router, response, Input};
///
/// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// struct CreateUser {
///     name: String,
/// }
///
/// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// struct User {
///     name: String,
/// }
///
/// type CreateUserApi = Endpoint<Input<(), (), (), Json<CreateUser>>, response::Created<User>>;
/// const CREATE_USER: CreateUserApi = Endpoint::post("createUser", "/users");
///
/// async fn create_user(req: RequestOf<CreateUserApi>) -> ReplyOf<CreateUserApi> {
///     Ok(Responses::new(User { name: req.payload.name }))
/// }
///
/// let router = Router::new().with(CREATE_USER.handle(create_user));
/// # router.validate().unwrap();
/// ```
pub type RequestOf<E> = Request<<E as EndpointTypes>::In, ProvidesOf<E>>;

/// The [`Reply`] a handler for the endpoint type `E` returns.
///
/// It's `Result<Responses<Out>, Errors<MergedErrors<E>>>`. Its errors are
/// the endpoint's own followed by its middleware's (see [`MergedErrors`]), so
/// a handler can fail with a middleware's error too. See [`RequestOf`] for an
/// example.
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
