//! Typed middleware declarations.
//!
//! A middleware is declared once, as a type, and applies at one of three
//! levels, as in Effect's `HttpApi`:
//!
//! - an API, through [`ApiDef::Middleware`];
//! - a group, through [`GroupDef::Middleware`];
//! - an endpoint, through [`With<G, M>`] in the endpoint's group slot.
//!
//! An endpoint names only its group (`Endpoint<In, Out, Err, Users>`). Its
//! effective middleware, outermost first, is its API's, then its group's,
//! then its own; [`Stack`] computes it. Handlers, the client and `OpenAPI`
//! all read the endpoint's type, so adding a middleware to a group changes
//! every endpoint in it without touching any endpoint.
//!
//! ```ignore
//! pub struct SessionAuth;
//! impl Middleware for SessionAuth {
//!     type Provides = (Session,);
//!     type Requires = ();
//!     type Errors = response::Of<errors::Unauthorized>;
//!     type Security = ();
//! }
//!
//! pub struct MyApi;
//! impl ApiDef for MyApi {
//!     type Middleware = (RequestId,);
//! }
//!
//! pub struct Users;
//! impl GroupDef for Users {
//!     const ID: &'static str = "users";
//!     type Api = MyApi;
//!     type Middleware = (SessionAuth,);
//! }
//!
//! type GetUserApi = Endpoint<Path<UserPath>, response::Ok<User>, (), Users>;
//! type CreateUserApi = Endpoint<Json<NewUser>, response::Created<User>, (), With<Users, (RateLimit,)>>;
//! ```
//!
//! The declarations are inert; implementations are supplied separately.

pub mod list;
mod runtime;

pub use runtime::{
    Context, Layer, LayerRequest, Layers, Next, ProvideValues, Supplied, TakeValues,
};
pub(crate) use runtime::{Level, Rest, Slot, supply};

use std::marker::PhantomData;

use crate::{
    endpoint::EndpointTypes,
    security::SchemeList,
    union::{Merge, ResponseSet},
};

use list::{AllUnique, Concat, Cons, Has, List, Nil, Remove, Subset, TypeList};

/// A middleware declaration.
///
/// It's a type with no behaviour of its own, like an Effect middleware tag.
/// Its associated types are its contract:
///
/// - `Provides` lists the values it hands to everything inside it, including
///   the handler, which reads them from `req.provided`;
/// - `Requires` lists the values it reads from middleware outside it. Each
///   one must be provided by an earlier middleware in the endpoint's stack.
///   External dependencies, such as a database pool, aren't requirements:
///   they're fields of the implementation;
/// - `Errors` are the responses it can fail with. They're added to every
///   endpoint it applies to, so handlers, the client and `OpenAPI` see them;
/// - `Security` lists the security schemes it reads, `()` for none. They're
///   documented in `OpenAPI`, and the Rust client must authenticate for
///   them.
///
/// `Provides` and `Requires` are tuples of up to eight types, such as `()` or
/// `(Session,)`.
pub trait Middleware: 'static {
    /// The values this middleware provides.
    type Provides: TypeList;
    /// The values this middleware reads from middleware outside it.
    type Requires: TypeList;
    /// The responses this middleware can fail with.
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
    /// ```ignore
    /// const ERRORS: Self::Errors =
    ///     Response::new().annotate(OpenAPI::Description("Missing or invalid session"));
    /// ```
    const ERRORS: Self::Errors = <Self::Errors as ResponseSet>::EMPTY;

    /// The OAuth scopes required when this middleware's security scheme is
    /// used, written into the `OpenAPI` security requirement.
    ///
    /// The default has none. Override it on security middleware whose
    /// endpoint requires scopes, for example:
    ///
    /// ```ignore
    /// const SCOPES: &'static [&'static str] = &["deployments:approve"];
    /// ```
    const SCOPES: &'static [&'static str] = &[];
}

/// A cons list of middleware declarations, outermost first.
///
/// [`Provides`](Self::Provides) is every middleware's `Provides`, in order,
/// and [`Errors`](Self::Errors) every middleware's `Errors`. Users never
/// implement it.
pub trait Middlewares: List {
    /// The values the middleware provide, outermost first.
    type Provides: List;
    /// The middleware with security schemes, outermost first: the ones a
    /// client must [`authenticate`](crate::client::Client::authenticate) for.
    type Secured: List;
    /// The responses the middleware can fail with, outermost first.
    type Errors: ResponseSet;
    /// The middleware's error declarations, with their annotations.
    const ERRORS: Self::Errors;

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
    const ERRORS: Self::Errors = ();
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
    type Errors = Merge<M::Errors, T::Errors>;
    const ERRORS: Self::Errors = Merge(M::ERRORS, T::ERRORS);
    type WithErrors<Err: ResponseSet> = Merge<Err, Self::Errors>;

    fn with_errors<Err: ResponseSet>(errors: Err) -> Self::WithErrors<Err> {
        Merge(errors, Self::ERRORS)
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
/// [`GroupDef`] and [`With`].
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a list of middleware",
    label = "expected a tuple of `Middleware` types",
    note = "write `()` for none, or a tuple such as `(SessionAuth,)`, of at most eight"
)]
pub trait MiddlewareList: TypeList<List: Middlewares> {}

impl<T: TypeList<List: Middlewares>> MiddlewareList for T {}

