//! The table that maps an endpoint const to the path a router serves it at.

use std::collections::{HashMap, hash_map::Entry};

use crate::{method::Method, router::Router};

/// The full routes of a [`Router`], keyed by each endpoint's identifier.
///
/// An [`Endpoint`](crate::Endpoint) const knows its own path, but a group's
/// [`PREFIX`](crate::GroupDef::PREFIX) or
/// [`Router::nest`](crate::Router::nest) can prefix it. Build the routes
/// from the router the server serves, and pass them to
/// [`Client::routes`](crate::client::Client::routes). The client looks each
/// endpoint up by its method, identifier and own path, and sends the request
/// to the full path the router serves it at.
///
/// The table only holds paths, so it's cheap to build once and share: build
/// it from the same function that builds the server's router, or in a
/// crate both the server and client depend on.
/// [`test::client`](crate::test::client) sets it for you.
///
/// An endpoint mounted more than once has no single path, so calls to it
/// fail with [`ClientError::Route`](crate::client::ClientError::Route). So
/// does an endpoint the table doesn't have.
///
/// # Examples
///
/// ```
/// use ruse::{
///     Endpoint, Responses, Router,
///     client::{Args, Client, ClientError, Routes},
///     response,
///     test::RouterTransport,
/// };
///
/// const HEALTH: Endpoint<(), response::Ok<String>> = Endpoint::get("health", "/health");
///
/// fn app() -> Router {
///     let v1 = Router::new()
///         .with(HEALTH.handle(|_req| async { Ok(Responses::new("ok".to_owned())) }));
///     // Served at `GET /v1/health`.
///     Router::new().nest("/v1", v1)
/// }
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let none = || Args::new((), (), (), ruse::NoPayload);
///
/// // Without routes the client requests `/health`, which the server doesn't serve.
/// let client = Client::new(RouterTransport::new(app()));
/// let error = HEALTH.call(&client, none()).await.unwrap_err();
/// assert!(matches!(error, ClientError::Unexpected { status, .. } if status == 404));
///
/// // With routes it requests `/v1/health`.
/// let client = client.routes(Routes::of(&app()));
/// let health = HEALTH.call(&client, none()).await.unwrap();
/// assert_eq!(health.take::<String, _>().unwrap(), "ok");
/// # }
/// ```
#[derive(Clone, Debug, Default)]
pub struct Routes {
    entries: HashMap<RouteKey, Route>,
}

/// An endpoint's identity before a router adds a prefix.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct RouteKey {
    method: Method,
    id: String,
    path: String,
}

#[derive(Clone, Debug)]
enum Route {
    Unique(String),
    Ambiguous,
}

impl Routes {
    /// Builds the route table of `router`.
    ///
    /// Every endpoint is keyed by its method, identifier and
    /// [`endpoint_path`](crate::ErasedEndpoint::endpoint_path), which is the
    /// path written on the endpoint const. The value is the full path the
    /// router serves it at, including group and `nest` prefixes.
    ///
    /// The router isn't validated here; serve or
    /// [`validate`](crate::Router::validate) it separately.
    pub fn of(router: &Router) -> Self {
        let mut entries = HashMap::new();
        for endpoint in router.endpoints() {
            let key = RouteKey {
                method: endpoint.method(),
                id: endpoint.id().to_owned(),
                path: endpoint.endpoint_path().to_owned(),
            };
            match entries.entry(key) {
                Entry::Vacant(entry) => {
                    entry.insert(Route::Unique(endpoint.path().to_owned()));
                }
                Entry::Occupied(mut entry) => {
                    entry.insert(Route::Ambiguous);
                }
            }
        }
        Self { entries }
    }

    /// Resolves the full path of an endpoint.
    ///
    /// `None` means the endpoint isn't in the table; an error means it is
    /// mounted more than once.
    pub(crate) fn resolve(
        &self,
        method: Method,
        id: &str,
        path: &str,
    ) -> Result<Option<&str>, String> {
        let key = RouteKey {
            method,
            id: id.to_owned(),
            path: path.to_owned(),
        };
        match self.entries.get(&key) {
            Some(Route::Unique(path)) => Ok(Some(path)),
            Some(Route::Ambiguous) => Err(format!(
                "the endpoint `{id}` is mounted more than once, so its path is ambiguous"
            )),
            None => Ok(None),
        }
    }
}
