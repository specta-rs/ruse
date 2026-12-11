//! Router state shared with handlers.
//!
//! A value is registered with [`Router::state`](crate::Router::state) or
//! [`Group::state`](crate::Group::state) and handed to a
//! [`handle_state`](crate::Endpoint::handle_state) handler as a
//! [`State<T>`]. The core stores it type-erased and hands each request a
//! clone, so a state type must be `Clone + Send + Sync`.

use std::{
    any::{Any, TypeId},
    fmt,
    ops::{Deref, DerefMut},
    sync::Arc,
};

/// A value registered on a router or group, handed to a
/// [`handle_state`](crate::Endpoint::handle_state) handler.
///
/// `State` dereferences to `T`, so a handler reads the value directly:
///
/// ```ignore
/// async fn whoami(state: State<AppState>, _req: Request<()>) -> Reply {
///     Ok(Responses::new(Greeting { name: state.name.clone() }))
/// }
/// ```
///
/// The most specific registration wins: a group's state over a router it was
/// merged or nested into, and that over the router the endpoint was added to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct State<T>(
    /// The registered value.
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

/// The type a stateful handler asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StateKey {
    pub(crate) id: TypeId,
    pub(crate) name: &'static str,
}

impl StateKey {
    /// Captures `T`'s identity and a readable name.
    pub(crate) fn of<T: 'static>() -> Self {
        Self {
            id: TypeId::of::<T>(),
            name: std::any::type_name::<T>(),
        }
    }
}

/// A registered state value, stored by type.
pub(crate) struct StateEntry {
    pub(crate) key: StateKey,
    pub(crate) value: Arc<dyn Any + Send + Sync>,
}

impl StateEntry {
    /// Registers `value` under its type.
    pub(crate) fn new<T: Clone + Send + Sync + 'static>(value: T) -> Self {
        Self {
            key: StateKey::of::<T>(),
            value: Arc::new(value),
        }
    }
}

impl fmt::Debug for StateEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StateEntry")
            .field("type", &self.key.name)
            .finish_non_exhaustive()
    }
}

/// Registers `value` in `entries`, replacing an earlier value of the same
/// type.
pub(crate) fn insert<T: Clone + Send + Sync + 'static>(entries: &mut Vec<StateEntry>, value: T) {
    let key = StateKey::of::<T>();
    entries.retain(|entry| entry.key.id != key.id);
    entries.push(StateEntry::new(value));
}

/// The value registered for `key` in `entries`, if any.
pub(crate) fn find(entries: &[StateEntry], key: StateKey) -> Option<&Arc<dyn Any + Send + Sync>> {
    entries
        .iter()
        .find(|entry| entry.key.id == key.id)
        .map(|entry| &entry.value)
}
