//! Grouping endpoints under a shared identifier, prefix, middleware and
//! defaults.

use std::{marker::PhantomData, sync::Arc};

use serde::Serialize;

use crate::{
    Annotation, Annotations, DecodeError, DecodeErrorResponse, HttpStatus,
    handler::ErasedEndpoint,
    middleware::{
        Complete, GroupDef, Handled, Layer, Level, Supplied,
        list::{Nil, Remove, TypeList},
    },
    state::{self, StateEntry},
};

/// The endpoints of the group `G`, with the layers for its middleware.
///
/// The group's identity and middleware are its type's: [`GroupDef::ID`]
/// becomes the `OpenAPI` tag and the operation id namespace
/// (`"{group}.{id}"`, unless [`GroupDef::TOP_LEVEL`]), and
/// [`GroupDef::PREFIX`] is already part of every member endpoint's path.
/// An endpoint joins by naming `G` in its type, and only those endpoints can
/// be added with [`with`](Group::with).
///
/// `Missing` lists the group's middleware that has no layer yet. Each
/// [`middleware`](Group::middleware) call supplies one and removes it, and
/// only a group with nothing missing, `Group<G>`, can be added to a
/// [`Router`](crate::Router) or an [`Api`](crate::Api). A missing, extra or
/// repeated layer fails to compile.
///
/// ```ignore
/// let users = Group::<Users>::new()
///     .middleware(SessionAuthLayer::new(store))
///     .annotate(OpenAPI::Description("User management"))
///     .with(GET_USER.handle(get_user));
///
/// let router = Router::new().group(users);
/// ```
///
/// Settings and layers apply to every endpoint added with
/// [`with`](Group::with), whatever the order of the builder calls: the group
/// is resolved when it's added.
pub struct Group<G, Missing = Nil> {
    annotations: Annotations,
    defaults: Annotations,
    decode_error: Option<DecodeErrorResponse>,
    uninterruptible: bool,
    states: Vec<StateEntry>,
    layers: Vec<Supplied>,
    endpoints: Vec<ErasedEndpoint>,
    _marker: PhantomData<fn() -> (G, Missing)>,
}

impl<G: GroupDef> Group<G> {
    /// Creates an empty group with no layers supplied yet.
    #[allow(clippy::new_ret_no_self)]
    pub fn new() -> Group<G, <G::Middleware as TypeList>::List> {
        Group {
            annotations: Annotations::EMPTY,
            defaults: Annotations::EMPTY,
            decode_error: None,
            uninterruptible: false,
            states: Vec::new(),
            layers: Vec::new(),
            endpoints: Vec::new(),
            _marker: PhantomData,
        }
    }
}

impl<G: GroupDef, Missing> Group<G, Missing> {
    /// Supplies the layer for one of the group's middleware.
    ///
    /// `L` implements a middleware the group declares and hasn't been
    /// given a layer yet; anything else fails to compile.
    #[must_use]
    pub fn middleware<L, I>(mut self, layer: L) -> Group<G, Missing::Rest>
    where
        L: Layer,
        Missing: Remove<L::Middleware, I>,
    {
        self.layers.push(Supplied::new(layer));
        Group {
            annotations: self.annotations,
            defaults: self.defaults,
            decode_error: self.decode_error,
            uninterruptible: self.uninterruptible,
            states: self.states,
            layers: self.layers,
            endpoints: self.endpoints,
            _marker: PhantomData,
        }
    }

    /// Adds an endpoint of this group.
    #[must_use]
    pub fn with(mut self, endpoint: Handled<G>) -> Self {
        self.endpoints.push(endpoint.into_inner());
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
}

impl<G: GroupDef, Missing: Complete> Group<G, Missing> {
    /// Splits the group into its resolved metadata and its endpoints, with
    /// the group's layers supplied to each one.
    pub(crate) fn into_parts(self) -> (GroupInfo, Vec<ErasedEndpoint>) {
        let Self {
            annotations,
            defaults,
            decode_error,
            uninterruptible,
            states,
            layers,
            mut endpoints,
            _marker,
        } = self;
        for endpoint in &mut endpoints {
            endpoint.supply(Level::Group, &layers);
        }
        (
            GroupInfo {
                id: G::ID,
                top_level: G::TOP_LEVEL,
                annotations,
                defaults,
                decode_error,
                uninterruptible,
                states,
            },
            endpoints,
        )
    }
}

impl<G, Missing> std::fmt::Debug for Group<G, Missing> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Group")
            .field("group", &std::any::type_name::<G>())
            .field("annotations", &self.annotations)
            .field("defaults", &self.defaults)
            .field("decode_error", &self.decode_error)
            .field("uninterruptible", &self.uninterruptible)
            .field("states", &self.states)
            .field("endpoints", &self.endpoints)
            .finish_non_exhaustive()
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
