//! Grouping endpoints under a shared identifier, prefix and defaults.

use std::sync::Arc;

use serde::Serialize;

use crate::{
    Annotation, Annotations, DecodeError, DecodeErrorResponse, HttpStatus,
    handler::ErasedEndpoint,
    state::{self, StateEntry},
};

/// A set of endpoints that share an identifier, prefix and defaults.
///
/// A group is the unit `OpenAPI` calls a tag: every grouped operation gets
/// the group's identifier as its first tag, and the group's
/// [`annotate`](Group::annotate) annotations describe the tag itself. A
/// group also namespaces its endpoints' operation ids as
/// `"{group}.{id}"`, unless it's [`top_level`](Group::top_level).
///
/// Settings apply to every endpoint added with [`with`](Group::with),
/// whatever the order of the builder calls: the group is resolved when it's
/// added to a [`Router`](crate::Router) with
/// [`Router::group`](crate::Router::group).
///
/// ```ignore
/// let users = Group::new("users")
///     .prefix("/users")
///     .annotate(OpenAPI::Description("User management"))
///     .annotate_endpoints(OpenAPI::Tags(&["users"]))
///     .with(GET_USER.handle(get_user));
///
/// let router = Router::new().group(users);
/// ```
#[derive(Debug)]
pub struct Group {
    id: &'static str,
    top_level: bool,
    prefix: Option<&'static str>,
    annotations: Annotations,
    defaults: Annotations,
    decode_error: Option<DecodeErrorResponse>,
    uninterruptible: bool,
    states: Vec<StateEntry>,
    endpoints: Vec<ErasedEndpoint>,
}

impl Group {
    /// Creates an empty group with the identifier `id`.
    ///
    /// The identifier becomes the `OpenAPI` tag name and the prefix of each
    /// operation id.
    pub fn new(id: &'static str) -> Self {
        Self {
            id,
            top_level: false,
            prefix: None,
            annotations: Annotations::EMPTY,
            defaults: Annotations::EMPTY,
            decode_error: None,
            uninterruptible: false,
            states: Vec::new(),
            endpoints: Vec::new(),
        }
    }

    /// Adds an endpoint to the group.
    #[must_use]
    pub fn with(mut self, endpoint: ErasedEndpoint) -> Self {
        self.endpoints.push(endpoint);
        self
    }

    /// Prefixes every endpoint in the group's path.
    ///
    /// The prefix must start with `/` and must not end with `/`; an invalid
    /// prefix is reported by [`Router::validate`](crate::Router::validate)
    /// rather than panicking here. A prefix is plainly concatenated with the
    /// endpoint's path, and an endpoint path of `/` becomes the prefix
    /// itself.
    #[must_use]
    pub fn prefix(mut self, prefix: &'static str) -> Self {
        self.prefix = Some(prefix);
        self
    }

    /// Stops the group's identifier prefixing its operation ids.
    ///
    /// A top-level group still becomes an `OpenAPI` tag and still applies its
    /// prefix, defaults and state; only the `"{group}.{id}"` operation id
    /// namespace is dropped.
    #[must_use]
    pub fn top_level(mut self, top_level: bool) -> Self {
        self.top_level = top_level;
        self
    }

    /// Attaches an annotation about the group itself.
    ///
    /// These are the group's own annotations, such as an `OpenAPI` tag
    /// description. They aren't copied onto the group's endpoints; use
    /// [`annotate_endpoints`](Group::annotate_endpoints) for a default that
    /// applies to every endpoint.
    ///
    /// A later annotation with the same key replaces an earlier one for
    /// single-valued keys.
    #[must_use]
    pub fn annotate(mut self, annotation: Annotation) -> Self {
        self.annotations = self.annotations.push(annotation);
        self
    }

    /// Attaches a default annotation to every endpoint in the group.
    ///
    /// A group default is less specific than an endpoint's own annotation:
    /// [`ErasedEndpoint::annotation`](crate::ErasedEndpoint::annotation)
    /// resolves the endpoint's value first and only then the group's. A later
    /// annotation with the same key replaces an earlier one for single-valued
    /// keys.
    #[must_use]
    pub fn annotate_endpoints(mut self, annotation: Annotation) -> Self {
        self.defaults = self.defaults.push(annotation);
        self
    }

