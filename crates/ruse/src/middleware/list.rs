//! Type-level lists for middleware.
//!
//! Middleware declarations use flat tuples, `(Session, Tenant)`, because
//! they're what users write. Internally every list is a cons list of
//! [`Cons`] cells ending in [`Nil`]: concatenation, lookup and removal are
//! then a handful of recursive impls instead of one per tuple length, and the
//! cells hold values, so a list of provided types is also the
//! storage for the values in it.
//!
//! Lookups take an index type, [`Here`] or [`There<I>`], that is always
//! inferred. The index is what makes a type that appears twice an error:
//! with two matching positions, rustc can't pick one and reports "type
//! annotations needed". See [`AllUnique`].
//!
//! These types appear in compile errors about middleware, such as
//! "`Tenant` is not in the list `Cons<Session, Nil>`", and in the
//! [`Provided`](crate::Provided) values a handler receives. Application code
//! rarely names them, except to match an endpoint's own middleware in an
//! [`Admits`](crate::Admits) policy.
//!
//! ```
//! use ruse::middleware::list::{Cons, Has, Nil, Remove, TypeList};
//!
//! let list = (1_u8, "two").into_list();
//! assert_eq!(list, Cons(1, Cons("two", Nil)));
//!
//! // Lookups are by type; the index is inferred.
//! let two: &&str = Has::<&str, _>::get(&list);
//! assert_eq!(*two, "two");
//!
//! let (one, rest) = Remove::<u8, _>::remove(list);
//! assert_eq!((one, rest), (1, Cons("two", Nil)));
//! ```

use std::{fmt, marker::PhantomData};

/// The empty list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Nil;

/// A list whose first element is `Head` and whose remaining elements are
/// `Tail`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Cons<Head, Tail>(
    /// The first element.
    pub Head,
    /// The rest of the list.
    pub Tail,
);

/// The index of a list's first element.
#[derive(Debug)]
pub struct Here(());

/// The index of the element at `I` in a list's tail.
pub struct There<I>(PhantomData<fn() -> I>);

impl<I> fmt::Debug for There<I> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("There")
    }
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for super::Nil {}
    impl<H, T: Sealed> Sealed for super::Cons<H, T> {}
}

/// A cons list: [`Nil`] or a [`Cons`] cell. Users never implement it.
///
/// ```
/// use ruse::middleware::list::{List, TypeList};
///
/// assert_eq!(<<(u8, bool) as TypeList>::List as List>::LEN, 2);
/// ```
pub trait List: sealed::Sealed + 'static {
    /// The number of elements.
    const LEN: usize;
}

impl List for Nil {
    const LEN: usize = 0;
}

impl<H: 'static, T: List> List for Cons<H, T> {
    const LEN: usize = T::LEN + 1;
}

/// A flat tuple of types, as written in a middleware declaration.
///
/// Implemented for `()` and tuples of up to eight elements, and for cons
/// lists themselves. [`List`](Self::List) is the same elements as a cons
/// list, and [`into_list`](Self::into_list) converts a value.
///
/// # Compile errors
///
/// A tuple of more than eight types fails with "`…` is not a list of
/// types". Group related values into one struct.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a list of types",
    label = "expected a tuple such as `()`, `(Session,)` or `(Session, Tenant)`",
    note = "lists are tuples of at most eight types"
)]
pub trait TypeList: 'static {
    /// The elements as a cons list.
    type List: List;

    /// Converts a value of the tuple into the cons list.
    fn into_list(self) -> Self::List;
}

impl<L: List> TypeList for L {
    type List = L;

    fn into_list(self) -> Self::List {
        self
    }
}

macro_rules! type_list {
    () => {
        impl TypeList for () {
            type List = Nil;

            fn into_list(self) -> Self::List {
                Nil
            }
        }
    };
    ($($name:ident),+) => {
        impl<$($name: 'static),+> TypeList for ($($name,)+) {
            type List = type_list!(@cons $($name),+);

            #[allow(non_snake_case)]
            fn into_list(self) -> Self::List {
                let ($($name,)+) = self;
                type_list!(@value $($name),+)
            }
        }
    };
    (@cons) => { Nil };
    (@cons $head:ident $(, $rest:ident)*) => { Cons<$head, type_list!(@cons $($rest),*)> };
    (@value) => { Nil };
    (@value $head:ident $(, $rest:ident)*) => { Cons($head, type_list!(@value $($rest),*)) };
}

type_list!();
type_list!(A0);
type_list!(A0, A1);
type_list!(A0, A1, A2);
type_list!(A0, A1, A2, A3);
type_list!(A0, A1, A2, A3, A4);
type_list!(A0, A1, A2, A3, A4, A5);
type_list!(A0, A1, A2, A3, A4, A5, A6);
type_list!(A0, A1, A2, A3, A4, A5, A6, A7);

/// Appends the list `R` to `Self`.
///
/// ```
/// use ruse::middleware::list::{Concat, Cons, Nil, TypeList};
///
/// let list = (1_u8,).into_list().concat(("two",).into_list());
/// assert_eq!(list, Cons(1, Cons("two", Nil)));
/// ```
pub trait Concat<R: List>: List {
    /// `Self`'s elements followed by `R`'s.
    type Output: List;

    /// Appends `rest` to `self`.
    fn concat(self, rest: R) -> Self::Output;
}

impl<R: List> Concat<R> for Nil {
    type Output = R;

    fn concat(self, rest: R) -> R {
        rest
    }
}

impl<H: 'static, T: Concat<R>, R: List> Concat<R> for Cons<H, T> {
    type Output = Cons<H, T::Output>;

    fn concat(self, rest: R) -> Self::Output {
        Cons(self.0, self.1.concat(rest))
    }
}