/// An API: the middleware every group in it runs under.
///
/// `()` is the API with no middleware, for groups that don't need one.
pub trait ApiDef: 'static {
    /// The API-wide middleware, outermost first.
    type Middleware: MiddlewareList;
    /// The policy every endpoint of the API must admit, checked when the
    /// endpoint is handled.
    ///
    /// `()` admits every endpoint. An API with mandatory endpoint-level
    /// middleware supplies its own policy type implementing
    /// [`Admits`] for the endpoint's [`With`](crate::With) middleware list.
    type Policy: 'static;
}

impl ApiDef for () {
    type Middleware = ();
    type Policy = ();
}

/// A policy for an endpoint's own middleware, checked when a handler is
/// attached.
///
/// Implement this for an API's [`ApiDef::Policy`] type. The default `()`
/// implementation admits every endpoint.
pub trait Admits<Own> {}

impl<Own> Admits<Own> for () {}

/// A group of endpoints: its identity, its API and its middleware.
///
/// An endpoint joins a group by naming it in its type,
/// `Endpoint<In, Out, Err, Users>`, so the group's middleware is part of the
/// endpoint's contract.
///
/// Associated type defaults aren't stable, so `Api` and `Middleware` are
/// always written out; `()` means none.
pub trait GroupDef: 'static {
    /// The group's identifier: the `OpenAPI` tag and the operation id
    /// namespace.
    const ID: &'static str;
    /// The prefix of every endpoint path in the group.
    const PREFIX: Option<&'static str> = None;
    /// Whether the group's identifier is left out of its operation ids.
    const TOP_LEVEL: bool = false;
    /// The API the group belongs to.
    type Api: ApiDef;
    /// The group's middleware, outermost first, inside the API's.
    type Middleware: MiddlewareList;
}

/// An endpoint's group `S` with the endpoint's own middleware `M` inside it.
///
/// `With<Users, (RateLimit,)>` runs `Users`' stack and then `RateLimit`.
/// `With<(), (Signature,)>` gives a groupless endpoint middleware.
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

/// What can go in an endpoint's group slot: `()`, a [`GroupDef`] or a
/// [`With`].
///
/// It computes the endpoint's effective middleware. Users never implement
/// it; implement [`GroupDef`] instead.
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

    #[allow(private_interfaces)]
    fn slots(out: &mut Vec<Slot>) {
        S::slots(out);
        M::List::slots(Level::Endpoint, out);
    }
}

/// What an endpoint's group decides about a handled endpoint: where it can
/// be added.
///
/// A handled endpoint without a group is an
/// [`ErasedEndpoint`](crate::ErasedEndpoint) for
/// [`Router::with`](crate::Router::with). One in the group `G` is a
/// [`Handled<G>`], which only [`Group<G>`](crate::Group) accepts, so a
/// grouped endpoint can't skip its group's middleware. Users never implement
/// it.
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
/// Add it to a [`Group<G>`](crate::Group) with
/// [`Group::with`](crate::Group::with); nothing else accepts it.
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
/// middleware's errors. For `S = ()` it's `Err`.
pub type ErrorsWith<S, Err> = <<S as Stack>::Middleware as Middlewares>::WithErrors<Err>;

/// The values an endpoint's middleware provide, outermost first.
pub type ProvidesOf<E> =
    <<<E as EndpointTypes>::Group as Stack>::Middleware as Middlewares>::Provides;

/// The values an endpoint's middleware provide, on
/// [`Request::provided`](crate::Request::provided).
///
/// `P` is a cons list of the provided types, outermost middleware first,
/// taken from the endpoint's type. Values are read by type, never by
/// position, so reordering middleware doesn't change a handler:
///
/// ```ignore
/// async fn get_user(req: RequestOf<GetUserApi>) -> ReplyOf<GetUserApi> {
///     let session: &Session = req.provided.get();
///     // ..
/// }
/// ```
///
/// Asking for a type the endpoint's middleware don't provide fails to
/// compile. The index `I` is always inferred.
pub struct Provided<P>(P);

impl<P> Provided<P> {
    /// Wraps the values the middleware provided.
    pub(crate) const fn new(values: P) -> Self {
        Self(values)
    }

    /// The provided value of type `T`.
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

    /// Takes the provided value of type `T` and returns the rest.
    pub fn take<T, I>(self) -> (T, Provided<P::Rest>)
    where
        P: Remove<T, I>,
    {
        let (value, rest) = self.0.remove();
        (value, Provided(rest))
    }

    /// Every provided value, as a cons list.
    pub fn into_list(self) -> P {
        self.0
    }
}

impl<P> std::fmt::Debug for Provided<P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Provided").finish_non_exhaustive()
    }
}

/// The security middleware of the group slot `S`, outermost first.
pub type SecuredOf<S> = <<S as Stack>::Middleware as Middlewares>::Secured;

/// A client authenticated for `Self` (a list of security middleware) can
/// call an endpoint whose stack has the security middleware `Required`.
///
/// `Idx` is inferred. Users never implement it.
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
/// still missing a layer in their type; only a complete one can be used.
#[diagnostic::on_unimplemented(
    message = "the middleware `{Self}` still need layers",
    label = "not every middleware has a layer",
    note = "supply a layer for each one with `.middleware(layer)` on the group or API that declares it"
)]
pub trait Complete {}

impl Complete for Nil {}

/// The endpoint has no middleware of its own, so
/// [`Endpoint::handle`](crate::Endpoint::handle) needs no layers.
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
        let mut provided: Provided<ProvidesOf<crate::Endpoint<(), (), (), Users>>> =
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
