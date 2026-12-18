//! Typed middleware: declarations, stacks and the values they provide.
//!
//! A middleware is declared once, as a type implementing [`Middleware`], and
//! applies at one of three levels, as in Effect's `HttpApi`:
//!
//! - an API, through [`ApiDef::Middleware`];
//! - a group, through [`GroupDef::Middleware`];
//! - an endpoint, through [`With<G, M>`](With) in the endpoint's group slot.
//!
//! An endpoint names only its group (`Endpoint<In, Out, Err, Users>`). Its
//! effective middleware, outermost first, is its API's, then its group's,
//! then its own; [`Stack`] computes it. Handlers, the client and `OpenAPI`
//! all read the endpoint's type, so adding a middleware to a group changes
//! every endpoint in it without touching any endpoint.
//!
//! The declaration is inert. Its behaviour is a [`Layer`], supplied
//! separately by whoever builds the level that declares it:
//!
//! | Declared in               | Layer supplied with                                   |
//! |---------------------------|-------------------------------------------------------|
//! | [`ApiDef::Middleware`]    | [`Api::middleware`](crate::Api::middleware)           |
//! | [`GroupDef::Middleware`]  | [`Group::middleware`](crate::Group::middleware)       |
//! | [`With`] on the endpoint  | [`Endpoint::handle_with`](crate::Endpoint::handle_with) |
//!
//! [`Provide<T>`](crate::Provide) is a ready-made declaration for shared
//! state; its layer is [`State<T>`](crate::State), supplied with `.state(value)`.
//!
//! # Order
//!
//! A request runs through the stack outermost first: the API's middleware,
//! then the group's, then the endpoint's own, then the handler. The response
//! comes back through them in reverse, so an outer layer sees, and can
//! change, everything inside it. In a tuple such as `(A, B)`, `A` is outside
//! `B`. Middleware runs before the endpoint's request parts are decoded, so
//! it can reject a request without reading its body.
//!
//! # The contract
//!
//! Each declaration's associated types are checked against every stack it's
//! used in:
//!
//! - [`Provides`](Middleware::Provides) values are handed to everything
//!   inside the middleware. The handler reads them by type from
//!   [`Request::provided`](crate::Request::provided) with [`Provided::get`];
//!   an inner layer reads them with [`Next::get`].
//! - [`Requires`](Middleware::Requires) values must be provided by a
//!   middleware *outside* this one.
//! - [`Errors`](Middleware::Errors) are added to the errors of every endpoint
//!   the middleware applies to: the endpoint's own `Err` first, then each
//!   middleware's, outermost first ([`ErrorsWith`]). A handler may return
//!   them too, the client decodes them as
//!   [`ClientError::Declared`](crate::client::ClientError::Declared), and
//!   `OpenAPI` documents them on every operation.
//! - [`Security`](Middleware::Security) schemes make it a security
//!   middleware: its layer receives the decoded credential and a Rust client
//!   must [`authenticate`](crate::client::Client::authenticate) for it. See
//!   [`security`](crate::security).
//!
//! # Examples
//!
//! An API that gives every request an id, a group that reads the caller from
//! a header, and an endpoint only `root` may call. The handlers and the
//! client see `Unauthorized` and `Forbidden`, though no endpoint declares
//! them:
//!
//! ```
//! use http::Response as HttpResponse;
//! use ruse::{
//!     Api, ApiDef, Body, Endpoint, Errors, Group, GroupDef, Layer, LayerRequest, Middleware, Next, Responses, Router, With, client::{Args, Client, ClientError}, errors, response, test::RouterTransport, Input,
//! };
//!
//! /// The request's id, provided by `RequestIds`.
//! struct RequestId(u64);
//!
//! /// The caller, provided by `UserHeader`.
//! struct User(String);
//!
//! // Declarations: what each middleware provides, requires and fails with.
//!
//! struct RequestIds;
//! impl Middleware for RequestIds {
//!     type Provides = (RequestId,);
//!     type Requires = ();
//!     type Errors = ();
//!     type Security = ();
//! }
//!
//! struct UserHeader;
//! impl Middleware for UserHeader {
//!     type Provides = (User,);
//!     type Requires = ();
//!     type Errors = response::Of<errors::Unauthorized>;
//!     type Security = ();
//! }
//!
//! struct RootOnly;
//! impl Middleware for RootOnly {
//!     type Provides = ();
//!     // Checked at compile time: `UserHeader` runs outside `RootOnly`.
//!     type Requires = (User,);
//!     type Errors = response::Of<errors::Forbidden>;
//!     type Security = ();
//! }
//!
//! // The API and its group.
//!
//! struct MyApi;
//! impl ApiDef for MyApi {
//!     type Middleware = (RequestIds,);
//!     type Policy = ();
//! }
//!
//! struct Admin;
//! impl GroupDef for Admin {
//!     const ID: &'static str = "admin";
//!     type Api = MyApi;
//!     type Middleware = (UserHeader,);
//! }
//!
//! // `WHOAMI` runs `RequestIds`, then `UserHeader`. `RESET` runs `RootOnly` too.
//! const WHOAMI: Endpoint<Input, response::Ok<String>, (), Admin> =
//!     Endpoint::get("whoami", "/whoami");
//! const RESET: Endpoint<Input, response::Ok<String>, (), With<Admin, (RootOnly,)>> =
//!     Endpoint::post("reset", "/reset");
//!
//! // Layers: the behaviour. Dependencies would be fields.
//!
//! struct RequestIdsLayer;
//! impl Layer for RequestIdsLayer {
//!     type Middleware = RequestIds;
//!
//!     async fn call(
//!         &self,
//!         request: LayerRequest,
//!         next: Next<RequestIds>,
//!     ) -> Result<HttpResponse<Body>, Errors<()>> {
//!         Ok(next.run(request, (RequestId(7),)).await)
//!     }
//! }
//!
//! struct UserHeaderLayer;
//! impl Layer for UserHeaderLayer {
//!     type Middleware = UserHeader;
//!
//!     async fn call(
//!         &self,
//!         request: LayerRequest,
//!         next: Next<UserHeader>,
//!     ) -> Result<HttpResponse<Body>, Errors<response::Of<errors::Unauthorized>>> {
//!         let Some(name) = request.headers().get("x-user").and_then(|v| v.to_str().ok()) else {
//!             return Err(Errors::new(errors::Unauthorized));
//!         };
//!         let user = User(name.to_owned());
//!         Ok(next.run(request, (user,)).await)
//!     }
//! }
//!
//! struct RootOnlyLayer;
//! impl Layer for RootOnlyLayer {
//!     type Middleware = RootOnly;
//!
//!     async fn call(
//!         &self,
//!         request: LayerRequest,
//!         next: Next<RootOnly>,
//!     ) -> Result<HttpResponse<Body>, Errors<response::Of<errors::Forbidden>>> {
//!         let user: &User = next.get();
//!         if user.0 != "root" {
//!             return Err(Errors::new(errors::Forbidden));
//!         }
//!         Ok(next.run(request, ()).await)
//!     }
//! }
//!
//! fn app() -> Router {
//!     let admin = Group::<Admin>::new()
//!         .middleware(UserHeaderLayer)
//!         .with(WHOAMI.handle(|req| async move {
//!             let id: &RequestId = req.provided.get();
//!             let user: &User = req.provided.get();
//!             Ok(Responses::new(format!("{} #{}", user.0, id.0)))
//!         }))
//!         // `RootOnly` is the endpoint's own, so its layer is supplied here.
//!         .with(RESET.handle_with((RootOnlyLayer,), |_req| async {
//!             Ok(Responses::new("reset".to_owned()))
//!         }));
//!
//!     Api::<MyApi>::new()
//!         .middleware(RequestIdsLayer)
//!         .group(admin)
//!         .into_router()
//! }
//!
//! fn as_user(name: &'static str) -> Client<RouterTransport> {
//!     ruse::test::client(app()).map_request(move |mut request| {
//!         request.headers_mut().insert("x-user", name.parse().unwrap());
//!         request
//!     })
//! }
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() {
//! let none = || Args::new((), (), (), ruse::NoPayload);
//!
//! // `UserHeader`'s error, though `WHOAMI` declares none.
//! let anonymous = ruse::test::client(app());
//! let Err(ClientError::Declared(errors)) = WHOAMI.call(&anonymous, none()).await else {
//!     panic!("expected a 401");
//! };
//! assert!(errors.is::<errors::Unauthorized, _>());
//!
//! let ferris = as_user("ferris");
//! let me = WHOAMI.call(&ferris, none()).await.unwrap();
//! assert_eq!(me.take::<String, _>().unwrap(), "ferris #7");
//!
//! // `RootOnly`'s error.
//! let Err(ClientError::Declared(errors)) = RESET.call(&ferris, none()).await else {
//!     panic!("expected a 403");
//! };
//! assert!(errors.is::<errors::Forbidden, _>());
//!
//! let reset = RESET.call(&as_user("root"), none()).await.unwrap();
//! assert_eq!(reset.take::<String, _>().unwrap(), "reset");
//! # }
//! ```
//!
//! # Compile errors
//!
//! The stack is checked when a handler is attached and when a group or API
//! is added to a router. The usual mistakes, and where each is shown:
//!
//! - a middleware without a layer: "the middleware `…` still need layers"
//!   ([`Complete`]);
//! - a layer for a middleware the group or API doesn't declare: "type
//!   mismatch resolving `<L as Layer>::Middleware == …`"
//!   ([`Layer`]);
//! - `handle` on an endpoint with middleware of its own: "this endpoint has
//!   middleware of its own" ([`NoOwnMiddleware`]);
//! - a `Requires` that nothing outside provides, or a type provided twice
//!   ([`Chain`]);
//! - reading a value the stack doesn't provide: "`T` is not in the list `…`"
//!   ([`Provided`]);
//! - adding a grouped endpoint to a [`Router`](crate::Router) directly:
//!   "expected `ErasedEndpoint`, found `Handled<G>`" ([`Handled`]);
//! - a group slot that isn't `()`, a [`GroupDef`] or a [`With`] ([`Stack`]);
//! - an API policy that rejects an endpoint ([`Admits`]);
//! - calling a secured endpoint from a client that hasn't authenticated
//!   ([`Authenticated`]).
#[rustfmt::skip] // generated impls, kept on one line each
pub mod list;
mod runtime;

pub use runtime::{
    Context, Layer, LayerRequest, Layers, Next, ProvideValues, Supplied, TakeValues,
};
pub(crate) use runtime::{Level, Rest, Slot, supply};

use std::marker::PhantomData;

use crate::{endpoint::EndpointTypes, security::SchemeList, union::ResponseSet};

use list::{AllUnique, Concat, Cons, Has, List, Nil, Remove, Subset, TypeList};

/// A middleware declaration: what a middleware provides, requires, fails
/// with and authenticates.
///
/// It's a type with no behaviour of its own, like an Effect middleware tag;
/// its behaviour is a [`Layer`] (or a
/// [`SecurityLayer`](crate::security::SecurityLayer)) supplied separately.
/// List it in an [`ApiDef`], a [`GroupDef`] or a [`With`], and every endpoint
/// under it inherits its contract:
///
/// - `Provides` lists the values it hands to everything inside it, including
///   the handler, which reads them from `req.provided`;
/// - `Requires` lists the values it reads from middleware outside it. Each
///   one must be provided by an earlier middleware in the endpoint's stack.
///   External dependencies, such as a database pool, aren't requirements:
///   they're fields of the layer;
/// - `Errors` are the responses it can fail with. They're added to every
///   endpoint it applies to, so handlers, the client and `OpenAPI` see them;
/// - `Security` lists the security schemes it reads, `()` for none. They're
///   documented in `OpenAPI`, and the Rust client must authenticate for
///   them.
///
/// `Provides` and `Requires` are tuples of up to eight types, such as `()` or
/// `(Session,)`. Provided values must be `Send + Sync + 'static`. Associated
/// type defaults aren't stable, so every associated type is written out.
///
/// # Examples
///
/// A middleware that reads a tenant from the session another middleware
/// provides:
///
/// ```
/// use ruse::{Middleware, errors, response, Input};
///
/// struct Session {
///     tenant: u64,
/// }
/// struct Tenant(u64);
///
/// struct TenantFromSession;
/// impl Middleware for TenantFromSession {
///     type Provides = (Tenant,);
///     type Requires = (Session,);
///     type Errors = response::Of<errors::NotFound>;
///     type Security = ();
/// }
/// ```
///
/// See the [module documentation](self) for a complete application.
///
/// # Compile errors
///
/// A `Requires` entry that no middleware outside this one provides fails
/// when a handler is attached, with "`Session` is not in the list `Nil`" (the
/// list being what the outer middleware provide). Move the providing
/// middleware outwards, before this one in the tuple or to an outer level:
///
/// ```compile_fail,E0277
/// # use http::Response as HttpResponse;
/// # use ruse::{Body, Endpoint, Errors, GroupDef, Layer, LayerRequest, Middleware, Next, Responses, response, Input};
/// struct Session;
///
/// struct Auth;
/// impl Middleware for Auth {
///     type Provides = (Session,);
///     type Requires = ();
///     type Errors = ();
///     type Security = ();
/// }
///
/// struct NeedsSession;
/// impl Middleware for NeedsSession {
///     type Provides = ();
///     type Requires = (Session,);
///     type Errors = ();
///     type Security = ();
/// }
///
/// struct Users;
/// impl GroupDef for Users {
///     const ID: &'static str = "users";
///     type Api = ();
///     // Wrong: `NeedsSession` runs outside `Auth`. Write `(Auth, NeedsSession)`.
///     type Middleware = (NeedsSession, Auth);
/// }
///
/// const ME: Endpoint<Input, response::Ok<String>, (), Users> = Endpoint::get("me", "/me");
/// let _ = ME.handle(|_req| async { Ok(Responses::new(String::new())) });
/// ```
///
/// Two middleware in one stack providing the same type would make
/// `req.provided.get::<T>()` ambiguous, so it fails with "type annotations
/// needed" and "multiple `impl`s satisfying `…: Has<Session, _>`". Wrap one
/// of the values in a newtype:
///
/// ```compile_fail,E0283
/// # use ruse::{Endpoint, GroupDef, Middleware, Responses, response, Input};
/// struct Session;
///
/// struct Auth;
/// impl Middleware for Auth {
///     type Provides = (Session,);
///     type Requires = ();
///     type Errors = ();
///     type Security = ();
/// }
///
/// struct Users;
/// impl GroupDef for Users {
///     const ID: &'static str = "users";
///     type Api = ();
///     type Middleware = (Auth, Auth);
/// }
///
/// const ME: Endpoint<Input, response::Ok<String>, (), Users> = Endpoint::get("me", "/me");
/// let _ = ME.handle(|_req| async { Ok(Responses::new(String::new())) });
/// ```
pub trait Middleware: 'static {
    /// The values this middleware provides to everything inside it, as a
    /// tuple such as `(Session,)`.
    ///
    /// Its layer passes them to [`Next::run`]; the handler reads them with
    /// [`Provided::get`] and inner layers with [`Next::get`].
    type Provides: TypeList;
    /// The values this middleware reads from middleware outside it, as a
    /// tuple such as `(Session,)`.
    ///
    /// Its layer reads them with [`Next::get`]. Every stack the middleware is
    /// used in must provide them outside it, or attaching a handler fails to
    /// compile.
    type Requires: TypeList;
    /// The responses this middleware can fail with: `()`, a declaration such
    /// as `response::Of<errors::Unauthorized>`, or a tuple of them.
    ///
    /// They're appended to the errors of every endpoint the middleware
    /// applies to (see [`ErrorsWith`]); its layer returns them as
    /// [`Errors`](crate::Errors), and they're encoded like a handler's.
    type Errors: ResponseSet;
    /// The security schemes this middleware reads, any one of which is
    /// enough: `()` for an ordinary middleware, or a tuple such as
    /// `(security::Bearer<SessionToken>,)`. A security middleware's layer
    /// implements [`SecurityLayer`](crate::security::SecurityLayer) and
    /// receives the decoded credential. See [`security`](crate::security).
    type Security: SchemeList;

    /// Annotations on the error declarations, like
    /// [`Endpoint::errors`](crate::Endpoint::errors).
    ///
    /// The default has none. Override it to describe an error in `OpenAPI`:
    ///
    /// ```
    /// use ruse::{Middleware, Response, errors, response, Input};
    /// use ruse_openapi::OpenAPI;
    ///
    /// struct SessionAuth;
    /// impl Middleware for SessionAuth {
    ///     type Provides = ();
    ///     type Requires = ();
    ///     type Errors = response::Of<errors::Unauthorized>;
    ///     type Security = ();
    ///
    ///     const ERRORS: Self::Errors =
    ///         Response::new().annotate(OpenAPI::Description("Missing or invalid session"));
    /// }
    /// ```
    const ERRORS: Self::Errors = <Self::Errors as ResponseSet>::EMPTY;

    /// The OAuth scopes required when this middleware's security scheme is
    /// used, written into the `OpenAPI` security requirement and listed by
    /// [`ErasedEndpoint::scopes`](crate::ErasedEndpoint::scopes).
    ///
    /// The default has none. Override it on security middleware whose
    /// endpoints require scopes. Ruse doesn't check scopes at runtime; the
    /// layer does:
    ///
    /// ```
    /// use ruse::{Endpoint, Middleware, Router, With, response, security::{Bearer, Name}, Input};
    /// # use ruse::{Body, Errors, LayerRequest, Next, Responses, security::{CredentialOf, SecurityLayer}};
    /// # use http::Response as HttpResponse;
    ///
    /// struct Token;
    /// impl Name for Token {
    ///     const NAME: &'static str = "token";
    /// }
    ///
    /// struct CanApprove;
    /// impl Middleware for CanApprove {
    ///     type Provides = ();
    ///     type Requires = ();
    ///     type Errors = ();
    ///     type Security = (Bearer<Token>,);
    ///     const SCOPES: &'static [&'static str] = &["deployments:approve"];
    /// }
    /// # struct CanApproveLayer;
    /// # impl SecurityLayer for CanApproveLayer {
    /// #     type Middleware = CanApprove;
    /// #     async fn authenticate(
    /// #         &self,
    /// #         _token: CredentialOf<CanApprove>,
    /// #         request: LayerRequest,
    /// #         next: Next<CanApprove>,
    /// #     ) -> Result<HttpResponse<Body>, Errors<()>> {
    /// #         Ok(next.run(request, ()).await)
    /// #     }
    /// # }
    ///
    /// const APPROVE: Endpoint<Input, response::Ok<String>, (), With<(), (CanApprove,)>> =
    ///     Endpoint::post("approve", "/approve");
    ///
    /// let router = Router::new().with(APPROVE.handle_with((CanApproveLayer,), |_req| async {
    ///     Ok(Responses::new("approved".to_owned()))
    /// }));
    /// let scopes: Vec<_> = router.endpoints()[0].scopes().collect();
    /// assert_eq!(scopes, ["deployments:approve"]);
    /// ```
    const SCOPES: &'static [&'static str] = &[];
}
/// A cons list of middleware declarations, outermost first: an endpoint's
/// effective stack, [`Stack::Middleware`].
///
/// It folds the declarations' contracts together:
/// [`Provides`](Self::Provides) is every middleware's `Provides`, in order,
/// and [`Errors`](Self::Errors) every middleware's `Errors`. Implemented for
/// every list of [`Middleware`] types; users never implement it, and rarely
/// name it outside the [`ErrorsWith`], [`ProvidesOf`] and [`SecuredOf`]
/// aliases.
pub trait Middlewares: List {
    /// The values the middleware provide, outermost first.
    type Provides: List;
    /// The middleware with security schemes, outermost first: the ones a
    /// client must [`authenticate`](crate::client::Client::authenticate) for.
    type Secured: List;
    /// The responses the middleware can fail with, outermost first.
    type Errors: ResponseSet;
    /// The middleware's error declarations, with their annotations.
    #[doc(hidden)]
    fn errors() -> Self::Errors;

