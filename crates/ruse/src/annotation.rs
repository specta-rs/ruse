use std::{
    any::{Any, TypeId},
    fmt,
};

use crate::meta::Schema;

/// The maximum number of annotations any one item can carry.
///
/// The fixed capacity is what keeps [`Annotations::push`] usable in a
/// `const fn` and keeps annotations out of the endpoint's type.
pub(crate) const CAPACITY: usize = 16;

#[derive(Clone, Copy)]
enum Value {
    Str(&'static str),
    Bool(bool),
    Strs(&'static [&'static str]),
    Schemas(&'static [Schema]),
    List(&'static dyn List),
    Other(&'static (dyn Any + Send + Sync)),
    JsonTransform(fn(&mut serde_json::Value)),
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Str(value) => f.debug_tuple("Str").field(value).finish(),
            Self::Bool(value) => f.debug_tuple("Bool").field(value).finish(),
            Self::Strs(value) => f.debug_tuple("Strs").field(value).finish(),
            Self::Schemas(value) => f.debug_tuple("Schemas").field(value).finish(),
            Self::List(_) => f.write_str("List(..)"),
            Self::Other(_) => f.write_str("Other(..)"),
            Self::JsonTransform(_) => f.write_str("JsonTransform(..)"),
        }
    }
}

/// The object-safe view [`Annotation::list`] keeps of a `'static` array.
///
/// A slice is unsized, so it cannot be a `'static` value of its own and
/// cannot be downcast. A list annotation therefore points at the array and
/// reads its elements through this trait, which is implemented for every
/// `[T; N]`.
pub(crate) trait List: Send + Sync {
    /// The number of items.
    fn len(&self) -> usize;

    /// The item at `index`, or `None` when it is out of bounds.
    fn item(&self, index: usize) -> Option<&(dyn Any + Send + Sync)>;
}

impl<T: Any + Send + Sync, const N: usize> List for [T; N] {
    fn len(&self) -> usize {
        N
    }

    fn item(&self, index: usize) -> Option<&(dyn Any + Send + Sync)> {
        <[T]>::get(self, index).map(|item| item as &(dyn Any + Send + Sync))
    }
}

/// A typed piece of metadata attached to an endpoint, payload or response.
///
/// The key is the [`TypeId`] of a marker type owned by the crate that defines
/// the annotation. Only that crate can construct or read the value, which is
/// what makes annotations extension-safe.
///
/// Annotations are built with the `const fn` constructors and stored in an
/// [`Annotations`] array. They're attached with `annotate` on
/// [`Endpoint`](crate::Endpoint::annotate), [`Payload`](crate::Payload),
/// [`Response`](crate::Response), [`Group`](crate::Group::annotate) and
/// [`Router`](crate::Router::annotate), and read back from
/// [`ErasedEndpoint::annotation`](crate::ErasedEndpoint::annotation) and
/// the other getters. Ruse itself never interprets them.
///
/// A crate that defines annotations usually wraps the constructors in its
/// own `const fn`s, as [`ruse-openapi`](https://docs.rs/ruse-openapi)'s
/// `OpenAPI::Summary` does.
///
/// # Examples
///
/// ```
/// use ruse::{Annotation, Annotations};
///
/// /// The marker types are the keys. Keep them private to own the key.
/// struct Owner;
/// struct Internal;
///
/// const OWNER: Annotation = Annotation::str::<Owner>("platform-team");
/// const INTERNAL: Annotation = Annotation::bool::<Internal>(true);
///
/// const ANNOTATIONS: Annotations = Annotations::EMPTY.push(OWNER).push(INTERNAL);
///
/// assert_eq!(ANNOTATIONS.get::<Owner>().and_then(Annotation::as_str), Some("platform-team"));
/// assert_eq!(ANNOTATIONS.get::<Internal>().and_then(Annotation::as_bool), Some(true));
/// // A value of another kind reads as `None`.
/// assert_eq!(ANNOTATIONS.get::<Owner>().and_then(Annotation::as_bool), None);
/// ```
#[derive(Clone, Copy, Debug)]
pub struct Annotation {
    key: TypeId,
    value: Value,
}

impl Annotation {
    /// Creates a string annotation for the marker type `K`.
    ///
    /// Read it back with [`Annotation::as_str`].
    pub const fn str<K: 'static>(value: &'static str) -> Self {
        Self {
            key: TypeId::of::<K>(),
            value: Value::Str(value),
        }
    }

