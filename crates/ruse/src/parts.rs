//! Input parts: the request's path, query, headers and payload as separate,
//! order-free types.
//!
//! An endpoint's `In` can be a single part or a tuple of parts, so only the
//! parts the endpoint has are written, in any order:
//!
//! ```
//! # use ruse::{Endpoint, Form, Headers, Json, Path, Query, response};
//! # #[derive(serde::Deserialize, specta::Type)] struct UserPath { id: u32 }
//! # #[derive(serde::Deserialize, specta::Type)] struct CommonHeaders { authorization: String }
//! # #[derive(serde::Deserialize, specta::Type)] struct Search { q: String }
//! # #[derive(serde::Deserialize, specta::Type)] struct CreateUser { name: String }
//! # #[derive(serde::Deserialize, specta::Type)] struct Signup { email: String }
//! type GetUser = Endpoint<Path<UserPath>, response::Ok>;
//! type GetUserAuthed = Endpoint<(Path<UserPath>, Headers<CommonHeaders>), response::Ok>;
//! type CreateInSearch = Endpoint<(Query<Search>, Json<CreateUser>), response::Ok>;
//! type SignupForm = Endpoint<Form<Signup>, response::Ok>;
//! type Health = Endpoint<(), response::Ok>; // no input at all
//! ```
//!
//! A payload is any payload type ([`Json<T>`](crate::Json),
//! [`Form<T>`](crate::Form), [`Body`], [`Multipart<T>`](crate::Multipart),
//! [`OneOf`](crate::OneOf), [`Raw<P>`](crate::Raw), ..). A plain `T` isn't a
//! part; write `Json<T>`.
//!
//! Declaring a part twice fails to compile.
//
// How it works: every part maps each of the four slots to `Unset` or
// `Set<T>`, and a tuple merges its parts slot by slot. Each slot's merge
// trait is only implemented when at most one side is `Set`, so a duplicate
// part has no impl. The merged slots are then resolved to the types `Request` exposes,
// with `()` (or `NoPayload`) for an unset slot.

use std::{fmt, marker::PhantomData};

use serde::de::DeserializeOwned;
use specta::Type;

use crate::{
    body::Body,
    encoded::Encoded,
    input::{InputMeta, InputType, NoPayload, PayloadPart},
    meta::Schema,
    payload::PayloadOptions,
};

macro_rules! part {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        pub struct $name<T>(PhantomData<fn() -> T>);

        impl<T> fmt::Debug for $name<T> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(stringify!($name))
            }
        }
    };
}