    /// An endpoint's errors `Err` followed by the middleware's.
    ///
    /// Without middleware it's `Err` itself, so an endpoint without a group
    /// keeps exactly the error type it declares.
    type WithErrors<Err: ResponseSet>: ResponseSet;

    /// Appends the middleware's error declarations to `errors`.
    fn with_errors<Err: ResponseSet>(errors: Err) -> Self::WithErrors<Err>;

    /// Appends a slot for every middleware, outermost first.
    #[doc(hidden)]
    #[allow(private_interfaces)]
    fn slots(level: Level, out: &mut Vec<Slot>);
}

impl Middlewares for Nil {
    type Provides = Nil;
    type Secured = Nil;
    type Errors = ();

    fn errors() -> Self::Errors {}
    type WithErrors<Err: ResponseSet> = Err;

    fn with_errors<Err: ResponseSet>(errors: Err) -> Err {
        errors
    }

    #[allow(private_interfaces)]
    fn slots(_: Level, _: &mut Vec<Slot>) {}
}

impl<M, T> Middlewares for Cons<M, T>
where
    M: Middleware,
    T: Middlewares,
    <M::Provides as TypeList>::List: Concat<T::Provides>,
{
    type Provides = <<M::Provides as TypeList>::List as Concat<T::Provides>>::Output;
    type Secured = <M::Security as SchemeList>::Keep<M, T::Secured>;
    type Errors = <T::Errors as ResponseSet>::Joined<M::Errors>;
    type WithErrors<Err: ResponseSet> = <Self::Errors as ResponseSet>::Joined<Err>;

    fn errors() -> Self::Errors {
        T::errors().joined_with(M::ERRORS)
    }

    fn with_errors<Err: ResponseSet>(errors: Err) -> Self::WithErrors<Err> {
        Self::errors().joined_with(errors)
    }

    #[allow(private_interfaces)]
    fn slots(level: Level, out: &mut Vec<Slot>) {
        out.push(Slot {
            level,
            key: std::any::TypeId::of::<M>(),
            name: std::any::type_name::<M>(),
            security: <M::Security as SchemeList>::METAS,
            scopes: M::SCOPES,
            layer: None,
        });
        T::slots(level, out);
    }
}