    /// Replaces the default `400 DecodeError` response for every endpoint in
    /// the group that doesn't set its own.
    ///
    /// Works like [`Endpoint::on_decode_error`](crate::Endpoint::on_decode_error).
    /// A group default sits between the endpoint and the router: the
    /// endpoint's own replacement wins, then the group's, then a merged or
    /// nested router's, then the router the group was added to.
    ///
    /// Every endpoint in the group must declare the replacement that applies
    /// to it in its `Err`: the group's own, or the endpoint's when it sets
    /// one.
    #[must_use]
    pub fn on_decode_error<T>(mut self) -> Self
    where
        T: From<DecodeError> + Serialize + specta::Type + HttpStatus + Send + 'static,
    {
        self.decode_error = Some(DecodeErrorResponse::new::<T>());
        self
    }

    /// Makes every endpoint in the group run to completion when the client
    /// disconnects.
    ///
    /// Works like [`Endpoint::uninterruptible`](crate::Endpoint::uninterruptible)
    /// and applies to the endpoints added to the group, whatever the builder
    /// order. `false` (the default) leaves each endpoint's own setting as it
    /// is.
    #[must_use]
    pub fn uninterruptible(mut self, uninterruptible: bool) -> Self {
        self.uninterruptible = uninterruptible;
        self
    }

    /// Registers a value for every endpoint in the group.
    ///
    /// Works like [`Router::state`](crate::Router::state); a group's value is
    /// more specific than one registered on a router the group was merged or
    /// nested into. Registering a second value of the same type replaces the
    /// first.
    #[must_use]
    pub fn state<T: Clone + Send + Sync + 'static>(mut self, value: T) -> Self {
        state::insert(&mut self.states, value);
        self
    }

    /// Splits the group into its resolved metadata, its prefix and its
    /// endpoints.
    pub(crate) fn into_parts(self) -> (GroupInfo, Option<&'static str>, Vec<ErasedEndpoint>) {
        let Self {
            id,
            top_level,
            prefix,
            annotations,
            defaults,
            decode_error,
            uninterruptible,
            states,
            endpoints,
        } = self;
        (
            GroupInfo {
                id,
                top_level,
                annotations,
                defaults,
                decode_error,
                uninterruptible,
                states,
            },
            prefix,
            endpoints,
        )
    }
}

/// The group an endpoint belongs to.
///
/// Available from [`ErasedEndpoint::group`](crate::ErasedEndpoint::group),
/// which lets exporters read the group's identifier, whether it's top level,
/// and its own annotations.
#[derive(Debug)]
pub struct GroupInfo {
    id: &'static str,
    top_level: bool,
    annotations: Annotations,
    defaults: Annotations,
    decode_error: Option<DecodeErrorResponse>,
    uninterruptible: bool,
    states: Vec<StateEntry>,
}

impl GroupInfo {
    /// The group's identifier.
    pub fn id(&self) -> &'static str {
        self.id
    }

    /// Whether the group's identifier prefixes its endpoints' operation ids.
    pub fn top_level(&self) -> bool {
        self.top_level
    }

    /// The group's own annotations, attached with [`Group::annotate`].
    pub fn annotations(&self) -> Annotations {
        self.annotations
    }

    /// The defaults attached with [`Group::annotate_endpoints`].
    pub(crate) fn defaults(&self) -> Annotations {
        self.defaults
    }

    /// The group's decode error replacement.
    pub(crate) fn decode_error(&self) -> Option<DecodeErrorResponse> {
        self.decode_error
    }

    /// Whether the group made its endpoints uninterruptible.
    pub(crate) const fn uninterruptible(&self) -> bool {
        self.uninterruptible
    }

    /// The values registered with [`Group::state`].
    pub(crate) fn states(&self) -> &[StateEntry] {
        &self.states
    }
}

/// Shares a resolved group with every endpoint in it.
pub(crate) type SharedGroup = Arc<GroupInfo>;