part! {
    /// The path parameters, decoded into `T`.
    ///
    /// `T`'s fields name the route's `:params`, and
    /// [`Router::validate`](crate::Router::validate) checks that they match.
    /// The handler reads `req.path`. Each segment is percent-decoded and
    /// parsed from its text, so a field can be a number, a `bool` or an enum
    /// of unit variants as well as a `String`.
    ///
    /// A segment that doesn't parse is answered with `400 Bad Request` and a
    /// [`DecodeError`](crate::DecodeError) whose location is `path`.
    ///
    /// It only appears in endpoint types and has no values.
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{Endpoint, Path, Responses, Router, client::Args, response};
    ///
    /// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
    /// struct PostPath {
    ///     user: String,
    ///     post: u64,
    /// }
    ///
    /// const GET_POST: Endpoint<Path<PostPath>, response::Ok<String>> =
    ///     Endpoint::get("getPost", "/users/:user/posts/:post");
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = Router::new().with(GET_POST.handle(|req| async move {
    ///     let PostPath { user, post } = req.path;
    ///     Ok(Responses::new(format!("{user}#{post}")))
    /// }));
    ///
    /// let client = ruse::test::client(router);
    /// let path = PostPath { user: "ferris crab".into(), post: 3 };
    /// let reply = GET_POST.call(&client, Args::new(path, (), (), ruse::NoPayload)).await.unwrap();
    /// assert_eq!(reply.take::<String, _>().unwrap(), "ferris crab#3");
    ///
    /// // A segment that isn't a `u64` is a 400.
    /// let request = http::Request::get("/users/ferris/posts/latest").body(ruse::Body::empty()).unwrap();
    /// assert_eq!(client.transport().router().handle(request).await.status(), 400);
    /// # }
    /// ```
    Path
}

part! {
    /// The query string, decoded into `T`. The handler reads `req.query`.
    ///
    /// `T` is a struct whose fields are scalars, `Option`s or lists of
    /// scalars. Values are percent-decoded (`+` is a space) and parsed from
    /// their text. A repeated key fills a `Vec`, an absent list is empty, and
    /// an absent `Option` is `None`; use `#[serde(default)]` for other
    /// defaults. Nested structs aren't supported.
    ///
    /// A query string that doesn't decode is answered with
    /// `400 Bad Request` and a [`DecodeError`](crate::DecodeError) whose
    /// location is `query`.
    ///
    /// It only appears in endpoint types and has no values.
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{Body, Endpoint, Query, Responses, Router, response};
    ///
    /// #[derive(serde::Deserialize, specta::Type)]
    /// struct Search {
    ///     q: String,
    ///     tag: Vec<String>,
    ///     page: Option<u32>,
    /// }
    ///
    /// const SEARCH: Endpoint<Query<Search>, response::Ok<String>> =
    ///     Endpoint::get("search", "/search");
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = Router::new().with(SEARCH.handle(|req| async move {
    ///     let Search { q, tag, page } = req.query;
    ///     Ok(Responses::new(format!("{q} {tag:?} {}", page.unwrap_or(1))))
    /// }));
    ///
    /// let get = |uri: &'static str| router.handle(http::Request::get(uri).body(Body::empty()).unwrap());
    ///
    /// let response = get("/search?q=red+crab&tag=rust&tag=sea").await;
    /// let body = response.into_body().collect().await.unwrap();
    /// assert_eq!(body, r#""red crab [\"rust\", \"sea\"] 1""#);
    ///
    /// // `q` is required and `page` must be a number.
    /// assert_eq!(get("/search").await.status(), 400);
    /// assert_eq!(get("/search?q=crab&page=two").await.status(), 400);
    /// # }
    /// ```
    Query
}

part! {
    /// Typed request headers, decoded into `T`. The handler reads
    /// `req.headers`.
    ///
    /// `T` is a struct whose field names are the lowercase header names, so
    /// a field for `X-Request-Id` is spelled with
    /// `#[serde(rename = "x-request-id")]` (or `rename_all = "kebab-case"`).
    /// [`Router::validate`](crate::Router::validate) rejects an uppercase
    /// name. Only the declared headers are read, so other headers never fail
    /// the request, even with `#[serde(deny_unknown_fields)]`.
    ///
    /// Values are parsed from their text. A repeated header is joined with
    /// `, `; a list field reads every comma-separated element, and an absent
    /// list is empty. An absent `Option` is `None`.
    ///
    /// A missing required header, a value that doesn't parse or isn't UTF-8
    /// is answered with `400 Bad Request` and a
    /// [`DecodeError`](crate::DecodeError) whose location is `headers`.
    ///
    /// For a header no declaration describes, read
    /// [`Request::raw`](crate::Request::raw) instead; for cookies,
    /// [`Request::cookie`](crate::Request::cookie).
    ///
    /// It only appears in endpoint types and has no values.
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{Endpoint, Headers, Responses, Router, client::Args, response};
    ///
    /// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
    /// #[serde(rename_all = "kebab-case")]
    /// struct TraceHeaders {
    ///     x_request_id: String,
    ///     x_retry: Option<u32>,
    /// }
    ///
    /// const PING: Endpoint<Headers<TraceHeaders>, response::Ok<String>> =
    ///     Endpoint::get("ping", "/ping");
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = Router::new().with(PING.handle(|req| async move {
    ///     let TraceHeaders { x_request_id, x_retry } = req.headers;
    ///     Ok(Responses::new(format!("{x_request_id} retry {}", x_retry.unwrap_or(0))))
    /// }));
    ///
    /// let client = ruse::test::client(router);
    /// let headers = TraceHeaders { x_request_id: "abc".into(), x_retry: Some(2) };
    /// let reply = PING.call(&client, Args::new((), (), headers, ruse::NoPayload)).await.unwrap();
    /// assert_eq!(reply.take::<String, _>().unwrap(), "abc retry 2");
    /// # }
    /// ```
    Headers
}

/// A slot no part has filled.
///
/// One of the two states of an [`InputParts`] slot; see [`Set`].
#[doc(hidden)]
#[derive(Debug)]
pub struct Unset;

/// A slot filled with `T`.
///
/// One of the two states of an [`InputParts`] slot; see [`Unset`].
#[doc(hidden)]
#[derive(Debug)]
pub struct Set<T>(PhantomData<fn() -> T>);

/// Keeps the traits below closed: every impl lives in this crate, so a new
/// part kind (a new slot) can be added without breaking anyone.
pub(crate) mod sealed {
    pub trait Sealed {}
}

use sealed::Sealed;

impl Sealed for Unset {}
impl<T> Sealed for Set<T> {}

/// One or more input parts, as the four slots they fill.
///
/// Implemented by [`Path`], [`Query`], [`Headers`], every payload type, `()`
/// and tuples of up to four parts, which may nest. It is sealed.
///
/// A tuple merges its parts slot by slot with [`MergePath`], [`MergeQuery`],
/// [`MergeHeaders`] and [`MergePayload`], so the order doesn't matter and
/// shared parts can live in an alias:
///
/// ```
/// use ruse::{Endpoint, Headers, Json, Path, response};
/// # #[derive(serde::Deserialize, specta::Type)] struct UserPath { id: u32 }
/// # #[derive(serde::Deserialize, specta::Type)] struct AuthHeaders { authorization: String }
/// # #[derive(serde::Deserialize, specta::Type)] struct UpdateUser { name: String }
///
/// type UserScope = (Path<UserPath>, Headers<AuthHeaders>);
/// type UpdateUserApi = Endpoint<(UserScope, Json<UpdateUser>), response::NoContent>;
/// ```
///
/// # Compile errors
///
/// Declaring a part twice has no merge, and fails to compile with a message
/// naming the part. Merge the fields into one type instead:
///
/// ```compile_fail
/// use ruse::{Endpoint, Path, Responses, response};
/// # #[derive(serde::Deserialize, specta::Type)] struct UserPath { id: u32 }
/// # #[derive(serde::Deserialize, specta::Type)] struct PostPath { post: u32 }
///
/// const GET_POST: Endpoint<(Path<UserPath>, Path<PostPath>), response::Ok> =
///     Endpoint::get("getPost", "/users/:id/posts/:post");
///
/// // error: the endpoint's input declares `Path` twice
/// let _ = GET_POST.handle(|_req| async { Ok(Responses::new(())) });
/// ```
///
/// A plain body type isn't a part on its own inside a tuple; wrap it in
/// [`Json`](crate::Json):
///
/// ```compile_fail
/// use ruse::{Endpoint, Path, Responses, response};
/// # #[derive(serde::Deserialize, specta::Type)] struct UserPath { id: u32 }
/// # #[derive(serde::Deserialize, specta::Type)] struct UpdateUser { name: String }
///
/// // error: `UpdateUser` is not an input part
/// const UPDATE_USER: Endpoint<(Path<UserPath>, UpdateUser), response::NoContent> =
///     Endpoint::put("updateUser", "/users/:id");
/// let _ = UPDATE_USER.handle(|_req| async { Ok(Responses::new(())) });
/// ```
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not an input part",
    label = "not an input part",
    note = "an endpoint's input lists parts: `Path<T>`, `Query<T>`, `Headers<T>` or a payload such as `Json<T>`, `Form<T>` or `Body`",
    note = "several parts go in a tuple, such as `(Path<UserPath>, Json<CreateUser>)`"
)]
pub trait InputParts: Sealed {
    /// The four slots this input fills.
    #[doc(hidden)]
    type Slots: SlotMarkers;
    /// Unset or Set<T>.
    type Path;
    /// Unset or Set<T>.
    type Query;
    /// Unset or Set<T>.
    type Headers;
    /// Unset or Set<T>.
    type Payload;
}

// One merge trait per slot, so a duplicate names the part that's repeated.
macro_rules! merge {
    ($trait:ident, $message:literal) => {
        /// Combines one slot from two parts of a tuple input. Sealed.
        ///
        /// Implemented when at most one side is [`Set`], so a part declared
        /// twice fails to compile. See [`InputParts`].
        #[doc(hidden)]
        #[diagnostic::on_unimplemented(
                    message = $message,
                    label = "declared twice",
                    note = "an input takes at most one `Path`, `Query`, `Headers` and payload"
                )]
        pub trait $trait<Rhs>: Sealed {
            /// The combined slot.
            type Output;
        }

        #[diagnostic::do_not_recommend]
        impl $trait<Unset> for Unset {
            type Output = Unset;
        }

        #[diagnostic::do_not_recommend]
        impl<T> $trait<Unset> for Set<T> {
            type Output = Set<T>;
        }

        #[diagnostic::do_not_recommend]
        impl<T> $trait<Set<T>> for Unset {
            type Output = Set<T>;
        }
    };
}

merge!(MergePath, "the endpoint's input declares `Path` twice");
merge!(MergeQuery, "the endpoint's input declares `Query` twice");
merge!(
    MergeHeaders,
    "the endpoint's input declares `Headers` twice"
);
merge!(
    MergePayload,
    "the endpoint's input declares a payload twice"
);

/// A marker tuple for one input's four part slots.
#[doc(hidden)]
pub trait SlotMarkers {
    type Path;
    type Query;
    type Headers;
    type Payload;
}

/// Resolved values of a valid slot tuple, with declared flags for metadata.
#[doc(hidden)]
pub trait ResolveSlots {
    type Path: DeserializeOwned + Send + Type + 'static;
    type Query: DeserializeOwned + Send + Type + 'static;
    type Headers: DeserializeOwned + Send + Type + 'static;
    type Payload: PayloadPart;
    const PATH_DECLARED: bool;
    const QUERY_DECLARED: bool;
    const HEADERS_DECLARED: bool;
}

/// Merges two disjoint slot tuples. A tuple declaring the same slot twice has
/// no implementation, which rejects an input with a duplicated part.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "the endpoint's input declares a part twice",
    label = "declared twice",
    note = "an input takes at most one `Path`, `Query`, `Headers` and payload"
)]
pub trait MergeSlots<Rhs> {
    type Output: SlotMarkers;
}

impl SlotMarkers for (Unset, Unset, Unset, Unset) {
    type Path = Unset;
    type Query = Unset;
    type Headers = Unset;
    type Payload = Unset;
}
impl<T0> SlotMarkers for (Set<T0>, Unset, Unset, Unset) {
    type Path = Set<T0>;
    type Query = Unset;
    type Headers = Unset;
    type Payload = Unset;
}
impl<T1> SlotMarkers for (Unset, Set<T1>, Unset, Unset) {
    type Path = Unset;
    type Query = Set<T1>;
    type Headers = Unset;
    type Payload = Unset;
}
impl<T0, T1> SlotMarkers for (Set<T0>, Set<T1>, Unset, Unset) {
    type Path = Set<T0>;
    type Query = Set<T1>;
    type Headers = Unset;
    type Payload = Unset;
}
impl<T2> SlotMarkers for (Unset, Unset, Set<T2>, Unset) {
    type Path = Unset;
    type Query = Unset;
    type Headers = Set<T2>;
    type Payload = Unset;
}
impl<T0, T2> SlotMarkers for (Set<T0>, Unset, Set<T2>, Unset) {
    type Path = Set<T0>;
    type Query = Unset;
    type Headers = Set<T2>;
    type Payload = Unset;
}
impl<T1, T2> SlotMarkers for (Unset, Set<T1>, Set<T2>, Unset) {
    type Path = Unset;
    type Query = Set<T1>;
    type Headers = Set<T2>;
    type Payload = Unset;
}
impl<T0, T1, T2> SlotMarkers for (Set<T0>, Set<T1>, Set<T2>, Unset) {
    type Path = Set<T0>;
    type Query = Set<T1>;
    type Headers = Set<T2>;
    type Payload = Unset;
}
impl<T3> SlotMarkers for (Unset, Unset, Unset, Set<T3>) {
    type Path = Unset;
    type Query = Unset;
    type Headers = Unset;
    type Payload = Set<T3>;
}
impl<T0, T3> SlotMarkers for (Set<T0>, Unset, Unset, Set<T3>) {
    type Path = Set<T0>;
    type Query = Unset;
    type Headers = Unset;
    type Payload = Set<T3>;
}
impl<T1, T3> SlotMarkers for (Unset, Set<T1>, Unset, Set<T3>) {
    type Path = Unset;
    type Query = Set<T1>;
    type Headers = Unset;
    type Payload = Set<T3>;
}
impl<T0, T1, T3> SlotMarkers for (Set<T0>, Set<T1>, Unset, Set<T3>) {
    type Path = Set<T0>;
    type Query = Set<T1>;
    type Headers = Unset;
    type Payload = Set<T3>;
}
impl<T2, T3> SlotMarkers for (Unset, Unset, Set<T2>, Set<T3>) {
    type Path = Unset;
    type Query = Unset;
    type Headers = Set<T2>;
    type Payload = Set<T3>;
}
impl<T0, T2, T3> SlotMarkers for (Set<T0>, Unset, Set<T2>, Set<T3>) {
    type Path = Set<T0>;
    type Query = Unset;
    type Headers = Set<T2>;
    type Payload = Set<T3>;
}
impl<T1, T2, T3> SlotMarkers for (Unset, Set<T1>, Set<T2>, Set<T3>) {
    type Path = Unset;
    type Query = Set<T1>;
    type Headers = Set<T2>;
    type Payload = Set<T3>;
}
impl<T0, T1, T2, T3> SlotMarkers for (Set<T0>, Set<T1>, Set<T2>, Set<T3>) {
    type Path = Set<T0>;
    type Query = Set<T1>;
    type Headers = Set<T2>;
    type Payload = Set<T3>;
}

impl ResolveSlots for (Unset, Unset, Unset, Unset) {
    type Path = ();
    type Query = ();
    type Headers = ();
    type Payload = NoPayload;
    const PATH_DECLARED: bool = false;
    const QUERY_DECLARED: bool = false;
    const HEADERS_DECLARED: bool = false;
}
impl<T0> ResolveSlots for (Set<T0>, Unset, Unset, Unset) where
    T0: DeserializeOwned + Send + Type + 'static, {
    type Path = T0;
    type Query = ();
    type Headers = ();
    type Payload = NoPayload;
    const PATH_DECLARED: bool = true;
    const QUERY_DECLARED: bool = false;
    const HEADERS_DECLARED: bool = false;
}
impl<T1> ResolveSlots for (Unset, Set<T1>, Unset, Unset) where
    T1: DeserializeOwned + Send + Type + 'static, {
    type Path = ();
    type Query = T1;
    type Headers = ();
    type Payload = NoPayload;
    const PATH_DECLARED: bool = false;
    const QUERY_DECLARED: bool = true;
    const HEADERS_DECLARED: bool = false;
}
impl<T0, T1> ResolveSlots for (Set<T0>, Set<T1>, Unset, Unset) where
    T0: DeserializeOwned + Send + Type + 'static,
    T1: DeserializeOwned + Send + Type + 'static, {
    type Path = T0;
    type Query = T1;
    type Headers = ();
    type Payload = NoPayload;
    const PATH_DECLARED: bool = true;
    const QUERY_DECLARED: bool = true;
    const HEADERS_DECLARED: bool = false;
}
impl<T2> ResolveSlots for (Unset, Unset, Set<T2>, Unset) where
    T2: DeserializeOwned + Send + Type + 'static, {
    type Path = ();
    type Query = ();
    type Headers = T2;
    type Payload = NoPayload;
    const PATH_DECLARED: bool = false;
    const QUERY_DECLARED: bool = false;
    const HEADERS_DECLARED: bool = true;
}
impl<T0, T2> ResolveSlots for (Set<T0>, Unset, Set<T2>, Unset) where
    T0: DeserializeOwned + Send + Type + 'static,
    T2: DeserializeOwned + Send + Type + 'static, {
    type Path = T0;
    type Query = ();
    type Headers = T2;
    type Payload = NoPayload;
    const PATH_DECLARED: bool = true;
    const QUERY_DECLARED: bool = false;
    const HEADERS_DECLARED: bool = true;
}
impl<T1, T2> ResolveSlots for (Unset, Set<T1>, Set<T2>, Unset) where
    T1: DeserializeOwned + Send + Type + 'static,
    T2: DeserializeOwned + Send + Type + 'static, {
    type Path = ();
    type Query = T1;
    type Headers = T2;
    type Payload = NoPayload;
    const PATH_DECLARED: bool = false;
    const QUERY_DECLARED: bool = true;
    const HEADERS_DECLARED: bool = true;
}
impl<T0, T1, T2> ResolveSlots for (Set<T0>, Set<T1>, Set<T2>, Unset) where
    T0: DeserializeOwned + Send + Type + 'static,
    T1: DeserializeOwned + Send + Type + 'static,
    T2: DeserializeOwned + Send + Type + 'static, {
    type Path = T0;
    type Query = T1;
    type Headers = T2;
    type Payload = NoPayload;
    const PATH_DECLARED: bool = true;
    const QUERY_DECLARED: bool = true;
    const HEADERS_DECLARED: bool = true;
}
impl<T3> ResolveSlots for (Unset, Unset, Unset, Set<T3>) where
    T3: PayloadPart, {
    type Path = ();
    type Query = ();
    type Headers = ();
    type Payload = T3;
    const PATH_DECLARED: bool = false;
    const QUERY_DECLARED: bool = false;
    const HEADERS_DECLARED: bool = false;
}
impl<T0, T3> ResolveSlots for (Set<T0>, Unset, Unset, Set<T3>) where
    T0: DeserializeOwned + Send + Type + 'static,
    T3: PayloadPart, {
    type Path = T0;
    type Query = ();
    type Headers = ();
    type Payload = T3;
    const PATH_DECLARED: bool = true;
    const QUERY_DECLARED: bool = false;
    const HEADERS_DECLARED: bool = false;
}
impl<T1, T3> ResolveSlots for (Unset, Set<T1>, Unset, Set<T3>) where
    T1: DeserializeOwned + Send + Type + 'static,
    T3: PayloadPart, {
    type Path = ();
    type Query = T1;
    type Headers = ();
    type Payload = T3;
    const PATH_DECLARED: bool = false;
    const QUERY_DECLARED: bool = true;
    const HEADERS_DECLARED: bool = false;
}
impl<T0, T1, T3> ResolveSlots for (Set<T0>, Set<T1>, Unset, Set<T3>) where
    T0: DeserializeOwned + Send + Type + 'static,
    T1: DeserializeOwned + Send + Type + 'static,
    T3: PayloadPart, {
    type Path = T0;
    type Query = T1;
    type Headers = ();
    type Payload = T3;
    const PATH_DECLARED: bool = true;
    const QUERY_DECLARED: bool = true;
    const HEADERS_DECLARED: bool = false;
}
impl<T2, T3> ResolveSlots for (Unset, Unset, Set<T2>, Set<T3>) where
    T2: DeserializeOwned + Send + Type + 'static,
    T3: PayloadPart, {
    type Path = ();
    type Query = ();
    type Headers = T2;
    type Payload = T3;
    const PATH_DECLARED: bool = false;
    const QUERY_DECLARED: bool = false;
    const HEADERS_DECLARED: bool = true;
}
impl<T0, T2, T3> ResolveSlots for (Set<T0>, Unset, Set<T2>, Set<T3>) where
    T0: DeserializeOwned + Send + Type + 'static,
    T2: DeserializeOwned + Send + Type + 'static,
    T3: PayloadPart, {
    type Path = T0;
    type Query = ();
    type Headers = T2;
    type Payload = T3;
    const PATH_DECLARED: bool = true;
    const QUERY_DECLARED: bool = false;
    const HEADERS_DECLARED: bool = true;
}
impl<T1, T2, T3> ResolveSlots for (Unset, Set<T1>, Set<T2>, Set<T3>) where
    T1: DeserializeOwned + Send + Type + 'static,
    T2: DeserializeOwned + Send + Type + 'static,
    T3: PayloadPart, {
    type Path = ();
    type Query = T1;
    type Headers = T2;
    type Payload = T3;
    const PATH_DECLARED: bool = false;
    const QUERY_DECLARED: bool = true;
    const HEADERS_DECLARED: bool = true;
}
impl<T0, T1, T2, T3> ResolveSlots for (Set<T0>, Set<T1>, Set<T2>, Set<T3>) where
    T0: DeserializeOwned + Send + Type + 'static,
    T1: DeserializeOwned + Send + Type + 'static,
    T2: DeserializeOwned + Send + Type + 'static,
    T3: PayloadPart, {
    type Path = T0;
    type Query = T1;
    type Headers = T2;
    type Payload = T3;
    const PATH_DECLARED: bool = true;
    const QUERY_DECLARED: bool = true;
    const HEADERS_DECLARED: bool = true;
}