/// A tuple of middleware declarations, as written in [`ApiDef`],
/// [`GroupDef`] and [`With`]: `()` or a tuple of up to eight [`Middleware`]
/// types, outermost first.
///
/// Implemented for every such tuple; users never implement it.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a list of middleware",
    label = "expected a tuple of `Middleware` types",
    note = "write `()` for none, or a tuple such as `(SessionAuth,)`, of at most eight"
)]
pub trait MiddlewareList: TypeList<List: Middlewares> {}

impl<T: TypeList<List: Middlewares>> MiddlewareList for T {}

/// An API: the middleware every group in it runs under, and the policy its
/// endpoints must meet.
///
/// Implement it on a marker type, name it in each group's
/// [`GroupDef::Api`], and build it with [`Api`](crate::Api), which supplies
/// the API-wide layers and collects the groups. `()` is the API with no
/// middleware and the permissive policy, for groups that don't need one;
/// such groups can be added straight to a [`Router`](crate::Router) with
/// [`Router::group`](crate::Router::group).
///
/// # Examples
///
/// ```
/// use http::Response as HttpResponse;
/// use ruse::{
///     Api, ApiDef, Body, Endpoint, Errors, Group, GroupDef, Layer, LayerRequest, Middleware, Next, Responses, response, Input,
/// };
///
/// /// Adds `x-powered-by` to every response.
/// struct PoweredBy;
/// impl Middleware for PoweredBy {
///     type Provides = ();
///     type Requires = ();
///     type Errors = ();
///     type Security = ();
/// }
///
/// struct PoweredByLayer;
/// impl Layer for PoweredByLayer {
///     type Middleware = PoweredBy;
///
///     async fn call(
///         &self,
///         request: LayerRequest,
///         next: Next<PoweredBy>,
///     ) -> Result<HttpResponse<Body>, Errors<()>> {
///         let mut response = next.run(request, ()).await;
///         response.headers_mut().insert("x-powered-by", "ruse".parse().unwrap());
///         Ok(response)
///     }
/// }
///
/// struct MyApi;
/// impl ApiDef for MyApi {
///     type Middleware = (PoweredBy,);
///     type Policy = ();
/// }
///
/// struct Health;
/// impl GroupDef for Health {
///     const ID: &'static str = "health";
///     type Api = MyApi;
///     type Middleware = ();
/// }
///
/// const PING: Endpoint<Input, response::Ok<String>, (), Health> = Endpoint::get("ping", "/ping");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = Api::<MyApi>::new()
///     .middleware(PoweredByLayer)
///     .group(Group::<Health>::new().with(PING.handle(|_req| async {
///         Ok(Responses::new("pong".to_owned()))
///     })))
///     .into_router();
///
/// let client = ruse::test::client(router);
/// let args = ruse::client::Args::new((), (), (), ruse::NoPayload);
/// let (pong, parts) = PING.call_with_raw(&client, args).await.unwrap();
/// assert_eq!(pong.take::<String, _>().unwrap(), "pong");
/// assert_eq!(parts.headers["x-powered-by"], "ruse");
/// # }
/// ```
pub trait ApiDef: 'static {
    /// The API-wide middleware, outermost first: a tuple such as
    /// `(RequestIds,)`, or `()` for none.
    ///
    /// It runs outside every group's middleware. Supply each layer with
    /// [`Api::middleware`](crate::Api::middleware).
    type Middleware: MiddlewareList;
    /// The policy every endpoint of the API must admit, checked when the
    /// endpoint is handled.
    ///
    /// `()` admits every endpoint. An API with mandatory endpoint-level
    /// middleware supplies its own policy type implementing
    /// [`Admits`] for the endpoint's [`With`] middleware list.
    type Policy: 'static;
}