    /// Creates a boolean annotation for the marker type `K`.
    ///
    /// Read it back with [`Annotation::as_bool`].
    pub const fn bool<K: 'static>(value: bool) -> Self {
        Self {
            key: TypeId::of::<K>(),
            value: Value::Bool(value),
        }
    }

    /// Creates a string-list annotation for the marker type `K`.
    ///
    /// Read it back with [`Annotation::as_strs`].
    ///
    /// ```
    /// # use ruse::Annotation;
    /// struct Tags;
    ///
    /// const TAGS: Annotation = Annotation::strs::<Tags>(&["users", "admin"]);
    /// assert_eq!(TAGS.as_strs(), Some(&["users", "admin"][..]));
    /// ```
    pub const fn strs<K: 'static>(value: &'static [&'static str]) -> Self {
        Self {
            key: TypeId::of::<K>(),
            value: Value::Strs(value),
        }
    }

    /// Creates an annotation carrying a structured value for the marker type
    /// `K`.
    ///
    /// The value has to be `'static`, typically a `const` or `static`, or a
    /// struct literal promoted at the call site:
    ///
    /// ```rust
    /// # use ruse::Annotation;
    /// struct License {
    ///     name: &'static str,
    /// }
    ///
    /// struct Marker;
    ///
    /// const LICENSE: License = License { name: "MIT" };
    ///
    /// const ANNOTATION: Annotation = Annotation::value::<Marker, _>(&LICENSE);
    ///
    /// assert_eq!(ANNOTATION.as_value::<License>().map(|license| license.name), Some("MIT"));
    /// ```
    ///
    /// Read it back with [`Annotation::as_value`]. The concrete type is part of
    /// the annotation's contract, so the marker type and the value's type must
    /// agree between the crate that writes the annotation and the crate that
    /// reads it.
    pub const fn value<K: 'static, T: Any + Send + Sync>(value: &'static T) -> Self {
        Self {
            key: TypeId::of::<K>(),
            value: Value::Other(value),
        }
    }

    /// Creates an annotation carrying a fixed-size array of values for the
    /// marker type `K`.
    ///
    /// This is [`Annotation::value`]'s list form. A slice is unsized and
    /// cannot be read back through `Any`, so a list annotation keeps the
    /// array itself and exposes it with [`Annotation::as_list`]. Nothing is
    /// allocated and the constructor stays `const`.
    ///
    /// ```rust
    /// # use ruse::Annotation;
    /// struct Marker;
    ///
    /// const SERVERS: [&str; 2] = ["https://api.example.com", "https://staging.example.com"];
    ///
    /// // A `const`, a `static`, or an inline array promoted at the call site.
    /// const ANNOTATION: Annotation = Annotation::list::<Marker, _, 2>(&SERVERS);
    ///
    /// let servers: Vec<&str> = ANNOTATION.as_list::<&str>().unwrap().copied().collect();
    /// assert_eq!(servers, SERVERS);
    /// ```
    ///
    /// The element type is part of the annotation's contract, exactly like
    /// [`Annotation::value`]: [`Annotation::as_list`] only yields items when
    /// the reader names the same type.
    pub const fn list<K: 'static, T: Any + Send + Sync, const N: usize>(
        value: &'static [T; N],
    ) -> Self {
        Self {
            key: TypeId::of::<K>(),
            value: Value::List(value),
        }
    }

    /// Creates an annotation carrying `specta` schemas for the marker type
    /// `K`.
    ///
    /// This is [`Annotation::value`]'s list form: a slice is unsized, so it
    /// cannot be read back through `Any`. Exporters use it to name types that
    /// no endpoint mentions. Read it back with [`Annotation::as_schemas`].
    pub const fn schemas<K: 'static>(value: &'static [Schema]) -> Self {
        Self {
            key: TypeId::of::<K>(),
            value: Value::Schemas(value),
        }
    }

    /// Creates an annotation carrying a JSON transform for the marker type
    /// `K`.
    ///
    /// Exporters use it for a function that rewrites part of their output.
    /// The function is called with the output owned by the reader, so it can
    /// change it in place. Read it back with
    /// [`Annotation::as_json_transform`].
    ///
    /// ```
    /// # use ruse::Annotation;
    /// struct Transform;
    ///
    /// fn add_vendor_field(value: &mut serde_json::Value) {
    ///     value["x-vendor"] = "acme".into();
    /// }
    ///
    /// const TRANSFORM: Annotation = Annotation::json_transform::<Transform>(add_vendor_field);
    ///
    /// let mut document = serde_json::json!({});
    /// (TRANSFORM.as_json_transform().unwrap())(&mut document);
    /// assert_eq!(document["x-vendor"], "acme");
    /// ```
    pub const fn json_transform<K: 'static>(transform: fn(&mut serde_json::Value)) -> Self {
        Self {
            key: TypeId::of::<K>(),
            value: Value::JsonTransform(transform),
        }
    }

    /// The value if this is a [`Annotation::str`] annotation.
    pub const fn as_str(self) -> Option<&'static str> {
        match self.value {
            Value::Str(value) => Some(value),
            Value::Bool(_)
            | Value::Strs(_)
            | Value::Schemas(_)
            | Value::List(_)
            | Value::Other(_)
            | Value::JsonTransform(_) => None,
        }
    }

    /// The value if this is a [`Annotation::bool`] annotation.
    pub const fn as_bool(self) -> Option<bool> {
        match self.value {
            Value::Bool(value) => Some(value),
            Value::Str(_)
            | Value::Strs(_)
            | Value::Schemas(_)
            | Value::List(_)
            | Value::Other(_)
            | Value::JsonTransform(_) => None,
        }
    }

    /// The value if this is a [`Annotation::strs`] annotation.
    pub const fn as_strs(self) -> Option<&'static [&'static str]> {
        match self.value {
            Value::Strs(value) => Some(value),
            Value::Str(_)
            | Value::Bool(_)
            | Value::Schemas(_)
            | Value::List(_)
            | Value::Other(_)
            | Value::JsonTransform(_) => None,
        }
    }

    /// The value if this is a [`Annotation::schemas`] annotation.
    pub const fn as_schemas(self) -> Option<&'static [Schema]> {
        match self.value {
            Value::Schemas(value) => Some(value),
            Value::Str(_)
            | Value::Bool(_)
            | Value::Strs(_)
            | Value::List(_)
            | Value::Other(_)
            | Value::JsonTransform(_) => None,
        }
    }

    /// The transform if this is a [`Annotation::json_transform`] annotation.
    pub const fn as_json_transform(self) -> Option<fn(&mut serde_json::Value)> {
        match self.value {
            Value::JsonTransform(transform) => Some(transform),
            Value::Str(_)
            | Value::Bool(_)
            | Value::Strs(_)
            | Value::Schemas(_)
            | Value::List(_)
            | Value::Other(_) => None,
        }
    }

    /// The value if this is a [`Annotation::value`] annotation of type `T`.
    ///
    /// `None` for another kind of annotation or another value type.
    pub fn as_value<T: Any>(self) -> Option<&'static T> {
        match self.value {
            Value::Other(value) => value.downcast_ref::<T>(),
            Value::Str(_)
            | Value::Bool(_)
            | Value::Strs(_)
            | Value::Schemas(_)
            | Value::List(_)
            | Value::JsonTransform(_) => None,
        }
    }

    /// The items if this is a [`Annotation::list`] annotation of type `T`.
    ///
    /// The iterator is empty when the list is, and it yields nothing when the
    /// annotation holds another element type.
    pub fn as_list<T: Any + Send + Sync>(self) -> Option<impl Iterator<Item = &'static T>> {
        match self.value {
            Value::List(list) => Some((0..list.len()).filter_map(move |index| {
                list.item(index).and_then(|item| item.downcast_ref::<T>())
            })),
            Value::Str(_)
            | Value::Bool(_)
            | Value::Strs(_)
            | Value::Schemas(_)
            | Value::Other(_)
            | Value::JsonTransform(_) => None,
        }
    }
}