impl<T0, T1, T2, T3> MergeSlots<(Unset, Unset, Unset, Unset)> for (Set<T0>, Set<T1>, Set<T2>, Set<T3>) {
    type Output = (Set<T0>, Set<T1>, Set<T2>, Set<T3>);
}
impl<T0, T1, T2, T3> MergeSlots<(Unset, Unset, Unset, Set<T3>)> for (Set<T0>, Set<T1>, Set<T2>, Unset) {
    type Output = (Set<T0>, Set<T1>, Set<T2>, Set<T3>);
}
impl<T0, T1, T2> MergeSlots<(Unset, Unset, Unset, Unset)> for (Set<T0>, Set<T1>, Set<T2>, Unset) {
    type Output = (Set<T0>, Set<T1>, Set<T2>, Unset);
}
impl<T0, T1, T2, T3> MergeSlots<(Unset, Unset, Set<T2>, Unset)> for (Set<T0>, Set<T1>, Unset, Set<T3>) {
    type Output = (Set<T0>, Set<T1>, Set<T2>, Set<T3>);
}
impl<T0, T1, T2, T3> MergeSlots<(Unset, Unset, Set<T2>, Set<T3>)> for (Set<T0>, Set<T1>, Unset, Unset) {
    type Output = (Set<T0>, Set<T1>, Set<T2>, Set<T3>);
}
impl<T0, T1, T2> MergeSlots<(Unset, Unset, Set<T2>, Unset)> for (Set<T0>, Set<T1>, Unset, Unset) {
    type Output = (Set<T0>, Set<T1>, Set<T2>, Unset);
}
impl<T0, T1, T3> MergeSlots<(Unset, Unset, Unset, Unset)> for (Set<T0>, Set<T1>, Unset, Set<T3>) {
    type Output = (Set<T0>, Set<T1>, Unset, Set<T3>);
}
impl<T0, T1, T3> MergeSlots<(Unset, Unset, Unset, Set<T3>)> for (Set<T0>, Set<T1>, Unset, Unset) {
    type Output = (Set<T0>, Set<T1>, Unset, Set<T3>);
}
impl<T0, T1> MergeSlots<(Unset, Unset, Unset, Unset)> for (Set<T0>, Set<T1>, Unset, Unset) {
    type Output = (Set<T0>, Set<T1>, Unset, Unset);
}
impl<T0, T1, T2, T3> MergeSlots<(Unset, Set<T1>, Unset, Unset)> for (Set<T0>, Unset, Set<T2>, Set<T3>) {
    type Output = (Set<T0>, Set<T1>, Set<T2>, Set<T3>);
}
impl<T0, T1, T2, T3> MergeSlots<(Unset, Set<T1>, Unset, Set<T3>)> for (Set<T0>, Unset, Set<T2>, Unset) {
    type Output = (Set<T0>, Set<T1>, Set<T2>, Set<T3>);
}
impl<T0, T1, T2> MergeSlots<(Unset, Set<T1>, Unset, Unset)> for (Set<T0>, Unset, Set<T2>, Unset) {
    type Output = (Set<T0>, Set<T1>, Set<T2>, Unset);
}
impl<T0, T1, T2, T3> MergeSlots<(Unset, Set<T1>, Set<T2>, Unset)> for (Set<T0>, Unset, Unset, Set<T3>) {
    type Output = (Set<T0>, Set<T1>, Set<T2>, Set<T3>);
}
impl<T0, T1, T2, T3> MergeSlots<(Unset, Set<T1>, Set<T2>, Set<T3>)> for (Set<T0>, Unset, Unset, Unset) {
    type Output = (Set<T0>, Set<T1>, Set<T2>, Set<T3>);
}
impl<T0, T1, T2> MergeSlots<(Unset, Set<T1>, Set<T2>, Unset)> for (Set<T0>, Unset, Unset, Unset) {
    type Output = (Set<T0>, Set<T1>, Set<T2>, Unset);
}
impl<T0, T1, T3> MergeSlots<(Unset, Set<T1>, Unset, Unset)> for (Set<T0>, Unset, Unset, Set<T3>) {
    type Output = (Set<T0>, Set<T1>, Unset, Set<T3>);
}
impl<T0, T1, T3> MergeSlots<(Unset, Set<T1>, Unset, Set<T3>)> for (Set<T0>, Unset, Unset, Unset) {
    type Output = (Set<T0>, Set<T1>, Unset, Set<T3>);
}
impl<T0, T1> MergeSlots<(Unset, Set<T1>, Unset, Unset)> for (Set<T0>, Unset, Unset, Unset) {
    type Output = (Set<T0>, Set<T1>, Unset, Unset);
}
impl<T0, T2, T3> MergeSlots<(Unset, Unset, Unset, Unset)> for (Set<T0>, Unset, Set<T2>, Set<T3>) {
    type Output = (Set<T0>, Unset, Set<T2>, Set<T3>);
}
impl<T0, T2, T3> MergeSlots<(Unset, Unset, Unset, Set<T3>)> for (Set<T0>, Unset, Set<T2>, Unset) {
    type Output = (Set<T0>, Unset, Set<T2>, Set<T3>);
}
impl<T0, T2> MergeSlots<(Unset, Unset, Unset, Unset)> for (Set<T0>, Unset, Set<T2>, Unset) {
    type Output = (Set<T0>, Unset, Set<T2>, Unset);
}
impl<T0, T2, T3> MergeSlots<(Unset, Unset, Set<T2>, Unset)> for (Set<T0>, Unset, Unset, Set<T3>) {
    type Output = (Set<T0>, Unset, Set<T2>, Set<T3>);
}
impl<T0, T2, T3> MergeSlots<(Unset, Unset, Set<T2>, Set<T3>)> for (Set<T0>, Unset, Unset, Unset) {
    type Output = (Set<T0>, Unset, Set<T2>, Set<T3>);
}
impl<T0, T2> MergeSlots<(Unset, Unset, Set<T2>, Unset)> for (Set<T0>, Unset, Unset, Unset) {
    type Output = (Set<T0>, Unset, Set<T2>, Unset);
}
impl<T0, T3> MergeSlots<(Unset, Unset, Unset, Unset)> for (Set<T0>, Unset, Unset, Set<T3>) {
    type Output = (Set<T0>, Unset, Unset, Set<T3>);
}
impl<T0, T3> MergeSlots<(Unset, Unset, Unset, Set<T3>)> for (Set<T0>, Unset, Unset, Unset) {
    type Output = (Set<T0>, Unset, Unset, Set<T3>);
}
impl<T0> MergeSlots<(Unset, Unset, Unset, Unset)> for (Set<T0>, Unset, Unset, Unset) {
    type Output = (Set<T0>, Unset, Unset, Unset);
}
impl<T0, T1, T2, T3> MergeSlots<(Set<T0>, Unset, Unset, Unset)> for (Unset, Set<T1>, Set<T2>, Set<T3>) {
    type Output = (Set<T0>, Set<T1>, Set<T2>, Set<T3>);
}
impl<T0, T1, T2, T3> MergeSlots<(Set<T0>, Unset, Unset, Set<T3>)> for (Unset, Set<T1>, Set<T2>, Unset) {
    type Output = (Set<T0>, Set<T1>, Set<T2>, Set<T3>);
}
impl<T0, T1, T2> MergeSlots<(Set<T0>, Unset, Unset, Unset)> for (Unset, Set<T1>, Set<T2>, Unset) {
    type Output = (Set<T0>, Set<T1>, Set<T2>, Unset);
}
impl<T0, T1, T2, T3> MergeSlots<(Set<T0>, Unset, Set<T2>, Unset)> for (Unset, Set<T1>, Unset, Set<T3>) {
    type Output = (Set<T0>, Set<T1>, Set<T2>, Set<T3>);
}
impl<T0, T1, T2, T3> MergeSlots<(Set<T0>, Unset, Set<T2>, Set<T3>)> for (Unset, Set<T1>, Unset, Unset) {
    type Output = (Set<T0>, Set<T1>, Set<T2>, Set<T3>);
}
impl<T0, T1, T2> MergeSlots<(Set<T0>, Unset, Set<T2>, Unset)> for (Unset, Set<T1>, Unset, Unset) {
    type Output = (Set<T0>, Set<T1>, Set<T2>, Unset);
}
impl<T0, T1, T3> MergeSlots<(Set<T0>, Unset, Unset, Unset)> for (Unset, Set<T1>, Unset, Set<T3>) {
    type Output = (Set<T0>, Set<T1>, Unset, Set<T3>);
}
impl<T0, T1, T3> MergeSlots<(Set<T0>, Unset, Unset, Set<T3>)> for (Unset, Set<T1>, Unset, Unset) {
    type Output = (Set<T0>, Set<T1>, Unset, Set<T3>);
}
impl<T0, T1> MergeSlots<(Set<T0>, Unset, Unset, Unset)> for (Unset, Set<T1>, Unset, Unset) {
    type Output = (Set<T0>, Set<T1>, Unset, Unset);
}
impl<T0, T1, T2, T3> MergeSlots<(Set<T0>, Set<T1>, Unset, Unset)> for (Unset, Unset, Set<T2>, Set<T3>) {
    type Output = (Set<T0>, Set<T1>, Set<T2>, Set<T3>);
}
impl<T0, T1, T2, T3> MergeSlots<(Set<T0>, Set<T1>, Unset, Set<T3>)> for (Unset, Unset, Set<T2>, Unset) {
    type Output = (Set<T0>, Set<T1>, Set<T2>, Set<T3>);
}
impl<T0, T1, T2> MergeSlots<(Set<T0>, Set<T1>, Unset, Unset)> for (Unset, Unset, Set<T2>, Unset) {
    type Output = (Set<T0>, Set<T1>, Set<T2>, Unset);
}
impl<T0, T1, T2, T3> MergeSlots<(Set<T0>, Set<T1>, Set<T2>, Unset)> for (Unset, Unset, Unset, Set<T3>) {
    type Output = (Set<T0>, Set<T1>, Set<T2>, Set<T3>);
}
impl<T0, T1, T2, T3> MergeSlots<(Set<T0>, Set<T1>, Set<T2>, Set<T3>)> for (Unset, Unset, Unset, Unset) {
    type Output = (Set<T0>, Set<T1>, Set<T2>, Set<T3>);
}
impl<T0, T1, T2> MergeSlots<(Set<T0>, Set<T1>, Set<T2>, Unset)> for (Unset, Unset, Unset, Unset) {
    type Output = (Set<T0>, Set<T1>, Set<T2>, Unset);
}
impl<T0, T1, T3> MergeSlots<(Set<T0>, Set<T1>, Unset, Unset)> for (Unset, Unset, Unset, Set<T3>) {
    type Output = (Set<T0>, Set<T1>, Unset, Set<T3>);
}
impl<T0, T1, T3> MergeSlots<(Set<T0>, Set<T1>, Unset, Set<T3>)> for (Unset, Unset, Unset, Unset) {
    type Output = (Set<T0>, Set<T1>, Unset, Set<T3>);
}
impl<T0, T1> MergeSlots<(Set<T0>, Set<T1>, Unset, Unset)> for (Unset, Unset, Unset, Unset) {
    type Output = (Set<T0>, Set<T1>, Unset, Unset);
}
impl<T0, T2, T3> MergeSlots<(Set<T0>, Unset, Unset, Unset)> for (Unset, Unset, Set<T2>, Set<T3>) {
    type Output = (Set<T0>, Unset, Set<T2>, Set<T3>);
}
impl<T0, T2, T3> MergeSlots<(Set<T0>, Unset, Unset, Set<T3>)> for (Unset, Unset, Set<T2>, Unset) {
    type Output = (Set<T0>, Unset, Set<T2>, Set<T3>);
}
impl<T0, T2> MergeSlots<(Set<T0>, Unset, Unset, Unset)> for (Unset, Unset, Set<T2>, Unset) {
    type Output = (Set<T0>, Unset, Set<T2>, Unset);
}
impl<T0, T2, T3> MergeSlots<(Set<T0>, Unset, Set<T2>, Unset)> for (Unset, Unset, Unset, Set<T3>) {
    type Output = (Set<T0>, Unset, Set<T2>, Set<T3>);
}
impl<T0, T2, T3> MergeSlots<(Set<T0>, Unset, Set<T2>, Set<T3>)> for (Unset, Unset, Unset, Unset) {
    type Output = (Set<T0>, Unset, Set<T2>, Set<T3>);
}
impl<T0, T2> MergeSlots<(Set<T0>, Unset, Set<T2>, Unset)> for (Unset, Unset, Unset, Unset) {
    type Output = (Set<T0>, Unset, Set<T2>, Unset);
}
impl<T0, T3> MergeSlots<(Set<T0>, Unset, Unset, Unset)> for (Unset, Unset, Unset, Set<T3>) {
    type Output = (Set<T0>, Unset, Unset, Set<T3>);
}
impl<T0, T3> MergeSlots<(Set<T0>, Unset, Unset, Set<T3>)> for (Unset, Unset, Unset, Unset) {
    type Output = (Set<T0>, Unset, Unset, Set<T3>);
}
impl<T0> MergeSlots<(Set<T0>, Unset, Unset, Unset)> for (Unset, Unset, Unset, Unset) {
    type Output = (Set<T0>, Unset, Unset, Unset);
}
impl<T1, T2, T3> MergeSlots<(Unset, Unset, Unset, Unset)> for (Unset, Set<T1>, Set<T2>, Set<T3>) {
    type Output = (Unset, Set<T1>, Set<T2>, Set<T3>);
}
impl<T1, T2, T3> MergeSlots<(Unset, Unset, Unset, Set<T3>)> for (Unset, Set<T1>, Set<T2>, Unset) {
    type Output = (Unset, Set<T1>, Set<T2>, Set<T3>);
}
impl<T1, T2> MergeSlots<(Unset, Unset, Unset, Unset)> for (Unset, Set<T1>, Set<T2>, Unset) {
    type Output = (Unset, Set<T1>, Set<T2>, Unset);
}
impl<T1, T2, T3> MergeSlots<(Unset, Unset, Set<T2>, Unset)> for (Unset, Set<T1>, Unset, Set<T3>) {
    type Output = (Unset, Set<T1>, Set<T2>, Set<T3>);
}
impl<T1, T2, T3> MergeSlots<(Unset, Unset, Set<T2>, Set<T3>)> for (Unset, Set<T1>, Unset, Unset) {
    type Output = (Unset, Set<T1>, Set<T2>, Set<T3>);
}
impl<T1, T2> MergeSlots<(Unset, Unset, Set<T2>, Unset)> for (Unset, Set<T1>, Unset, Unset) {
    type Output = (Unset, Set<T1>, Set<T2>, Unset);
}
impl<T1, T3> MergeSlots<(Unset, Unset, Unset, Unset)> for (Unset, Set<T1>, Unset, Set<T3>) {
    type Output = (Unset, Set<T1>, Unset, Set<T3>);
}
impl<T1, T3> MergeSlots<(Unset, Unset, Unset, Set<T3>)> for (Unset, Set<T1>, Unset, Unset) {
    type Output = (Unset, Set<T1>, Unset, Set<T3>);
}
impl<T1> MergeSlots<(Unset, Unset, Unset, Unset)> for (Unset, Set<T1>, Unset, Unset) {
    type Output = (Unset, Set<T1>, Unset, Unset);
}
impl<T1, T2, T3> MergeSlots<(Unset, Set<T1>, Unset, Unset)> for (Unset, Unset, Set<T2>, Set<T3>) {
    type Output = (Unset, Set<T1>, Set<T2>, Set<T3>);
}
impl<T1, T2, T3> MergeSlots<(Unset, Set<T1>, Unset, Set<T3>)> for (Unset, Unset, Set<T2>, Unset) {
    type Output = (Unset, Set<T1>, Set<T2>, Set<T3>);
}
impl<T1, T2> MergeSlots<(Unset, Set<T1>, Unset, Unset)> for (Unset, Unset, Set<T2>, Unset) {
    type Output = (Unset, Set<T1>, Set<T2>, Unset);
}
impl<T1, T2, T3> MergeSlots<(Unset, Set<T1>, Set<T2>, Unset)> for (Unset, Unset, Unset, Set<T3>) {
    type Output = (Unset, Set<T1>, Set<T2>, Set<T3>);
}
impl<T1, T2, T3> MergeSlots<(Unset, Set<T1>, Set<T2>, Set<T3>)> for (Unset, Unset, Unset, Unset) {
    type Output = (Unset, Set<T1>, Set<T2>, Set<T3>);
}
impl<T1, T2> MergeSlots<(Unset, Set<T1>, Set<T2>, Unset)> for (Unset, Unset, Unset, Unset) {
    type Output = (Unset, Set<T1>, Set<T2>, Unset);
}
impl<T1, T3> MergeSlots<(Unset, Set<T1>, Unset, Unset)> for (Unset, Unset, Unset, Set<T3>) {
    type Output = (Unset, Set<T1>, Unset, Set<T3>);
}
impl<T1, T3> MergeSlots<(Unset, Set<T1>, Unset, Set<T3>)> for (Unset, Unset, Unset, Unset) {
    type Output = (Unset, Set<T1>, Unset, Set<T3>);
}
impl<T1> MergeSlots<(Unset, Set<T1>, Unset, Unset)> for (Unset, Unset, Unset, Unset) {
    type Output = (Unset, Set<T1>, Unset, Unset);
}
impl<T2, T3> MergeSlots<(Unset, Unset, Unset, Unset)> for (Unset, Unset, Set<T2>, Set<T3>) {
    type Output = (Unset, Unset, Set<T2>, Set<T3>);
}
impl<T2, T3> MergeSlots<(Unset, Unset, Unset, Set<T3>)> for (Unset, Unset, Set<T2>, Unset) {
    type Output = (Unset, Unset, Set<T2>, Set<T3>);
}
impl<T2> MergeSlots<(Unset, Unset, Unset, Unset)> for (Unset, Unset, Set<T2>, Unset) {
    type Output = (Unset, Unset, Set<T2>, Unset);
}
impl<T2, T3> MergeSlots<(Unset, Unset, Set<T2>, Unset)> for (Unset, Unset, Unset, Set<T3>) {
    type Output = (Unset, Unset, Set<T2>, Set<T3>);
}
impl<T2, T3> MergeSlots<(Unset, Unset, Set<T2>, Set<T3>)> for (Unset, Unset, Unset, Unset) {
    type Output = (Unset, Unset, Set<T2>, Set<T3>);
}
impl<T2> MergeSlots<(Unset, Unset, Set<T2>, Unset)> for (Unset, Unset, Unset, Unset) {
    type Output = (Unset, Unset, Set<T2>, Unset);
}
impl<T3> MergeSlots<(Unset, Unset, Unset, Unset)> for (Unset, Unset, Unset, Set<T3>) {
    type Output = (Unset, Unset, Unset, Set<T3>);
}
impl<T3> MergeSlots<(Unset, Unset, Unset, Set<T3>)> for (Unset, Unset, Unset, Unset) {
    type Output = (Unset, Unset, Unset, Set<T3>);
}
impl MergeSlots<(Unset, Unset, Unset, Unset)> for (Unset, Unset, Unset, Unset) {
    type Output = (Unset, Unset, Unset, Unset);
}

