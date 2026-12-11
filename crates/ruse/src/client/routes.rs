//! The table that maps an endpoint const to the path a router serves it at.

use std::collections::{HashMap, hash_map::Entry};

use crate::{method::Method, router::Router};

/// The full routes of a [`Router`], keyed by each endpoint's identifier.
///
/// An [`Endpoint`](crate::Endpoint) const knows its own path, but a group,
/// [`Router::nest`](crate::Router::nest) or
/// [`Router::merge`](crate::Router::merge) can prefix it. Build the routes
/// from the router the server serves, and pass them to
/// [`Client::routes`](crate::client::Client::routes):
///
/// ```ignore
/// let routes = Routes::of(&router);
/// let client = client.routes(routes);
/// ```
///
/// An endpoint mounted more than once has no single path, so calls to it
/// fail with [`ClientError::Route`](crate::client::ClientError::Route).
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
