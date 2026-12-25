//! The arguments a client call takes.

use std::{borrow::Cow, fmt, marker::PhantomData};

use http::HeaderValue;
use serde::Serialize;
use specta::Type;

use crate::{
    body::Body,
    codec::{self, Codec, DecodeSet, EncodeSet},
    encoded::Encoded,
    input::{NoPayload, PayloadPart},
    meta::{MediaType, ResponseMeta},
    representations::DeclaresCodec,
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
/// The second type parameter is the `Accept` header the call sends:
/// [`AcceptDeclared`] by default, or [`Accept<C>`](Accept) after
/// [`accept`](Self::accept).
///
/// # Examples
///
/// ```
/// use ruse::{Endpoint, Json, Responses, Router, client::Args, response, Input};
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
///     Input<TeamPath, Notify, (), Json<CreateUser>>,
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
pub struct Args<In: crate::InputType, A = AcceptDeclared> {
    /// The path parameters.
    pub path: In::Path,
    /// The query parameters.
    pub query: In::Query,
    /// The typed request headers.
    pub headers: In::Headers,
    /// The payload, as the handler would read it.
    pub payload: <In::Payload as PayloadPart>::Value,
    accept: PhantomData<fn() -> A>,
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
            accept: PhantomData,
        }
    }
}

impl<In: crate::InputType, A> Args<In, A> {
    /// Asks the server for the representation encoded with the codec `C`.
    ///
    /// The call sends `Accept: <C's media type>` instead of the default list
    /// of every declared media type (see [`AcceptDeclared`]). It only
    /// compiles when one of the endpoint's success responses can be sent as
    /// `C`: a plain or [`Json`](crate::Json) body offers
    /// [`codec::Json`](crate::codec::Json), an [`Accepts`](crate::Accepts)
    /// body offers each of its codecs, and a
    /// [`Representations`](crate::Representations) body each entry's.
    ///
    /// The server still has the last word, so the response is decoded by its
    /// `Content-Type` as usual; read a `Representations` entry with
    /// [`Responses::take_representation`](crate::Responses::take_representation).
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{Accepts, Endpoint, Responses, Router, client::Args, codec, response, Input};
    ///
    /// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
    /// struct User {
    ///     name: String,
    /// }
    ///
    /// const GET_USER: Endpoint<Input, response::Ok<Accepts<User, (codec::Json, codec::Form)>>> =
    ///     Endpoint::get("getUser", "/me");
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = Router::new()
    ///     .with(GET_USER.handle(|_req| async { Ok(Responses::new(User { name: "Ferris".into() })) }));
    /// let client = ruse::test::client(router);
    ///
    /// let (reply, parts) = GET_USER
    ///     .call_with_raw(&client, Args::default().accept::<codec::Form>())
    ///     .await
    ///     .unwrap();
    /// assert_eq!(parts.headers["content-type"], "application/x-www-form-urlencoded");
    /// assert_eq!(reply.take::<User, _>().unwrap().name, "Ferris");
    /// # }
    /// ```
    ///
    /// A codec the endpoint doesn't declare fails to compile:
    ///
    /// ```compile_fail
    /// # use ruse::{Endpoint, Responses, Router, client::Args, codec, response, Input};
    /// const PING: Endpoint<Input, response::Ok<String>> = Endpoint::get("ping", "/ping");
    /// # async fn call(client: &ruse::client::Client<ruse::test::RouterTransport>) {
    /// PING.call(client, Args::default().accept::<codec::Text>()).await;
    /// # }
    /// ```
    pub fn accept<C: Codec>(self) -> Args<In, Accept<C>> {
        Args {
            path: self.path,
            query: self.query,
            headers: self.headers,
            payload: self.payload,
            accept: PhantomData,
        }
    }
}

/// The default `Accept` of a call: every media type the endpoint declares.
///
/// When one of the endpoint's success responses can be sent in more than one
/// media type, through [`Accepts`](crate::Accepts) or
/// [`Representations`](crate::Representations), the call sends an
/// `Accept` header listing every media type of its declared responses and
/// errors, in declaration order and without `q` values, so the server's
/// first choice wins. Otherwise it sends no `Accept` header. A header set
/// with [`Client::map_request`](crate::client::Client::map_request) is
/// left alone.
#[derive(Clone, Copy, Debug, Default)]
pub struct AcceptDeclared;

/// The `Accept` of a call that asked for one codec with
/// [`Args::accept`].
pub struct Accept<C>(PhantomData<fn() -> C>);

impl<C> fmt::Debug for Accept<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Accept")
    }
}