/// Resolves a slot to its type, `D` when it's unset. Sealed.
///
/// [`Request`](crate::Request) sees `()` for an unset path, query or
/// headers slot and [`NoPayload`] for an unset payload.
#[doc(hidden)]
pub trait Slot<D>: Sealed {
    /// The slot's type.
    type Type;
    /// Whether a part filled the slot. A filled slot is declared even when its
    /// type is `()`, so `Path<()>` fails validation like any non-struct path
    /// rather than vanishing.
    const DECLARED: bool;

    /// The value a part that didn't fill the slot decodes to.
    #[doc(hidden)]
    fn empty() -> Option<Self::Type>
    where
        D: Default,
    {
        None
    }
}

impl<D> Slot<D> for Unset {
    type Type = D;
    const DECLARED: bool = false;

    fn empty() -> Option<Self::Type>
    where
        D: Default,
    {
        Some(D::default())
    }
}

impl<T, D> Slot<D> for Set<T> {
    type Type = T;
    const DECLARED: bool = true;
}

impl Sealed for () {}
impl InputParts for () {
    type Slots = (Unset, Unset, Unset, Unset);
    type Path = Unset;
    type Query = Unset;
    type Headers = Unset;
    type Payload = Unset;
}

impl<T> Sealed for Path<T> {}
impl<T> InputParts for Path<T> {
    type Slots = (Set<T>, Unset, Unset, Unset);
    type Path = Set<T>;
    type Query = Unset;
    type Headers = Unset;
    type Payload = Unset;
}

