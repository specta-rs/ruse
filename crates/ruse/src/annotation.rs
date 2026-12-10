use std::{any::TypeId, fmt};

/// The maximum number of annotations any one item can carry.
///
/// The fixed capacity is what keeps [`Annotations::push`] usable in a
/// `const fn` and keeps annotations out of the endpoint's type.
pub(crate) const CAPACITY: usize = 16;

#[derive(Clone, Copy, Debug)]
enum Value {
    Str(&'static str),
    Bool(bool),
    Strs(&'static [&'static str]),
}

/// A typed piece of metadata attached to an endpoint, payload or response.
///
/// The key is the [`TypeId`] of a marker type owned by the crate that defines
/// the annotation. Only that crate can construct or read the value, which is
/// what makes annotations extension-safe.
///
/// Annotations are built with the `const fn` constructors and stored in an
/// [`Annotations`] array.
#[derive(Clone, Copy, Debug)]
pub struct Annotation {
    key: TypeId,
    value: Value,
}

impl Annotation {
    /// Creates a string annotation for the marker type `K`.
    pub const fn str<K: 'static>(value: &'static str) -> Self {
        Self {
            key: TypeId::of::<K>(),
            value: Value::Str(value),
        }
    }

    /// Creates a boolean annotation for the marker type `K`.
    pub const fn bool<K: 'static>(value: bool) -> Self {
        Self {
            key: TypeId::of::<K>(),
            value: Value::Bool(value),
        }
    }

    /// Creates a string-list annotation for the marker type `K`.
    pub const fn strs<K: 'static>(value: &'static [&'static str]) -> Self {
        Self {
            key: TypeId::of::<K>(),
            value: Value::Strs(value),
        }
    }

    /// The marker type's [`TypeId`].
    pub const fn key(self) -> TypeId {
        self.key
    }

    /// The value if this is a string annotation.
    pub const fn as_str(self) -> Option<&'static str> {
        match self.value {
            Value::Str(value) => Some(value),
            Value::Bool(_) | Value::Strs(_) => None,
        }
    }

    /// The value if this is a boolean annotation.
    pub const fn as_bool(self) -> Option<bool> {
        match self.value {
            Value::Bool(value) => Some(value),
            Value::Str(_) | Value::Strs(_) => None,
        }
    }

    /// The value if this is a string-list annotation.
    pub const fn as_strs(self) -> Option<&'static [&'static str]> {
        match self.value {
            Value::Strs(value) => Some(value),
            Value::Str(_) | Value::Bool(_) => None,
        }
    }
}

/// A fixed-capacity list of [`Annotation`]s.
///
/// Annotations are looked up by marker type. Pushing beyond the fixed
/// capacity of 16 fails at compile time for `const` endpoints.
#[derive(Clone, Copy)]
pub struct Annotations {
    items: [Option<Annotation>; CAPACITY],
    len: usize,
}

impl Annotations {
    /// No annotations.
    pub const EMPTY: Self = Self {
        items: [None; CAPACITY],
        len: 0,
    };

    /// Returns a new list with `annotation` appended.
    #[must_use]
    pub const fn push(self, annotation: Annotation) -> Self {
        let mut items = self.items;
        items[self.len] = Some(annotation);
        Self {
            items,
            len: self.len + 1,
        }
    }

    /// Reads the annotation for the marker type `K`, if any.
    pub fn get<K: 'static>(&self) -> Option<Annotation> {
        let key = TypeId::of::<K>();
        self.iter()
            .find(|annotation| annotation.key == key)
            .copied()
    }

    /// Iterates over the annotations in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = &Annotation> {
        self.items[..self.len].iter().filter_map(Option::as_ref)
    }

    /// The number of annotations.
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Whether there are no annotations.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl fmt::Debug for Annotations {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}