/// The `Accept` header a call sends for the endpoint's responses `Out`.
///
/// Implemented for [`AcceptDeclared`] and for [`Accept<C>`](Accept) when a
/// response in `Out` can be sent as `C`. Users never implement it by hand.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` asks for a codec none of the endpoint's success responses declare",
    label = "codec not declared",
    note = "`Args::accept` only takes a codec one of the endpoint's success responses lists, through `Json`, `Accepts` or `Representations`"
)]
pub trait AcceptHeader<Out, I> {
    /// The header value, or `None` to send none.
    fn header(responses: &[ResponseMeta], errors: &[ResponseMeta]) -> Option<HeaderValue>;
}

impl<Out> AcceptHeader<Out, ()> for AcceptDeclared {
    fn header(responses: &[ResponseMeta], errors: &[ResponseMeta]) -> Option<HeaderValue> {
        let negotiates = responses.iter().any(|meta| {
            let body = meta.body();
            meta.has_body() && !body.is_overridden() && body.media().nth(1).is_some()
        });
        if !negotiates {
            return None;
        }
        let mut seen: Vec<&'static str> = Vec::new();
        for meta in responses
            .iter()
            .chain(errors)
            .filter(|meta| meta.has_body())
        {
            for media in meta.body().media() {
                let content_type = media.content_type();
                let essence = codec::essence(content_type);
                if !seen
                    .iter()
                    .any(|other| codec::essence(other).eq_ignore_ascii_case(essence))
                {
                    seen.push(content_type);
                }
            }
        }
        HeaderValue::from_str(&seen.join(", ")).ok()
    }
}

#[diagnostic::do_not_recommend]
impl<Out, C, I> AcceptHeader<Out, I> for Accept<C>
where
    C: Codec,
    Out: DeclaresCodec<C, I>,
{
    fn header(_: &[ResponseMeta], _: &[ResponseMeta]) -> Option<HeaderValue> {
        HeaderValue::from_str(C::MEDIA_TYPE.content_type()).ok()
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
            accept: PhantomData,
        }
    }
}

impl<In: crate::InputType, A> fmt::Debug for Args<In, A> {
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
/// [`Bytes`](crate::Bytes), [`Xml`](crate::Xml), [`Accepts`](crate::Accepts),
/// [`Body`](crate::Body) and a `Multipart` form whose type is `Serialize`.
/// [`NoPayload`] sends no body.
///
/// `MultipartStream` and `OneOf` payloads have no client encoder yet;
/// using them here is a compile error. Users never implement this trait by
/// hand.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "the client can't encode `{Self}` as a request payload",
    label = "no client encoder",
    note = "supported payloads are a plain value (JSON), `Json`, `Form`, `Text`, `Bytes`, `Xml`, `Accepts`, `Body` and `Multipart<T>` where `T: Serialize`",
    note = "`MultipartStream` and `OneOf` payloads have no client encoder yet; send a `Multipart<T>` with the same `T`, or a request through `Transport` directly"
)]
pub trait ClientPayload: PayloadPart + Sealed {
    /// Encodes the handler-side value into a body and its content type.
    ///
    /// The content type is owned when it carries a generated parameter, such
    /// as a multipart form's `boundary`.
    ///
    /// The endpoint's [`Payload::content_type`](crate::Payload::content_type)
    /// override is passed in and wins over the codec's own content type.
    fn encode(
        value: Self::Value,
        content_type: Option<&'static str>,
    ) -> Result<(Body, Option<Cow<'static, str>>), String>;
}

impl Sealed for NoPayload {}

impl ClientPayload for NoPayload {
    fn encode(
        _: Self::Value,
        _: Option<&'static str>,
    ) -> Result<(Body, Option<Cow<'static, str>>), String> {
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
    ) -> Result<(Body, Option<Cow<'static, str>>), String> {
        let bytes = serde_json::to_vec(&value).map_err(|error| error.to_string())?;
        Ok((
            Body::from(bytes),
            Some(Cow::Borrowed(
                content_type.unwrap_or_else(|| codec::Json::MEDIA_TYPE.content_type()),
            )),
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
    ) -> Result<(Body, Option<Cow<'static, str>>), String> {
        let bytes = C::encode(0, value).map_err(|error| error.to_string())?;
        Ok((
            Body::from(bytes),
            Some(Cow::Borrowed(content_type.unwrap_or_else(first_media::<C>))),
        ))
    }
}

impl Sealed for Body {}

impl ClientPayload for Body {
    fn encode(
        value: Self::Value,
        content_type: Option<&'static str>,
    ) -> Result<(Body, Option<Cow<'static, str>>), String> {
        Ok((value, content_type.map(Cow::Borrowed)))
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