impl<T> Sealed for Query<T> {}
impl<T> InputParts for Query<T> {
    type Slots = (Unset, Set<T>, Unset, Unset);
    type Path = Unset;
    type Query = Set<T>;
    type Headers = Unset;
    type Payload = Unset;
}

impl<T> Sealed for Headers<T> {}
impl<T> InputParts for Headers<T> {
    type Slots = (Unset, Unset, Set<T>, Unset);
    type Path = Unset;
    type Query = Unset;
    type Headers = Set<T>;
    type Payload = Unset;
}

macro_rules! payload_part {
    ([$($generics:tt)*] $ty:ty) => {
        impl<$($generics)*> $crate::parts::sealed::Sealed for $ty {}
        impl<$($generics)*> $crate::parts::InputParts for $ty {
            type Slots = (
                $crate::parts::Unset,
                $crate::parts::Unset,
                $crate::parts::Unset,
                $crate::parts::Set<Self>,
            );
            type Path = $crate::parts::Unset;
            type Query = $crate::parts::Unset;
            type Headers = $crate::parts::Unset;
            type Payload = $crate::parts::Set<Self>;
        }
    };
}
pub(crate) use payload_part;

payload_part!([C, T] Encoded<C, T>);
payload_part!([] Body);

impl<A: InputParts> Sealed for (A,) {}
impl<A: InputParts> InputParts for (A,) {
    type Slots = A::Slots;
    type Path = <Self::Slots as SlotMarkers>::Path;
    type Query = <Self::Slots as SlotMarkers>::Query;
    type Headers = <Self::Slots as SlotMarkers>::Headers;
    type Payload = <Self::Slots as SlotMarkers>::Payload;
}