/// A fixed-capacity list of [`Annotation`]s.
///
/// Annotations are looked up by marker type. A single-valued lookup
/// ([`Annotations::get`]) reads the last annotation with that key, so pushing
/// one again replaces it; [`Annotations::get_all`] keeps every value in
/// insertion order. Pushing beyond the fixed capacity of 16 panics, with a
/// message naming the limit: at compile time for a `const` endpoint, and at
/// runtime otherwise.
///
/// The fixed capacity keeps [`push`](Self::push) a `const fn`, which is
/// what lets builders such as [`Endpoint::annotate`](crate::Endpoint::annotate)
/// run in a `const`. Readers usually get a list from a getter such as
/// [`ErasedEndpoint::annotations`](crate::ErasedEndpoint::annotations) or
/// [`Router::annotations`](crate::Router::annotations).
///
/// # Examples
///
/// ```
/// use ruse::{Annotation, Annotations};
///
/// struct Tag;
/// struct Summary;
///
/// const ANNOTATIONS: Annotations = Annotations::EMPTY
///     .push(Annotation::str::<Tag>("users"))
///     .push(Annotation::str::<Summary>("Old"))
///     .push(Annotation::str::<Tag>("admin"))
///     .push(Annotation::str::<Summary>("New"));
///
/// // Single-valued: the last one wins.
/// assert_eq!(ANNOTATIONS.get::<Summary>().and_then(Annotation::as_str), Some("New"));
/// // List-valued: every one, in insertion order.
/// let tags: Vec<_> = ANNOTATIONS.get_all::<Tag>().filter_map(Annotation::as_str).collect();
/// assert_eq!(tags, ["users", "admin"]);
/// assert_eq!(ANNOTATIONS.iter().count(), 4);
/// ```
#[derive(Clone, Copy)]
pub struct Annotations {
    pub(crate) items: [Option<Annotation>; CAPACITY],
    pub(crate) len: usize,
}

