//! The arguments a client call takes.

use std::fmt;

use serde::Serialize;
use specta::Type;

use crate::{
    body::Body,
    codec::{self, Codec, DecodeSet, EncodeSet},
    encoded::Encoded,
    input::{NoPayload, PayloadPart},
    meta::MediaType,
};

/// The arguments of a call, in the same shape as
/// [`Request`](crate::Request).
///
/// Each field has the type the endpoint declares, and parts the endpoint
/// doesn't have are `()` (or [`NoPayload`] for the payload). The payload is
/// the value a handler reads, not its wrapper: `User` for `Json<User>`, the
/// form struct for `Form<T>`, and so on.
///
/// | Endpoint input | `Args::new(..)` |
/// | --- | --- |
/// | `()` | `Args::new((), (), (), NoPayload)` |
/// | `Path<UserPath>` | `Args::new(UserPath { .. }, (), (), NoPayload)` |
/// | `Query<ListUsers>` | `Args::new((), ListUsers { .. }, (), NoPayload)` |
/// | `(Path<UserPath>, Json<User>)` | `Args::new(UserPath { .. }, (), (), User { .. })` |
///
/// Path, query and header types must be [`Serialize`](serde::Serialize):
/// the path and query become the URL (see
/// [`Endpoint::url`](crate::Endpoint::url)) and the headers become request
/// headers. Passing a part of the wrong type is a compile error, the same as
/// a handler reading it with the wrong type.
///
/// [`Args::default`] works when every part is `Default`.
///
/// # Examples
///
/// ```
/// use ruse::{Endpoint, Json, Path, Query, Responses, Router, client::Args, response};
/// use serde::{Deserialize, Serialize};
/// use specta::Type;
///
/// #[derive(Deserialize, Serialize, Type)]
/// struct TeamPath {
///     team: String,
/// }
///
/// #[derive(Default, Deserialize, Serialize, Type)]
/// struct Notify {
///     email: Option<bool>,
/// }
///
/// #[derive(Deserialize, Serialize, Type)]
/// struct CreateUser {
///     name: String,
/// }
///
/// const CREATE_USER: Endpoint<
///     (Path<TeamPath>, Query<Notify>, Json<CreateUser>),
///     response::Created<String>,
/// > = Endpoint::post("createUser", "/teams/:team/users");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = Router::new().with(CREATE_USER.handle(|req| async move {
///     let notified = req.query.email.unwrap_or(false);
///     Ok(Responses::new(format!("{} joined {} (notified: {notified})", req.payload.name, req.path.team)))
/// }));
/// let client = ruse::test::client(router);
///
/// let args = Args::new(
///     TeamPath { team: "crabs".to_owned() },
///     Notify { email: Some(true) },
///     (),
///     CreateUser { name: "ferris".to_owned() },
/// );
/// let message = CREATE_USER.call(&client, args).await.unwrap().take::<String, _>().unwrap();
/// assert_eq!(message, "ferris joined crabs (notified: true)");
/// # }
/// ```
pub struct Args<In: crate::InputType> {
    /// The path parameters.
    pub path: In::Path,
    /// The query parameters.
    pub query: In::Query,
    /// The typed request headers.
    pub headers: In::Headers,
    /// The payload, as the handler would read it.
    pub payload: <In::Payload as PayloadPart>::Value,
}

impl<In: crate::InputType> Args<In> {
    /// Builds the arguments for one call.
    ///
    /// The parts are positional, matching the endpoint's input: path, query,
    /// headers and payload.
    pub fn new(
        path: In::Path,
        query: In::Query,
        headers: In::Headers,
        payload: <In::Payload as PayloadPart>::Value,
    ) -> Self {
        Self {
            path,
            query,
            headers,
            payload,
        }
    }
}

impl<In: crate::InputType> Default for Args<In>
where
    In::Path: Default,
    In::Query: Default,
    In::Headers: Default,
    <In::Payload as PayloadPart>::Value: Default,
{
    fn default() -> Self {
        Self {
            path: In::Path::default(),
            query: In::Query::default(),
            headers: In::Headers::default(),
            payload: <In::Payload as PayloadPart>::Value::default(),
        }
    }
}

impl<In: crate::InputType> fmt::Debug for Args<In> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Args").finish_non_exhaustive()
    }
}

/// Keeps [`ClientPayload`] closed: every impl lives in this crate, so a new
/// payload kind can be added without a user impl.
pub(crate) mod sealed {
    /// Implemented for the payload kinds the client can encode.
    pub trait Sealed {}
}

use sealed::Sealed;