impl<A, B> Sealed for (A, B) {}
impl<A: InputParts, B: InputParts> InputParts for (A, B)
where
    A::Slots: MergeSlots<B::Slots>,
{
    type Slots = <A::Slots as MergeSlots<B::Slots>>::Output;
    type Path = <Self::Slots as SlotMarkers>::Path;
    type Query = <Self::Slots as SlotMarkers>::Query;
    type Headers = <Self::Slots as SlotMarkers>::Headers;
    type Payload = <Self::Slots as SlotMarkers>::Payload;
}

impl<A, B, C> Sealed for (A, B, C) {}
impl<A: InputParts, B: InputParts, C: InputParts> InputParts for (A, B, C)
where
    A::Slots: MergeSlots<B::Slots>,
    <A::Slots as MergeSlots<B::Slots>>::Output: MergeSlots<C::Slots>,
{
    type Slots = <<A::Slots as MergeSlots<B::Slots>>::Output as MergeSlots<C::Slots>>::Output;
    type Path = <Self::Slots as SlotMarkers>::Path;
    type Query = <Self::Slots as SlotMarkers>::Query;
    type Headers = <Self::Slots as SlotMarkers>::Headers;
    type Payload = <Self::Slots as SlotMarkers>::Payload;
}

impl<A, B, C, D> Sealed for (A, B, C, D) {}
impl<A: InputParts, B: InputParts, C: InputParts, D: InputParts> InputParts for (A, B, C, D)
where
    A::Slots: MergeSlots<B::Slots>,
    <A::Slots as MergeSlots<B::Slots>>::Output: MergeSlots<C::Slots>,
    <<A::Slots as MergeSlots<B::Slots>>::Output as MergeSlots<C::Slots>>::Output:
        MergeSlots<D::Slots>,
{
    type Slots = <<<A::Slots as MergeSlots<B::Slots>>::Output as MergeSlots<C::Slots>>::Output as MergeSlots<D::Slots>>::Output;
    type Path = <Self::Slots as SlotMarkers>::Path;
    type Query = <Self::Slots as SlotMarkers>::Query;
    type Headers = <Self::Slots as SlotMarkers>::Headers;
    type Payload = <Self::Slots as SlotMarkers>::Payload;
}