impl ApiDef for () {
    type Middleware = ();
    type Policy = ();
}

/// A policy for an endpoint's own middleware, checked when a handler is
/// attached.
///
/// `Own` is the endpoint's own middleware (from [`With`]) as a cons list of
/// [`list::Cons`] cells ending in [`list::Nil`]. Implement `Admits` for an
/// API's [`ApiDef::Policy`] type on the lists it accepts;
/// [`Endpoint::handle`](crate::Endpoint::handle) and
/// [`Endpoint::handle_with`](crate::Endpoint::handle_with) require it, so an
/// endpoint the policy doesn't admit fails to compile. The default `()`
/// implementation admits every endpoint.
///
/// # Examples
///
/// An API whose every endpoint must declare `Audit` as its first own
/// middleware:
///
/// ```
/// use http::Response as HttpResponse;
/// use ruse::{
///     Admits, ApiDef, Body, Endpoint, Errors, GroupDef, Layer, LayerRequest, Middleware, Next, Responses, With, middleware::list::Cons, response, Input,
/// };
///
/// struct Audit;
/// impl Middleware for Audit {
///     type Provides = ();
///     type Requires = ();
///     type Errors = ();
///     type Security = ();
/// }
/// # struct AuditLayer;
/// # impl Layer for AuditLayer {
/// #     type Middleware = Audit;
/// #     async fn call(&self, request: LayerRequest, next: Next<Audit>) -> Result<HttpResponse<Body>, Errors<()>> {
/// #         Ok(next.run(request, ()).await)
/// #     }
/// # }
///
/// struct AuditedApi;
/// impl ApiDef for AuditedApi {
///     type Middleware = ();
///     type Policy = AuditFirst;
/// }
///
/// /// Admits endpoints whose own middleware starts with `Audit`.
/// struct AuditFirst;
/// impl<Rest> Admits<Cons<Audit, Rest>> for AuditFirst {}
///
/// struct Admin;
/// impl GroupDef for Admin {
///     const ID: &'static str = "admin";
///     type Api = AuditedApi;
///     type Middleware = ();
/// }
///
/// const DELETE: Endpoint<Input, response::Ok<String>, (), With<Admin, (Audit,)>> =
///     Endpoint::delete("delete", "/things");
///
/// let _ = DELETE.handle_with((AuditLayer,), |_req| async {
///     Ok(Responses::new("deleted".to_owned()))
/// });
/// ```
///
/// # Compile errors
///
/// An endpoint the policy doesn't admit fails when it's handled, with "the
/// trait bound `AuditFirst: Admits<Nil>` is not satisfied":
///
/// ```compile_fail,E0277
/// # use ruse::{Admits, ApiDef, Endpoint, GroupDef, Middleware, Responses, middleware::list::Cons, response, Input};
/// # struct Audit;
/// # impl Middleware for Audit {
/// #     type Provides = ();
/// #     type Requires = ();
/// #     type Errors = ();
/// #     type Security = ();
/// # }
/// # struct AuditedApi;
/// # impl ApiDef for AuditedApi {
/// #     type Middleware = ();
/// #     type Policy = AuditFirst;
/// # }
/// # struct AuditFirst;
/// # impl<Rest> Admits<Cons<Audit, Rest>> for AuditFirst {}
/// # struct Admin;
/// # impl GroupDef for Admin {
/// #     const ID: &'static str = "admin";
/// #     type Api = AuditedApi;
/// #     type Middleware = ();
/// # }
/// // No `With<Admin, (Audit,)>`: the policy rejects it.
/// const DELETE: Endpoint<Input, response::Ok<String>, (), Admin> =
///     Endpoint::delete("delete", "/things");
///
/// let _ = DELETE.handle(|_req| async { Ok(Responses::new(String::new())) });
/// ```
pub trait Admits<Own> {}

impl<Own> Admits<Own> for () {}