/// Encodes a payload as a request body.
///
/// The bound [`Endpoint::call`](crate::Endpoint::call) puts on the
/// endpoint's payload. Implemented for the payload kinds the client can send: a plain value
/// (JSON), [`Json`](crate::Json), [`Form`](crate::Form), [`Text`](crate::Text),
/// [`Bytes`](crate::Bytes), [`Xml`](crate::Xml), [`Accepts`](crate::Accepts)
/// and [`Body`](crate::Body). [`NoPayload`] sends no body.
///
/// `Multipart`, `MultipartStream` and `OneOf` payloads have no client
/// encoder yet; using them here is a compile error. Users never implement
/// this trait by hand.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "the client can't encode `{Self}` as a request payload",
    label = "no client encoder",
    note = "supported payloads are a plain value (JSON), `Json`, `Form`, `Text`, `Bytes`, `Xml`, `Accepts` and `Body`",
    note = "`Multipart`, `MultipartStream` and `OneOf` payloads have no client encoder yet; send them with `Transport` directly"
)]
pub trait ClientPayload: PayloadPart + Sealed {
    /// Encodes the handler-side value into a body and its content type.
    ///
    /// The endpoint's [`Payload::content_type`](crate::Payload::content_type)
    /// override is passed in and wins over the codec's own content type.
    fn encode(
        value: Self::Value,
        content_type: Option<&'static str>,
    ) -> Result<(Body, Option<&'static str>), String>;
}

impl Sealed for NoPayload {}

impl ClientPayload for NoPayload {
    fn encode(
        _: Self::Value,
        _: Option<&'static str>,
    ) -> Result<(Body, Option<&'static str>), String> {
        Ok((Body::empty(), None))
    }
}

#[diagnostic::do_not_recommend]
impl<T> Sealed for T where T: Serialize + PayloadPart<Value = T> + Send + 'static {}

#[diagnostic::do_not_recommend]
impl<T> ClientPayload for T
where
    T: Serialize + PayloadPart<Value = T> + Send + 'static,
{
    fn encode(
        value: Self::Value,
        content_type: Option<&'static str>,
    ) -> Result<(Body, Option<&'static str>), String> {
        let bytes = serde_json::to_vec(&value).map_err(|error| error.to_string())?;
        Ok((
            Body::from(bytes),
            Some(content_type.unwrap_or_else(|| codec::Json::MEDIA_TYPE.content_type())),
        ))
    }
}

impl<C, T> Sealed for Encoded<C, T>
where
    C: DecodeSet<T> + EncodeSet<T>,
    T: Type + Send + 'static,
{
}

impl<C, T> ClientPayload for Encoded<C, T>
where
    C: DecodeSet<T> + EncodeSet<T>,
    T: Type + Send + 'static,
{
    fn encode(
        value: Self::Value,
        content_type: Option<&'static str>,
    ) -> Result<(Body, Option<&'static str>), String> {
        let bytes = C::encode(0, value).map_err(|error| error.to_string())?;
        Ok((
            Body::from(bytes),
            Some(content_type.unwrap_or_else(first_media::<C>)),
        ))
    }
}

impl Sealed for Body {}

impl ClientPayload for Body {
    fn encode(
        value: Self::Value,
        content_type: Option<&'static str>,
    ) -> Result<(Body, Option<&'static str>), String> {
        Ok((value, content_type))
    }
}

/// The first media type of an encoded payload, as its content type.
fn first_media<C: codec::Codecs>() -> &'static str {
    C::MEDIA
        .first()
        .map_or("application/octet-stream", |media| {
            MediaType::content_type(*media)
        })
}

/// An endpoint input the typed client can encode into a request.
///
/// Endpoint::call bounds its input with this trait; it is implemented for
/// every input whose path, query and headers are Serialize. Users never
/// implement it.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "the client can't encode `{Self}` as a call's input",
    label = "input isn't encodable by the client",
    note = "path, query and headers must be Serialize"
)]
pub trait ClientInput: crate::input::InputType + Sized {
    /// Encodes the path part into URL path segments.
    fn path_pairs(path: &Self::Path) -> Result<Vec<(String, String)>, String>;

    /// Encodes the query part into URL query pairs.
    fn query_pairs(query: &Self::Query) -> Result<Vec<(String, String)>, String>;

    /// Encodes the headers part into header pairs.
    fn header_pairs(headers: &Self::Headers) -> Result<Vec<(String, String)>, String>;
}

impl<I> ClientInput for I
where
    I: crate::input::InputType,
    I::Path: Serialize,
    I::Query: Serialize,
    I::Headers: Serialize,
{
    fn path_pairs(path: &Self::Path) -> Result<Vec<(String, String)>, String> {
        crate::client::url::path_pairs(path)
    }

    fn query_pairs(query: &Self::Query) -> Result<Vec<(String, String)>, String> {
        crate::client::url::query_pairs(query)
    }

    fn header_pairs(headers: &Self::Headers) -> Result<Vec<(String, String)>, String> {
        crate::client::url::header_pairs(headers)
    }
}