impl<I> InputType for I
where
    I: InputParts,
    I::Path: Slot<()>,
    I::Query: Slot<()>,
    I::Headers: Slot<()>,
    I::Payload: Slot<NoPayload>,
    <I::Path as Slot<()>>::Type: DeserializeOwned + Send + Type + 'static,
    <I::Query as Slot<()>>::Type: DeserializeOwned + Send + Type + 'static,
    <I::Headers as Slot<()>>::Type: DeserializeOwned + Send + Type + 'static,
    <I::Payload as Slot<NoPayload>>::Type: PayloadPart,
{
    type Path = <I::Path as Slot<()>>::Type;
    type Query = <I::Query as Slot<()>>::Type;
    type Headers = <I::Headers as Slot<()>>::Type;
    type Payload = <I::Payload as Slot<NoPayload>>::Type;

    const EMPTY: bool = !<I::Path as Slot<()>>::DECLARED
        && !<I::Query as Slot<()>>::DECLARED
        && !<I::Headers as Slot<()>>::DECLARED;

    fn metadata(payload: PayloadOptions) -> InputMeta {
        InputMeta {
            path: <I::Path as Slot<()>>::DECLARED.then(Schema::of::<Self::Path>),
            query: <I::Query as Slot<()>>::DECLARED.then(Schema::of::<Self::Query>),
            headers: <I::Headers as Slot<()>>::DECLARED.then(Schema::of::<Self::Headers>),
            payload: <Self::Payload as PayloadPart>::meta(payload),
            raw: <Self::Payload as PayloadPart>::RAW,
        }
    }

    fn empty_path() -> Option<Self::Path> {
        <I::Path as Slot<()>>::empty()
    }

    fn empty_query() -> Option<Self::Query> {
        <I::Query as Slot<()>>::empty()
    }

    fn empty_headers() -> Option<Self::Headers> {
        <I::Headers as Slot<()>>::empty()
    }
}