/// A group of endpoints: its identity, its API and its middleware.
///
/// An endpoint joins a group by naming it in its type,
/// `Endpoint<In, Out, Err, Users>`, so the group's middleware, and its API's,
/// are part of the endpoint's contract. Build the group with
/// [`Group`](crate::Group), which supplies the group's layers and accepts
/// only the group's endpoints, then add it to its [`Api`](crate::Api) with
/// [`Api::group`](crate::Api::group) (or, for `type Api = ()`, to a router
/// with [`Router::group`](crate::Router::group)).
///
/// Associated type defaults aren't stable, so `Api` and `Middleware` are
/// always written out; `()` means none.
///
/// # Examples
///
/// ```
/// use ruse::{Endpoint, Group, GroupDef, Provide, Responses, Router, response, Input};
///
/// #[derive(Clone)]
/// struct Db {
///     users: Vec<String>,
/// }
///
/// struct Users;
/// impl GroupDef for Users {
///     const ID: &'static str = "users";
///     const PREFIX: Option<&'static str> = Some("/users");
///     type Api = ();
///     type Middleware = (Provide<Db>,);
/// }
///
/// // Served at `/users/count`, with the operation id `users.count`.
/// const COUNT: Endpoint<Input, response::Ok<usize>, (), Users> = Endpoint::get("count", "/count");
///
/// let users = Group::<Users>::new()
///     .state(Db { users: vec!["ferris".into()] })
///     .with(COUNT.handle(|req| async move {
///         let db: &Db = req.provided.get();
///         Ok(Responses::new(db.users.len()))
///     }));
/// let router = Router::new().group(users);
/// assert_eq!(router.endpoints()[0].path(), "/users/count");
/// ```
pub trait GroupDef: 'static {
    /// The group's identifier: the `OpenAPI` tag and the operation id
    /// namespace.
    const ID: &'static str;
    /// The prefix of every endpoint path in the group, such as `"/users"`.
    /// `None`, the default, adds none.
    const PREFIX: Option<&'static str> = None;
    /// Whether the group's identifier is left out of its operation ids.
    /// `false` by default, so endpoint `get` in group `users` is
    /// `users.get`.
    const TOP_LEVEL: bool = false;
    /// The API the group belongs to, or `()` for none.
    type Api: ApiDef;
    /// The group's middleware, outermost first, inside the API's. Supply each
    /// layer with [`Group::middleware`](crate::Group::middleware) or, for
    /// [`Provide<T>`](crate::Provide), [`Group::state`](crate::Group::state).
    type Middleware: MiddlewareList;
}

/// An endpoint's group `S` with the endpoint's own middleware `M` inside it.
///
/// `With<Users, (RateLimit,)>` runs `Users`' stack and then `RateLimit`.
/// `With<(), (Signature,)>` gives a groupless endpoint middleware; such an
/// endpoint is added with [`Router::with`](crate::Router::with). The
/// endpoint's own layers are supplied with
/// [`Endpoint::handle_with`](crate::Endpoint::handle_with), not by the
/// group, so different endpoints of one group can configure the same
/// middleware differently.
///
/// # Examples
///
/// ```
/// use http::Response as HttpResponse;
/// use ruse::{
///     Body, Endpoint, Errors, Layer, LayerRequest, Middleware, Next, Responses, Router, With, response, Input,
/// };
///
/// struct NoStore;
/// impl Middleware for NoStore {
///     type Provides = ();
///     type Requires = ();
///     type Errors = ();
///     type Security = ();
/// }
///
/// struct NoStoreLayer;
/// impl Layer for NoStoreLayer {
///     type Middleware = NoStore;
///
///     async fn call(
///         &self,
///         request: LayerRequest,
///         next: Next<NoStore>,
///     ) -> Result<HttpResponse<Body>, Errors<()>> {
///         let mut response = next.run(request, ()).await;
///         response.headers_mut().insert("cache-control", "no-store".parse().unwrap());
///         Ok(response)
///     }
/// }
///
/// const TIME: Endpoint<Input, response::Ok<u64>, (), With<(), (NoStore,)>> =
///     Endpoint::get("time", "/time");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = Router::new().with(TIME.handle_with((NoStoreLayer,), |_req| async {
///     Ok(Responses::new(1_700_000_000))
/// }));
///
/// let client = ruse::test::client(router);
/// let args = ruse::client::Args::new((), (), (), ruse::NoPayload);
/// let (_, parts) = TIME.call_with_raw(&client, args).await.unwrap();
/// assert_eq!(parts.headers["cache-control"], "no-store");
/// # }
/// ```
pub struct With<S, M>(PhantomData<fn() -> (S, M)>);
impl<S, M> std::fmt::Debug for With<S, M> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("With")
    }
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for () {}
    impl<G: super::GroupDef> Sealed for G {}
    impl<S, M> Sealed for super::With<S, M> {}
}

/// What can go in an endpoint's group slot, the `G` of
/// `Endpoint<In, Out, Err, G>`: `()`, a [`GroupDef`] or a [`With`].
///
/// It computes the endpoint's effective middleware: the API's, then the
/// group's, then the endpoint's own, outermost first. Users never implement
/// it; implement [`GroupDef`] instead.
///
/// | Slot                     | [`Middleware`](Self::Middleware)          | [`Own`](Self::Own) |
/// |--------------------------|-------------------------------------------|-------------------|
/// | `()`                     | none                                      | none              |
/// | `Users`                  | `MyApi`'s, then `Users`'                  | none              |
/// | `With<Users, (A, B)>`    | `MyApi`'s, then `Users`', then `A`, `B`     | `A`, `B`          |
/// | `With<(), (A,)>`         | `A`                                       | `A`               |
///
/// # Compile errors
///
/// Any other type in the group slot fails with "`NotAGroup` can't be an
/// endpoint's group". Implement [`GroupDef`] for it:
///
/// ```compile_fail,E0277
/// use ruse::{Endpoint, response, Input};
///
/// struct NotAGroup;
///
/// const PING: Endpoint<Input, response::Ok<()>, (), NotAGroup> = Endpoint::get("ping", "/ping");
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be an endpoint's group",
    label = "expected `()`, a `GroupDef` or `With<Group, (Middleware,)>`"
)]
pub trait Stack: sealed::Sealed + 'static {
    /// The group's path prefix, if it has one.
    const PREFIX: Option<&'static str>;
    /// The group the endpoint belongs to, or `()`.
    type Group: Membership;
    /// The effective middleware, outermost first.
    type Middleware: Middlewares;
    /// The endpoint's own middleware, from [`With`], whose layers are
    /// supplied with [`Endpoint::handle_with`](crate::Endpoint::handle_with).
    type Own: Middlewares;
    /// What handling an endpoint in this stack returns.
    #[doc(hidden)]
    type Handled;
    /// The API policy that admits this stack's own middleware.
    #[doc(hidden)]
    type Policy: 'static;
    /// The values the effective middleware provide, outermost first.
    #[doc(hidden)]
    type Provides: List;
    /// The middleware with security schemes, outermost first.
    #[doc(hidden)]
    type Secured: List;
    /// The endpoint's errors followed by the effective middleware's.
    #[doc(hidden)]
    type WithErrors<Err: ResponseSet>: ResponseSet;

    /// Appends the effective middleware's errors to `errors`.
    #[doc(hidden)]
    fn with_errors<Err: ResponseSet>(errors: Err) -> Self::WithErrors<Err>;

    /// Tags an endpoint with this stack's group.
    #[doc(hidden)]
    fn wrap(endpoint: crate::ErasedEndpoint) -> Self::Handled;

    /// The slots of the effective middleware, outermost first.
    #[doc(hidden)]
    #[allow(private_interfaces)]
    fn slots(out: &mut Vec<Slot>);
}

impl Stack for () {
    const PREFIX: Option<&'static str> = None;
    type Group = ();
    type Middleware = Nil;
    type Own = Nil;
    type Handled = crate::ErasedEndpoint;
    type Policy = ();
    type Provides = Nil;
    type Secured = Nil;
    type WithErrors<Err: ResponseSet> = Err;

    fn with_errors<Err: ResponseSet>(errors: Err) -> Err {
        errors
    }

    fn wrap(endpoint: crate::ErasedEndpoint) -> Self::Handled {
        endpoint
    }

    #[allow(private_interfaces)]
    fn slots(_: &mut Vec<Slot>) {}
}