/// The list contains `T` at index `I`.
///
/// `I` is always inferred. When `T` appears more than once, more than one
/// index matches and rustc reports "type annotations needed". It's the bound
/// behind [`Provided::get`](crate::Provided::get) and
/// [`Next::get`](crate::Next::get), so a missing type is reported as
/// "`T` is not in the list `…`".
#[diagnostic::on_unimplemented(
    message = "`{T}` is not in the list `{Self}`",
    label = "not provided here"
)]
pub trait Has<T, I> {
    /// The element.
    fn get(&self) -> &T;

    /// The element, mutably.
    fn get_mut(&mut self) -> &mut T;
}

#[diagnostic::do_not_recommend]
impl<T, Rest> Has<T, Here> for Cons<T, Rest> {
    fn get(&self) -> &T {
        &self.0
    }

    fn get_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

#[diagnostic::do_not_recommend]
impl<T, H, Rest: Has<T, I>, I> Has<T, There<I>> for Cons<H, Rest> {
    fn get(&self) -> &T {
        self.1.get()
    }

    fn get_mut(&mut self) -> &mut T {
        self.1.get_mut()
    }
}

/// Removes `T`, found at index `I`, from the list.
///
/// `I` is always inferred. It's the bound behind
/// [`Provided::take`](crate::Provided::take), and how
/// [`Group`](crate::Group) and [`Api`](crate::Api) cross off a middleware
/// once its layer is supplied.
#[diagnostic::on_unimplemented(
    message = "`{T}` is not in the list `{Self}`",
    label = "nothing to remove"
)]
pub trait Remove<T, I> {
    /// The list without `T`.
    type Rest;

    /// Splits `T` off the list.
    fn remove(self) -> (T, Self::Rest);
}

#[diagnostic::do_not_recommend]
impl<T, Rest> Remove<T, Here> for Cons<T, Rest> {
    type Rest = Rest;

    fn remove(self) -> (T, Rest) {
        (self.0, self.1)
    }
}

#[diagnostic::do_not_recommend]
impl<T, H, Rest: Remove<T, I>, I> Remove<T, There<I>> for Cons<H, Rest> {
    type Rest = Cons<H, Rest::Rest>;

    fn remove(self) -> (T, Self::Rest) {
        let (value, rest) = self.1.remove();
        (value, Cons(self.0, rest))
    }
}

/// Every element of `Sub` is in `Self`; `Idx` is the list of their indices.
///
/// It checks a middleware's `Requires` against what outer middleware
/// provide, and a client's credentials against an endpoint's security
/// middleware.
pub trait Subset<Sub, Idx> {}

impl<L> Subset<Nil, Nil> for L {}

impl<L, H, T, I, Is> Subset<Cons<H, T>, Cons<I, Is>> for L where L: Has<H, I> + Subset<T, Is> {}

/// `Self` and `Sub` have the same elements, in any order; `Idx` is
/// inferred.
///
/// It removes each element of `Sub` from `Self` and requires nothing to be
/// left, so a missing element, an extra one or one given twice fails.
pub trait Exactly<Sub, Idx> {}

impl Exactly<Nil, Nil> for Nil {}

impl<L, H, T, I, Is> Exactly<Cons<H, T>, Cons<I, Is>> for L
where
    L: Remove<H, I>,
    L::Rest: Exactly<T, Is>,
{
}

/// No element appears twice in the list.
///
/// It holds when every element can be found at exactly one inferred index.
/// A duplicate makes that index ambiguous, so the error is rustc's "type
/// annotations needed" with "multiple `impl`s satisfying `…: Has<T, _>`"
/// naming the duplicated type. Comparing `TypeId`s in a `const` would give a
/// friendlier message, but that isn't stable yet.
pub trait AllUnique<Idx> {}

impl<L, Idx> AllUnique<Idx> for L where L: Subset<L, Idx> {}

#[cfg(test)]
mod tests {
    use super::*;

    struct A;
    struct B;
    struct C;

    fn unique<L: AllUnique<Idx>, Idx>() {}
    fn subset<L: Subset<S, Idx>, S, Idx>() {}

    #[test]
    fn converts_flat_tuples() {
        let list: Cons<u8, Cons<&str, Nil>> = (1_u8, "two").into_list();
        assert_eq!(list, Cons(1, Cons("two", Nil)));
        assert_eq!(<<(A, B, C) as TypeList>::List as List>::LEN, 3);
        let Nil = ().into_list();
    }

    #[test]
    fn gets_by_type() {
        let mut list = (1_u8, "two", 3_u32).into_list();
        assert_eq!(*Has::<&str, _>::get(&list), "two");
        *Has::<u32, _>::get_mut(&mut list) += 1;
        assert_eq!(*Has::<u32, _>::get(&list), 4);
    }

    #[test]
    fn removes_by_type() {
        let list = (1_u8, "two", 3_u32).into_list();
        let (two, rest): (&str, Cons<u8, Cons<u32, Nil>>) = Remove::<&str, _>::remove(list);
        assert_eq!(two, "two");
        assert_eq!(rest, Cons(1, Cons(3, Nil)));
    }

    #[test]
    fn concatenates() {
        let list = (1_u8,).into_list().concat(("two", 3_u32).into_list());
        assert_eq!(list, Cons(1, Cons("two", Cons(3, Nil))));
    }

    #[test]
    fn checks_subsets_and_uniqueness() {
        subset::<<(A, B, C) as TypeList>::List, <(C, A) as TypeList>::List, _>();
        subset::<<(A,) as TypeList>::List, Nil, _>();
        unique::<<(A, B, C) as TypeList>::List, _>();
        unique::<Nil, _>();
    }
}
