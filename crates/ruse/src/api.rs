//! An API: groups that share API-wide middleware.

use std::marker::PhantomData;

use crate::{
    Router,
    group::{Group, GroupInfo},
    handler::ErasedEndpoint,
    middleware::{
        ApiDef, Complete, GroupDef, Layer, Level, Supplied,
        list::{Nil, Remove, TypeList},
    },
    state::{Provide, State},
};

/// The groups of the API `A`, with the layers for its middleware.
///
/// Like Effect's `HttpApi`, an API is a set of groups whose endpoints all run
/// its middleware, outside each group's own. A group joins an API by naming
/// it in [`GroupDef::Api`], and only those groups can be added with
/// [`group`](Api::group).
///
/// `Missing` lists the API's middleware without a layer, exactly like
/// [`Group`]'s: [`middleware`](Api::middleware) supplies one, and only a
/// complete `Api<A>` becomes a [`Router`].
///
/// The result is an ordinary router: annotate it, add layers, merge or nest
/// it as usual. Only a group whose [`GroupDef::Api`] is `()` can be added
/// with [`Router::group`](crate::Router::group); every other group comes
/// through its `Api`, even when the API has no middleware.
///
/// # Examples
///
/// ```
/// use ruse::{
///     Api, ApiDef, Endpoint, Group, GroupDef, NoPayload, Provide, Responses, Router, client::Args, response, Input,
/// };
///
/// #[derive(Clone)]
/// struct Config {
///     region: &'static str,
/// }
///
/// /// Every endpoint of the API can read the `Config`.
/// struct MyApi;
/// impl ApiDef for MyApi {
///     type Middleware = (Provide<Config>,);
///     type Policy = ();
/// }
///
/// struct Status;
/// impl GroupDef for Status {
///     const ID: &'static str = "status";
///     const TOP_LEVEL: bool = true;
///     type Api = MyApi;
///     type Middleware = ();
/// }
///
/// const REGION: Endpoint<Input, response::Ok<String>, (), Status> =
///     Endpoint::get("region", "/region");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let status = Group::<Status>::new().with(REGION.handle(|req| async move {
///     let config: &Config = req.provided.get();
///     Ok(Responses::new(config.region.to_owned()))
/// }));
///
/// let router: Router = Api::<MyApi>::new()
///     .state(Config { region: "eu-west" })
///     .group(status)
///     .into_router();
///
/// let client = ruse::test::client(router);
/// let region = REGION.call(&client, Args::new((), (), (), NoPayload)).await.unwrap();
/// assert_eq!(region.take::<String, _>().unwrap(), "eu-west");
/// # }
/// ```
///
/// # Compile errors
///
/// A group of an API can't be added to a router directly, because that
/// would skip the API's middleware; add it with [`Api::group`]:
///
/// ```compile_fail
/// use ruse::{ApiDef, Group, GroupDef, Provide, Router, Input};
///
/// #[derive(Clone)]
/// struct Config;
///
/// struct MyApi;
/// impl ApiDef for MyApi {
///     type Middleware = (Provide<Config>,);
///     type Policy = ();
/// }
///
/// struct Status;
/// impl GroupDef for Status {
///     const ID: &'static str = "status";
///     type Api = MyApi;
///     type Middleware = ();
/// }
///
/// let router = Router::new().group(Group::<Status>::new());
/// ```
pub struct Api<A, Missing = Nil> {
    layers: Vec<Supplied>,
    groups: Vec<(GroupInfo, Vec<ErasedEndpoint>)>,
    _marker: PhantomData<fn() -> (A, Missing)>,
}

impl<A: ApiDef> Api<A> {
    /// Creates an API with no groups and no layers supplied yet.
    ///
    /// The returned API's `Missing` parameter lists every middleware in
    /// [`ApiDef::Middleware`]; supply each one with
    /// [`middleware`](Api::middleware) or [`state`](Api::state) before
    /// calling [`into_router`](Api::into_router).
    #[allow(clippy::new_ret_no_self)]
    pub fn new() -> Api<A, <A::Middleware as TypeList>::List> {
        Api {
            layers: Vec::new(),
            groups: Vec::new(),
            _marker: PhantomData,
        }
    }
}

impl<A: ApiDef, Missing: Complete> Api<A, Missing> {
    /// The router serving every group, with the API's layers supplied.
    ///
    /// Groups keep the order they were added in. It's only available once
    /// every API middleware has a layer; `Router::from(api)` does the same.
    pub fn into_router(self) -> Router {
        let mut router = Router::new();
        for (info, mut endpoints) in self.groups {
            for endpoint in &mut endpoints {
                endpoint.supply(Level::Api, &self.layers);
            }
            router = router.group_parts(info, endpoints);
        }
        router
    }
}

impl<A: ApiDef, Missing> Api<A, Missing> {
    /// Supplies the layer for one of the API's middleware.
    ///
    /// Works like [`Group::middleware`]: `L` must implement a middleware
    /// the API declares and hasn't been given a layer yet. The API's
    /// middleware run outside every group's.
    #[must_use]
    pub fn middleware<L, I>(mut self, layer: L) -> Api<A, Missing::Rest>
    where
        L: Layer,
        Missing: Remove<L::Middleware, I>,
    {
        self.layers.push(Supplied::new(layer));
        Api {
            layers: self.layers,
            groups: self.groups,
            _marker: PhantomData,
        }
    }

    /// Supplies the value for the API's [`Provide<T>`](crate::Provide)
    /// middleware: shorthand for `.middleware(State(value))`.
    #[must_use]
    pub fn state<T, I>(self, value: T) -> Api<A, Missing::Rest>
    where
        T: Clone + Send + Sync + 'static,
        Missing: Remove<Provide<T>, I>,
    {
        self.middleware(State(value))
    }

    /// Adds a complete group of this API.
    ///
    /// The group's [`GroupDef::Api`] must be `A`, and every one of the
    /// group's own middleware must have its layer. Groups can be added
    /// before or after the API's layers are supplied.
    #[must_use]
    pub fn group<G, GroupMissing>(mut self, group: Group<G, GroupMissing>) -> Self
    where
        G: GroupDef<Api = A>,
        GroupMissing: Complete,
    {
        self.groups.push(group.into_parts());
        self
    }
}

impl<A: ApiDef, Missing: Complete> From<Api<A, Missing>> for Router {
    fn from(api: Api<A, Missing>) -> Self {
        api.into_router()
    }
}

impl<A, Missing> std::fmt::Debug for Api<A, Missing> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Api")
            .field("api", &std::any::type_name::<A>())
            .field("groups", &self.groups)
            .finish_non_exhaustive()
    }
}