impl<G> Stack for G
where
    G: GroupDef,
    <<G::Api as ApiDef>::Middleware as TypeList>::List: Concat<<G::Middleware as TypeList>::List>,
    <<<G::Api as ApiDef>::Middleware as TypeList>::List as Concat<
        <G::Middleware as TypeList>::List,
    >>::Output: Middlewares,
{
    const PREFIX: Option<&'static str> = G::PREFIX;
    type Group = G;
    type Middleware = <<<G::Api as ApiDef>::Middleware as TypeList>::List as Concat<
        <G::Middleware as TypeList>::List,
    >>::Output;
    type Own = Nil;
    type Handled = Handled<G>;
    type Policy = <G::Api as ApiDef>::Policy;
    type Provides = <Self::Middleware as Middlewares>::Provides;
    type Secured = <Self::Middleware as Middlewares>::Secured;
    type WithErrors<Err: ResponseSet> = <Self::Middleware as Middlewares>::WithErrors<Err>;

    fn with_errors<Err: ResponseSet>(errors: Err) -> Self::WithErrors<Err> {
        <Self::Middleware as Middlewares>::with_errors(errors)
    }

    fn wrap(endpoint: crate::ErasedEndpoint) -> Self::Handled {
        Handled {
            endpoint,
            _marker: PhantomData,
        }
    }

    #[allow(private_interfaces)]
    fn slots(out: &mut Vec<Slot>) {
        <<G::Api as ApiDef>::Middleware as TypeList>::List::slots(Level::Api, out);
        <G::Middleware as TypeList>::List::slots(Level::Group, out);
    }
}

impl<S, M> Stack for With<S, M>
where
    S: Stack,
    M: MiddlewareList,
    S::Middleware: Concat<M::List>,
    <S::Middleware as Concat<M::List>>::Output: Middlewares,
    S::Own: Concat<M::List>,
    <S::Own as Concat<M::List>>::Output: Middlewares,
{
    const PREFIX: Option<&'static str> = S::PREFIX;
    type Group = S::Group;
    type Middleware = <S::Middleware as Concat<M::List>>::Output;
    type Own = <S::Own as Concat<M::List>>::Output;
    type Handled = S::Handled;
    type Policy = S::Policy;
    type Provides = <Self::Middleware as Middlewares>::Provides;
    type Secured = <Self::Middleware as Middlewares>::Secured;
    type WithErrors<Err: ResponseSet> = <Self::Middleware as Middlewares>::WithErrors<Err>;

    fn with_errors<Err: ResponseSet>(errors: Err) -> Self::WithErrors<Err> {
        <Self::Middleware as Middlewares>::with_errors(errors)
    }

    fn wrap(endpoint: crate::ErasedEndpoint) -> Self::Handled {
        S::wrap(endpoint)
    }

    #[allow(private_interfaces)]
    fn slots(out: &mut Vec<Slot>) {
        S::slots(out);
        M::List::slots(Level::Endpoint, out);
    }
}

/// What an endpoint's group decides about a handled endpoint: where it can
/// be added, and which API policy applies.
///
/// A handled endpoint without a group (slot `()` or `With<(), M>`) is an
/// [`ErasedEndpoint`](crate::ErasedEndpoint) for
/// [`Router::with`](crate::Router::with). One in the group `G` is a
/// [`Handled<G>`], which only [`Group<G>`](crate::Group) accepts, so a
/// grouped endpoint can't skip its group's middleware. Implemented for `()`
/// and every [`GroupDef`]; users never implement it.
pub trait Membership: 'static {
    /// What [`Endpoint::handle`](crate::Endpoint::handle) returns.
    type Handled;
    /// The API policy that admits the endpoint's own middleware.
    type Policy: 'static;

    /// Tags a handled endpoint.
    #[doc(hidden)]
    fn wrap(endpoint: crate::ErasedEndpoint) -> Self::Handled;
}

impl Membership for () {
    type Handled = crate::ErasedEndpoint;
    type Policy = ();

    fn wrap(endpoint: crate::ErasedEndpoint) -> Self::Handled {
        endpoint
    }
}

impl<G: GroupDef> Membership for G {
    type Handled = Handled<G>;
    type Policy = <G::Api as ApiDef>::Policy;

    fn wrap(endpoint: crate::ErasedEndpoint) -> Self::Handled {
        Handled {
            endpoint,
            _marker: PhantomData,
        }
    }
}

/// An endpoint of the group `G` with its handler attached.
///
/// It's what [`Endpoint::handle`](crate::Endpoint::handle) and
/// [`Endpoint::handle_with`](crate::Endpoint::handle_with) return for a
/// grouped endpoint. Add it to a [`Group<G>`](crate::Group) with
/// [`Group::with`](crate::Group::with); nothing else accepts it, so the
/// group's layers always run. Returning `Handled<G>` from a function is a
/// convenient way to define a handler next to its endpoint:
///
/// ```
/// use ruse::{Endpoint, Group, GroupDef, Handled, Responses, Router, response, Input};
///
/// struct Users;
/// impl GroupDef for Users {
///     const ID: &'static str = "users";
///     type Api = ();
///     type Middleware = ();
/// }
///
/// const COUNT: Endpoint<Input, response::Ok<u32>, (), Users> = Endpoint::get("count", "/count");
///
/// fn count() -> Handled<Users> {
///     COUNT.handle(|_req| async { Ok(Responses::new(1)) })
/// }
///
/// let router = Router::new().group(Group::<Users>::new().with(count()));
/// assert_eq!(router.endpoints().len(), 1);
/// ```
///
/// # Compile errors
///
/// Adding it to a router directly fails with "expected `ErasedEndpoint`,
/// found `Handled<Users>`". Add it to its group, then the group to the
/// router or API:
///
/// ```compile_fail,E0308
/// # use ruse::{Endpoint, GroupDef, Responses, Router, response, Input};
/// # struct Users;
/// # impl GroupDef for Users {
/// #     const ID: &'static str = "users";
/// #     type Api = ();
/// #     type Middleware = ();
/// # }
/// # const COUNT: Endpoint<Input, response::Ok<u32>, (), Users> = Endpoint::get("count", "/count");
/// let _ = Router::new().with(COUNT.handle(|_req| async { Ok(Responses::new(1)) }));
/// ```
pub struct Handled<G> {
    endpoint: crate::ErasedEndpoint,
    _marker: PhantomData<fn() -> G>,
}

impl<G> Handled<G> {
    /// The endpoint, untagged.
    pub(crate) fn into_inner(self) -> crate::ErasedEndpoint {
        self.endpoint
    }
}

impl<G> std::fmt::Debug for Handled<G> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Handled").field(&self.endpoint).finish()
    }
}

/// The errors `Err` of an endpoint in the group slot `S`, followed by its
/// middleware's errors, outermost middleware first. For `S = ()` it's `Err`.
///
/// This is the error set handlers return and the client decodes: an
/// endpoint's [`ReplyOf`](crate::ReplyOf) uses it, so a handler may return a
/// middleware's error, and the client reports it as
/// [`ClientError::Declared`](crate::client::ClientError::Declared).
///
/// ```
/// use ruse::{Endpoint, Errors, GroupDef, Middleware, ReplyOf, errors, response, Input};
///
/// struct SessionAuth;
/// impl Middleware for SessionAuth {
///     type Provides = ();
///     type Requires = ();
///     type Errors = response::Of<errors::Unauthorized>;
///     type Security = ();
/// }
///
/// struct Users;
/// impl GroupDef for Users {
///     const ID: &'static str = "users";
///     type Api = ();
///     type Middleware = (SessionAuth,);
/// }
///
/// type GetUserApi = Endpoint<Input, response::Ok<String>, response::Of<errors::NotFound>, Users>;
///
/// // The endpoint's own error and its middleware's.
/// let _: ReplyOf<GetUserApi> = Err(Errors::new(errors::NotFound));
/// let _: ReplyOf<GetUserApi> = Err(Errors::new(errors::Unauthorized));
/// ```
///
/// An error neither declares fails with "`Conflict` is not a declared
/// response or error of this endpoint":
///
/// ```compile_fail,E0277
/// # use ruse::{Endpoint, Errors, GroupDef, Middleware, ReplyOf, errors, response, Input};
/// # struct SessionAuth;
/// # impl Middleware for SessionAuth {
/// #     type Provides = ();
/// #     type Requires = ();
/// #     type Errors = response::Of<errors::Unauthorized>;
/// #     type Security = ();
/// # }
/// # struct Users;
/// # impl GroupDef for Users {
/// #     const ID: &'static str = "users";
/// #     type Api = ();
/// #     type Middleware = (SessionAuth,);
/// # }
/// # type GetUserApi = Endpoint<Input, response::Ok<String>, response::Of<errors::NotFound>, Users>;
/// let _: ReplyOf<GetUserApi> = Err(Errors::new(errors::Conflict));
/// ```
pub type ErrorsWith<S, Err> = <S as Stack>::WithErrors<Err>;

