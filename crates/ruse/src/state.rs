//! State: a value every endpoint in a stack can read.
//!
//! State is a middleware like any other. [`Provide<T>`] declares that a
//! stack provides a `T`, and [`State<T>`] is its layer, holding the value.
//!
//! An endpoint without a group takes state with its own middleware,
//! `With<(), (Provide<T>,)>`, and [`Endpoint::handle_with`](crate::Endpoint::handle_with).
//! An API-wide state goes in [`ApiDef::Middleware`](crate::ApiDef::Middleware)
//! and is supplied with [`Api::state`](crate::Api::state).
//!
//! Because it's declared in the endpoint's type, a handler can only read a
//! state its stack provides, and a group or API that doesn't supply the value
//! fails to compile. Each request gets a clone, so share expensive values
//! with an `Arc`.

use std::{
    fmt,
    future::Future,
    marker::PhantomData,
    ops::{Deref, DerefMut},
};

use http::Response as HttpResponse;

use crate::{
    body::Body,
    middleware::{Layer, LayerRequest, Middleware, Next},
    union::Errors,
};

/// A middleware declaration that provides a `T` and does nothing else.
///
/// List it in an [`ApiDef`](crate::ApiDef), a [`GroupDef`](crate::GroupDef)
/// or a [`With`](crate::With), and supply the value with a [`State<T>`]
/// layer. Handlers read it with `req.provided.get::<T, _>()`, and other
/// middleware can list `T` in their `Requires`. It adds no errors and no
/// security.
///
/// `T` must be `Clone + Send + Sync + 'static`. A stack can provide each
/// type once, so wrap two values of the same type in distinct newtypes.
///
/// An endpoint without a group takes state with its own middleware,
/// `With<(), (Provide<T>,)>`, and
/// [`Endpoint::handle_with`](crate::Endpoint::handle_with). An API-wide state
/// goes in [`ApiDef::Middleware`](crate::ApiDef::Middleware) and is supplied
/// with [`Api::state`](crate::Api::state).
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
///
/// use ruse::{Endpoint, Group, GroupDef, Provide, ReplyOf, RequestOf, Responses, Router, response, Input};
///
/// #[derive(Clone)]
/// struct AppState {
///     name: Arc<str>,
/// }
///
/// struct Users;
/// impl GroupDef for Users {
///     const ID: &'static str = "users";
///     type Api = ();
///     type Middleware = (Provide<AppState>,);
/// }
///
/// type GetNameApi = Endpoint<Input, response::Ok<String>, (), Users>;
/// const GET_NAME: GetNameApi = Endpoint::get("name", "/name");
///
/// async fn get_name(req: RequestOf<GetNameApi>) -> ReplyOf<GetNameApi> {
///     let state: &AppState = req.provided.get();
///     Ok(Responses::new(state.name.to_string()))
/// }
///
/// let users = Group::<Users>::new()
///     .state(AppState { name: "users".into() }) // or `.middleware(State(..))`
///     .with(GET_NAME.handle(get_name));
/// let router = Router::new().group(users);
/// # router.validate().unwrap();
/// ```
pub struct Provide<T>(PhantomData<fn() -> T>);

impl<T> fmt::Debug for Provide<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Provide")
    }
}

impl<T: Clone + Send + Sync + 'static> Middleware for Provide<T> {
    type Provides = (T,);
    type Requires = ();
    type Errors = ();
    type Security = ();
}

/// The layer for [`Provide<T>`]: hands every request a clone of the value.
///
/// Supply it with `.middleware(State(value))`, or with the `state(value)`
/// shorthand on [`Group`](crate::Group) and [`Api`](crate::Api). For an
/// endpoint's own `Provide<T>`, pass it to
/// [`Endpoint::handle_with`](crate::Endpoint::handle_with).
///
/// Every request gets a clone of the value, so share expensive or mutable
/// values through an `Arc`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct State<T>(
    /// The value.
    pub T,
);

impl<T> Deref for State<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> DerefMut for State<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

impl<T: Clone + Send + Sync + 'static> Layer for State<T> {
    type Middleware = Provide<T>;

    fn call(
        &self,
        request: LayerRequest,
        next: Next<Provide<T>>,
    ) -> impl Future<Output = Result<HttpResponse<Body>, Errors<()>>> + Send {
        let run = next.run(request, (self.0.clone(),));
        async move { Ok(run.await) }
    }
}