impl Annotations {
    /// No annotations. The starting point for [`push`](Self::push).
    pub const EMPTY: Self = Self {
        items: [None; CAPACITY],
        len: 0,
    };

    /// Returns a new list with `annotation` appended.
    ///
    /// # Panics
    ///
    /// Panics if the list already holds 16 annotations,
    /// because there is no room for another one.
    #[must_use]
    pub const fn push(self, annotation: Annotation) -> Self {
        assert!(
            self.len < CAPACITY,
            "an item can carry at most 16 annotations"
        );
        let mut items = self.items;
        items[self.len] = Some(annotation);
        Self {
            items,
            len: self.len + 1,
        }
    }

    /// Reads the annotation for the marker type `K`, if any.
    ///
    /// If a key was pushed several times, this is the last one: like the
    /// builder calls that push them, a later annotation replaces an earlier
    /// one for a single-valued key. Use [`Annotations::get_all`] to read
    /// every value in insertion order, which is what a list-valued consumer
    /// such as an exporter does.
    pub fn get<K: 'static>(&self) -> Option<Annotation> {
        self.get_all::<K>().last()
    }

    /// Iterates over every annotation for the marker type `K`, in insertion
    /// order.
    pub fn get_all<K: 'static>(&self) -> impl Iterator<Item = Annotation> + '_ {
        let key = TypeId::of::<K>();
        self.iter()
            .filter(move |annotation| annotation.key == key)
            .copied()
    }

    /// Iterates over the annotations in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = &Annotation> {
        self.items[..self.len].iter().filter_map(Option::as_ref)
    }
}

impl fmt::Debug for Annotations {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}