/// The values an endpoint's middleware provide, outermost first, as a cons
/// list: the `P` of the [`Provided<P>`] a handler of the endpoint `E`
/// receives.
pub type ProvidesOf<E> = <<E as EndpointTypes>::Group as Stack>::Provides;

/// The values an endpoint's middleware provide, on
/// [`Request::provided`](crate::Request::provided).
///
/// `P` is a cons list of the provided types, outermost middleware first,
/// taken from the endpoint's type ([`ProvidesOf`]). Values are read by type,
/// never by position, so reordering middleware doesn't change a handler. The
/// index `I` of each method is always inferred: write `get::<T, _>()` or
/// let the expected type pick `T`.
///
/// # Examples
///
/// ```
/// use ruse::{Endpoint, GroupDef, Provide, ReplyOf, RequestOf, Responses, response, Input};
///
/// #[derive(Clone)]
/// struct Config {
///     greeting: String,
/// }
///
/// struct Users;
/// impl GroupDef for Users {
///     const ID: &'static str = "users";
///     type Api = ();
///     type Middleware = (Provide<Config>,);
/// }
///
/// type HelloApi = Endpoint<Input, response::Ok<String>, (), Users>;
///
/// async fn hello(req: RequestOf<HelloApi>) -> ReplyOf<HelloApi> {
///     let config: &Config = req.provided.get();
///     Ok(Responses::new(config.greeting.clone()))
/// }
/// ```
///
/// # Compile errors
///
/// Asking for a type the endpoint's middleware don't provide fails with
/// "`Tenant` is not in the list `Cons<Config, Nil>`". Add a middleware that
/// provides it to the endpoint's stack:
///
/// ```compile_fail,E0277
/// # use ruse::{Endpoint, GroupDef, Provide, RequestOf, response, Input};
/// # #[derive(Clone)]
/// # struct Config;
/// struct Tenant;
/// # struct Users;
/// # impl GroupDef for Users {
/// #     const ID: &'static str = "users";
/// #     type Api = ();
/// #     type Middleware = (Provide<Config>,);
/// # }
/// # type HelloApi = Endpoint<Input, response::Ok<String>, (), Users>;
/// fn read(req: RequestOf<HelloApi>) {
///     let _ = req.provided.get::<Tenant, _>();
/// }
/// ```
pub struct Provided<P>(P);

impl<P> Provided<P> {
    /// Wraps the values the middleware provided.
    pub(crate) const fn new(values: P) -> Self {
        Self(values)
    }

    /// The provided value of type `T`.
    ///
    /// Fails to compile when no middleware in the endpoint's stack provides
    /// a `T`.
    pub fn get<T, I>(&self) -> &T
    where
        P: Has<T, I>,
    {
        self.0.get()
    }

    /// The provided value of type `T`, mutably.
    pub fn get_mut<T, I>(&mut self) -> &mut T
    where
        P: Has<T, I>,
    {
        self.0.get_mut()
    }

    /// Takes the provided value of type `T` by value and returns the rest.
    ///
    /// Use it to move a value, such as a session, out without cloning it.
    /// The rest is a `Provided` without `T`, so a value can't be taken
    /// twice:
    ///
    /// ```
    /// use ruse::{Endpoint, GroupDef, Provide, ReplyOf, RequestOf, Responses, response, Input};
    ///
    /// #[derive(Clone)]
    /// struct Config {
    ///     greeting: String,
    /// }
    /// # struct Users;
    /// # impl GroupDef for Users {
    /// #     const ID: &'static str = "users";
    /// #     type Api = ();
    /// #     type Middleware = (Provide<Config>,);
    /// # }
    /// # type HelloApi = Endpoint<Input, response::Ok<String>, (), Users>;
    ///
    /// async fn hello(req: RequestOf<HelloApi>) -> ReplyOf<HelloApi> {
    ///     let (config, _rest) = req.provided.take::<Config, _>();
    ///     Ok(Responses::new(config.greeting))
    /// }
    /// ```
    pub fn take<T, I>(self) -> (T, Provided<P::Rest>)
    where
        P: Remove<T, I>,
    {
        let (value, rest) = self.0.remove();
        (value, Provided(rest))
    }

    /// Every provided value, as a cons list of
    /// [`list::Cons`] cells, outermost middleware first.
    pub fn into_list(self) -> P {
        self.0
    }
}

impl<P> std::fmt::Debug for Provided<P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Provided").finish_non_exhaustive()
    }
}

/// The security middleware of the group slot `S`, outermost first: the ones
/// a client must [`authenticate`](crate::client::Client::authenticate) for
/// to call an endpoint in it.
pub type SecuredOf<S> = <S as Stack>::Secured;

/// A client authenticated for `Self` (a list of security middleware) can
/// call an endpoint whose stack has the security middleware `Required`.
///
/// Each [`Client::authenticate::<M>`](crate::client::Client::authenticate)
/// adds `M` to the client's type; an endpoint's `call` requires every
/// middleware in its [`SecuredOf`] to be there. Extra credentials are fine,
/// and each is only sent to endpoints behind its middleware. `Idx` is
/// inferred. Users never implement it.
///
/// # Compile errors
///
/// Calling an endpoint behind a security middleware the client hasn't
/// authenticated for fails with "the client hasn't authenticated for this
/// endpoint's security middleware", naming what the endpoint needs and what
/// the client has:
///
/// ```compile_fail,E0277
/// use ruse::{
///     Endpoint, GroupDef, Middleware, Router, errors, response, security::{Bearer, Name}, Input,
/// };
///
/// struct Token;
/// impl Name for Token {
///     const NAME: &'static str = "token";
/// }
///
/// struct SessionAuth;
/// impl Middleware for SessionAuth {
///     type Provides = ();
///     type Requires = ();
///     type Errors = response::Of<errors::Unauthorized>;
///     type Security = (Bearer<Token>,);
/// }
///
/// struct Users;
/// impl GroupDef for Users {
///     const ID: &'static str = "users";
///     type Api = ();
///     type Middleware = (SessionAuth,);
/// }
///
/// const ME: Endpoint<Input, response::Ok<()>, (), Users> = Endpoint::get("me", "/me");
///
/// async fn call() {
///     let client = ruse::test::client(Router::new());
///     // Fix: `.authenticate::<SessionAuth>(Redacted::new(token))` first.
///     let _ = ME.call(&client, ruse::client::Args::default()).await;
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "the client hasn't authenticated for this endpoint's security middleware",
    label = "missing credentials",
    note = "the endpoint needs `{Required}`; the client has `{Self}`",
    note = "call `.authenticate::<Middleware>(credential)` on the client for each one"
)]
pub trait Authenticated<Required, Idx> {}

#[diagnostic::do_not_recommend]
impl<A, Required, Idx> Authenticated<Required, Idx> for A where A: Subset<Required, Idx> {}

/// Every middleware in the list has a layer: the list is empty.
///
/// [`Group`](crate::Group) and [`Api`](crate::Api) track the middleware
/// still missing a layer in their type; each `.middleware(layer)` or
/// `.state(value)` removes one. Only a complete group or API can be added
/// to a router or API. Users never implement it.
///
/// # Compile errors
///
/// A group missing a layer fails with "the middleware `Cons<SessionAuth,
/// Nil>` still need layers". Supply one with
/// [`Group::middleware`](crate::Group::middleware):
///
/// ```compile_fail,E0277
/// # use ruse::{Endpoint, Group, GroupDef, Middleware, Responses, Router, response, Input};
/// struct SessionAuth;
/// impl Middleware for SessionAuth {
///     type Provides = ();
///     type Requires = ();
///     type Errors = ();
///     type Security = ();
/// }
///
/// struct Users;
/// impl GroupDef for Users {
///     const ID: &'static str = "users";
///     type Api = ();
///     type Middleware = (SessionAuth,);
/// }
///
/// const PING: Endpoint<Input, response::Ok<()>, (), Users> = Endpoint::get("ping", "/ping");
///
/// let users = Group::<Users>::new().with(PING.handle(|_req| async { Ok(Responses::new(())) }));
/// let _ = Router::new().group(users);
/// ```
#[diagnostic::on_unimplemented(
    message = "the middleware `{Self}` still need layers",
    label = "not every middleware has a layer",
    note = "supply a layer for each one with `.middleware(layer)` on the group or API that declares it"
)]
pub trait Complete {}

impl Complete for Nil {}

/// The endpoint has no middleware of its own, so
/// [`Endpoint::handle`](crate::Endpoint::handle) needs no layers.
///
/// Users never implement it.
///
/// # Compile errors
///
/// `handle` on an endpoint with [`With`] middleware fails with "this
/// endpoint has middleware of its own: `Cons<RateLimit, Nil>`". Use
/// [`Endpoint::handle_with`](crate::Endpoint::handle_with) with a layer for
/// each one:
///
/// ```compile_fail,E0277
/// # use ruse::{Endpoint, Middleware, Responses, With, response, Input};
/// struct RateLimit;
/// impl Middleware for RateLimit {
///     type Provides = ();
///     type Requires = ();
///     type Errors = ();
///     type Security = ();
/// }
///
/// const LIMITED: Endpoint<Input, response::Ok<()>, (), With<(), (RateLimit,)>> =
///     Endpoint::get("limited", "/limited");
///
/// let _ = LIMITED.handle(|_req| async { Ok(Responses::new(())) });
/// ```
#[diagnostic::on_unimplemented(
    message = "this endpoint has middleware of its own: `{Self}`",
    label = "needs layers",
    note = "use `handle_with((layer, ..), handler)` to supply a layer for each one"
)]
pub trait NoOwnMiddleware {}

impl NoOwnMiddleware for Nil {}

/// The middleware list is well formed.
///
/// `Outer` is what middleware outside the list provide. Every middleware's
/// `Requires` must be in `Outer` plus what earlier middleware in the list
/// provide, and no type may be provided twice. `Idx` is inferred; a
/// duplicate makes it ambiguous, so the error is "type annotations needed".
///
/// [`Endpoint::handle`](crate::Endpoint::handle) and
/// [`Endpoint::handle_with`](crate::Endpoint::handle_with) require the
/// endpoint's effective stack to be well formed, so the errors appear where a
/// handler is attached. See [`Middleware`]'s compile errors for both cases.
/// Users never implement it.
pub trait Chain<Outer, Idx> {}

impl<Outer: List, Idx> Chain<Outer, Idx> for Nil where Outer: AllUnique<Idx> {}

impl<Outer, M, T, I, Is> Chain<Outer, Cons<I, Is>> for Cons<M, T>
where
    Outer: List + Subset<<M::Requires as TypeList>::List, I>,
    M: Middleware,
    Outer: Concat<<M::Provides as TypeList>::List>,
    T: Chain<<Outer as Concat<<M::Provides as TypeList>::List>>::Output, Is>,
{
}

/// Diagnostic uniqueness via head removal ambiguity.
/// The provided types of a middleware stack each occur once, found by removing
/// each head from the list: a duplicate leaves two removal indices and is
/// ambiguous.
#[doc(hidden)]
pub trait UniqueProviders<Idx> {}
impl UniqueProviders<Nil> for Nil {}
impl<H, T, I, Is> UniqueProviders<Cons<I, Is>> for Cons<H, T>
where
    Cons<H, T>: Remove<H, I>,
    T: UniqueProviders<Is>,
{
}

/// Checks a middleware stack's requirements in order and that its provided
/// types are unique.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "the endpoint's middleware stack is not well formed",
    label = "not well formed",
    note = "each middleware's Requires must be provided outside it and no value may be provided twice"
)]
pub trait ValidStack<Outer, Idx> {}
impl<Outer: List, Idx> ValidStack<Outer, Idx> for Nil where Outer: UniqueProviders<Idx> {}
impl<Outer, M, T, I, Is> ValidStack<Outer, Cons<I, Is>> for Cons<M, T>
where
    Outer: List + Subset<<M::Requires as TypeList>::List, I>,
    M: Middleware,
    Outer: Concat<<M::Provides as TypeList>::List>,
    T: ValidStack<<Outer as Concat<<M::Provides as TypeList>::List>>::Output, Is>,
{
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Session;
    struct Tenant;
    struct RequestId;

    struct Auth;
    impl Middleware for Auth {
        type Provides = (Session,);
        type Requires = ();
        type Errors = ();
        type Security = ();
    }

    struct TenantFromSession;
    impl Middleware for TenantFromSession {
        type Provides = (Tenant,);
        type Requires = (Session,);
        type Errors = ();
        type Security = ();
    }

    struct Ids;
    impl Middleware for Ids {
        type Provides = (RequestId,);
        type Requires = ();
        type Errors = ();
        type Security = ();
    }

    struct MyApi;
    impl ApiDef for MyApi {
        type Middleware = (Ids,);
        type Policy = ();
    }

    struct Users;
    impl GroupDef for Users {
        const ID: &'static str = "users";
        type Api = MyApi;
        type Middleware = (Auth,);
    }

    fn same<A, B>()
    where
        A: crate::endpoint::Specifies<B>,
    {
    }

    fn chain<S: Stack, Idx>()
    where
        S::Middleware: Chain<Nil, Idx>,
    {
    }

    #[test]
    fn computes_the_effective_stack() {
        same::<<() as Stack>::Middleware, Nil>();
        same::<<Users as Stack>::Middleware, Cons<Ids, Cons<Auth, Nil>>>();
        same::<
            <With<Users, (TenantFromSession,)> as Stack>::Middleware,
            Cons<Ids, Cons<Auth, Cons<TenantFromSession, Nil>>>,
        >();
        same::<<With<(), (Auth,)> as Stack>::Group, ()>();
        same::<<With<Users, (Auth,)> as Stack>::Group, Users>();
    }

    #[test]
    fn collects_provided_values() {
        same::<
            <<With<Users, (TenantFromSession,)> as Stack>::Middleware as Middlewares>::Provides,
            Cons<RequestId, Cons<Session, Cons<Tenant, Nil>>>,
        >();
    }

    #[test]
    fn reads_provided_values_by_type() {
        let mut provided: Provided<ProvidesOf<crate::Endpoint<crate::Input, (), (), Users>>> =
            Provided::new(Cons(RequestId, Cons(Session, Nil)));
        let _: &Session = provided.get();
        let _: &mut RequestId = provided.get_mut();
        let (_, rest): (Session, Provided<Cons<RequestId, Nil>>) = provided.take();
        let Cons(RequestId, Nil) = rest.into_list();
    }

    #[test]
    fn checks_requirements_against_outer_middleware() {
        chain::<(), _>();
        chain::<Users, _>();
        chain::<With<Users, (TenantFromSession,)>, _>();
    }
}
