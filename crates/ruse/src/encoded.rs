//! Body types that pick a codec.
//!
//! See [`codec`](crate::codec) for the codecs themselves.

use std::{convert::Infallible, fmt, marker::PhantomData};

use crate::codec;

/// A body of type `T` encoded with the codec `C`.
///
/// It only appears in endpoint types; the handler reads and returns the plain
/// `T`. `C` is a [`Codec`](codec::Codec), or a tuple of up to five of them
/// to accept and produce several content types. Most endpoints use an alias
/// instead: [`Json`], [`Form`], [`Text`], [`Bytes`], `Xml` and
/// [`Accepts`]. Name `Encoded` directly for a codec of your own.
///
/// It has no values, so a handler can't return one by mistake.
///
/// # As a payload
///
/// The request body is buffered, up to [`DEFAULT_MAX_SIZE`](crate::DEFAULT_MAX_SIZE)
/// unless [`Payload::max_size`](crate::Payload::max_size) says otherwise, and
/// decoded with the codec whose media type matches the request's
/// `Content-Type`. The request is answered with:
///
/// - `415 Unsupported Media Type` when no codec matches the `Content-Type`
///   (or it is missing). [`Bytes`] is the exception: without a declared
///   [`content_type`](crate::Payload::content_type) it accepts anything.
/// - `413 Payload Too Large` when the body exceeds its limit.
/// - `400 Bad Request` with a [`DecodeError`](crate::DecodeError) whose
///   location is `body` when the codec fails.
///
/// # As a response
///
/// The handler returns the plain `T` in [`Responses::new`](crate::Responses::new),
/// and it is encoded with the codec the request's `Accept` header prefers.
/// See [`Accepts`] for how one is picked; Ruse never answers `406`.
///
/// # Examples
///
/// A form payload and a text response; neither wrapper appears in the
/// handler:
///
/// ```
/// use ruse::{Encoded, Endpoint, Responses, Router, client::Args, codec, response, Input};
///
/// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// struct Signup {
///     email: String,
/// }
///
/// // The same as `Endpoint<Input<(), (), (), Form<Signup>>, response::Ok<Text>>`.
/// const SHOUT: Endpoint<Input<(), (), (), Encoded<codec::Form, Signup>>, response::Ok<Encoded<codec::Text, String>>> =
///     Endpoint::post("shout", "/shout");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = Router::new().with(SHOUT.handle(|req| async move {
///     let signup: Signup = req.payload;
///     Ok(Responses::new(signup.email.to_uppercase()))
/// }));
///
/// let client = ruse::test::client(router);
/// let signup = Signup { email: "ferris@example.com".into() };
/// let reply = SHOUT.call(&client, Args::new((), (), (), signup)).await.unwrap();
/// assert_eq!(reply.take::<String, _>().unwrap(), "FERRIS@EXAMPLE.COM");
/// # }
/// ```
///
/// A codec of your own is named through `Encoded`; see
/// [`codec::Codec`](codec::Codec) for one.
pub struct Encoded<C, T> {
    never: Infallible,
    _marker: PhantomData<fn() -> (C, T)>,
}

impl<C, T> fmt::Debug for Encoded<C, T> {
    fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.never {}
    }
}

/// An `application/json` body, with [`serde_json`](https://docs.rs/serde_json).
///
/// A body type with no wrapper is JSON too; this spells it out, and it is how
/// a JSON payload is written as an input part in a tuple such as
/// `(Path<UserPath>, Json<UpdateUser>)`. The handler reads and returns the
/// plain `T`.
///
/// The bounds depend on the direction: a payload needs
/// `DeserializeOwned + Type + Send + 'static`, a server response body needs
/// `Serialize + Type + Send + 'static`, and a typed client decoding the
/// response needs `DeserializeOwned + Type + Serialize + Send + 'static`.
/// [`serde_json::Value`](https://docs.rs/serde_json/latest/serde_json/enum.Value)
/// satisfies them when the JSON shape is dynamic; its schema is the
/// unconstrained JSON value schema.
///
/// A payload accepts `application/json` and any `application/*+json`
/// content type, such as `application/merge-patch+json`, and answers `415`
/// for anything else. See [`Encoded`] for the other failure statuses.
///
/// # Examples
///
/// ```
/// use ruse::{Endpoint, Json, Responses, Router, client::Args, response, Input};
///
/// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// struct UserPath {
///     id: u32,
/// }
///
/// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// struct UpdateUser {
///     name: String,
/// }
///
/// #[derive(Debug, PartialEq, serde::Deserialize, serde::Serialize, specta::Type)]
/// struct User {
///     id: u32,
///     name: String,
/// }
///
/// const UPDATE_USER: Endpoint<Input<UserPath, (), (), Json<UpdateUser>>, response::Ok<Json<User>>> =
///     Endpoint::put("updateUser", "/users/:id");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = Router::new().with(UPDATE_USER.handle(|req| async move {
///     let user = User { id: req.path.id, name: req.payload.name };
///     Ok(Responses::new(user))
/// }));
///
/// let client = ruse::test::client(router);
/// let args = Args::new(UserPath { id: 7 }, (), (), UpdateUser { name: "Ferris".into() });
/// let reply = UPDATE_USER.call(&client, args).await.unwrap();
/// assert_eq!(reply.take::<User, _>().unwrap(), User { id: 7, name: "Ferris".into() });
/// # }
/// ```
pub type Json<T> = Encoded<codec::Json, T>;

/// An `application/x-www-form-urlencoded` body, as an HTML `<form>` posts.
///
/// The handler reads and returns the plain `T`. Fields are decoded like a
/// query string: a repeated key fills a `Vec`, an absent list is empty and
/// scalars are parsed from their text. As a response, `T` must serialize to
/// a struct of scalars or lists of scalars. See [`codec::Form`](codec::Form).
///
/// A payload only accepts `application/x-www-form-urlencoded` and answers
/// `415` otherwise; for `multipart/form-data` use
/// [`Multipart`](crate::Multipart). See [`Encoded`] for the other failure
/// statuses.
///
/// # Examples
///
/// ```
/// use ruse::{Body, Endpoint, Form, Responses, Router, Text, response, Input};
///
/// #[derive(serde::Deserialize, specta::Type)]
/// struct Signup {
///     email: String,
///     interests: Vec<String>,
/// }
///
/// const SIGNUP: Endpoint<Input<(), (), (), Form<Signup>>, response::Ok<Text>> = Endpoint::post("signup", "/signup");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = Router::new().with(SIGNUP.handle(|req| async move {
///     let Signup { email, interests } = req.payload;
///     Ok(Responses::new(format!("{email}: {}", interests.join(", "))))
/// }));
///
/// let request = http::Request::post("/signup")
///     .header("content-type", "application/x-www-form-urlencoded")
///     .body(Body::from("email=ferris%40example.com&interests=rust&interests=crabs"))
///     .unwrap();
/// let response = router.handle(request).await;
/// assert_eq!(response.status(), 200);
/// let body = response.into_body().collect().await.unwrap();
/// assert_eq!(body, "ferris@example.com: rust, crabs");
/// # }
/// ```
pub type Form<T> = Encoded<codec::Form, T>;

/// An `application/xml` body, with [`quick-xml`](https://docs.rs/quick-xml).
///
/// The handler reads and returns the plain `T`. A payload accepts
/// `application/xml`, `text/xml` and any `+xml` content type, and answers
/// `415` otherwise. See [`codec::Xml`](codec::Xml) for how fields map to
/// elements and attributes, and [`Encoded`] for the other failure statuses.
///
/// # Feature flags
///
/// Only available with the `xml` feature, which is off by default.
///
/// # Examples
///
/// ```
/// use ruse::{Body, Endpoint, Responses, Router, Xml, response, Input};
///
/// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// #[serde(rename = "user")]
/// struct User {
///     #[serde(rename = "@id")]
///     id: u32,
///     name: String,
/// }
///
/// const ECHO_USER: Endpoint<Input<(), (), (), Xml<User>>, response::Ok<Xml<User>>> =
///     Endpoint::post("echoUser", "/users/echo");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router =
///     Router::new().with(ECHO_USER.handle(|req| async move { Ok(Responses::new(req.payload)) }));
///
/// let request = http::Request::post("/users/echo")
///     .header("content-type", "text/xml")
///     .body(Body::from(r#"<user id="7"><name>Ferris</name></user>"#))
///     .unwrap();
/// let response = router.handle(request).await;
/// assert_eq!(response.headers()["content-type"], "application/xml");
/// let body = response.into_body().collect().await.unwrap();
/// assert_eq!(body, r#"<user id="7"><name>Ferris</name></user>"#);
/// # }
/// ```
#[cfg(feature = "xml")]
#[cfg_attr(docsrs, doc(cfg(feature = "xml")))]
pub type Xml<T> = Encoded<codec::Xml, T>;

/// An `application/yaml` body, with [`serde-saphyr`](https://docs.rs/serde-saphyr).
///
/// The handler reads and returns the plain `T`. A payload accepts
/// `application/yaml`, the older `application/x-yaml`, `text/yaml` and
/// `text/x-yaml`, and any `+yaml` content type, and answers `415`
/// otherwise. See [`codec::Yaml`](codec::Yaml) for the decoding budget, and
/// [`Encoded`] for the other failure statuses.
///
/// To serve the same resource as JSON and YAML, list both codecs with
/// [`Accepts`], or use [`Representations`](crate::Representations) when the
/// YAML is a different shape.
///
/// # Feature flags
///
/// Only available with the `yaml` feature, which is off by default.
///
/// # Examples
///
/// ```
/// use ruse::{Body, Endpoint, Responses, Router, Yaml, response, Input};
///
/// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// struct Config {
///     name: String,
///     replicas: u32,
/// }
///
/// const ECHO_CONFIG: Endpoint<Input<(), (), (), Yaml<Config>>, response::Ok<Yaml<Config>>> =
///     Endpoint::post("echoConfig", "/config/echo");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router =
///     Router::new().with(ECHO_CONFIG.handle(|req| async move { Ok(Responses::new(req.payload)) }));
///
/// let request = http::Request::post("/config/echo")
///     .header("content-type", "application/x-yaml")
///     .body(Body::from("name: api\nreplicas: 3\n"))
///     .unwrap();
/// let response = router.handle(request).await;
/// assert_eq!(response.headers()["content-type"], "application/yaml");
/// let body = response.into_body().collect().await.unwrap();
/// assert_eq!(body, "name: api\nreplicas: 3\n");
/// # }
/// ```
#[cfg(feature = "yaml")]
#[cfg_attr(docsrs, doc(cfg(feature = "yaml")))]
pub type Yaml<T> = Encoded<codec::Yaml, T>;

/// A `text/plain; charset=utf-8` body.
///
/// The handler reads and returns a `String` unless `T` says otherwise: a
/// payload decodes into any `T: From<String>`, and a response encodes any
/// `T: Into<String>`, such as `&'static str`. A request body that isn't
/// UTF-8 is a `400`. A payload accepts `text/plain` with any parameters and
/// answers `415` otherwise.
///
/// A response can carry another text content type through
/// [`Response::content_type`](crate::Response::content_type), such as
/// `text/csv` or `text/html`.
///
/// # Examples
///
/// ```
/// use ruse::{Endpoint, Response, Responses, Router, Text, response, Input};
///
/// const EXPORT: Endpoint<Input, response::Ok<Text<&'static str>>> =
///     Endpoint::get("export", "/export.csv").responses(Response::new().content_type("text/csv"));
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router =
///     Router::new().with(EXPORT.handle(|_req| async { Ok(Responses::new("email\nferris@example.com\n")) }));
///
/// let request = http::Request::get("/export.csv").body(ruse::Body::empty()).unwrap();
/// let response = router.handle(request).await;
/// assert_eq!(response.headers()["content-type"], "text/csv");
/// let body = response.into_body().collect().await.unwrap();
/// assert_eq!(body, "email\nferris@example.com\n");
/// # }
/// ```
pub type Text<T = String> = Encoded<codec::Text, T>;

/// A buffered `application/octet-stream` body, sent as it is.
///
/// The handler reads and returns [`bytes::Bytes`] unless `T` says
/// otherwise; any `T: Into<bytes::Bytes>` is sent without copying, and a
/// payload decodes into any `T: From<bytes::Bytes>`, such as `Vec<u8>`.
/// For bodies too large to buffer, use [`Body`](crate::Body).
///
/// A payload accepts any `Content-Type` unless the endpoint sets one with
/// [`Payload::content_type`](crate::Payload::content_type). It is still
/// limited to [`DEFAULT_MAX_SIZE`](crate::DEFAULT_MAX_SIZE) by default and
/// answers `413` above it.
///
/// # Examples
///
/// ```
/// use ruse::{Body, Bytes, Endpoint, Responses, Router, response, Input};
///
/// const CHECKSUM: Endpoint<Input<(), (), (), Bytes>, response::Ok<u32>> = Endpoint::post("checksum", "/checksum");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = Router::new().with(CHECKSUM.handle(|req| async move {
///     let sum = req.payload.iter().map(|byte| u32::from(*byte)).sum::<u32>();
///     Ok(Responses::new(sum))
/// }));
///
/// let request = http::Request::post("/checksum").body(Body::from(vec![1, 2, 3])).unwrap();
/// let response = router.handle(request).await;
/// assert_eq!(response.into_body().collect().await.unwrap(), "6");
/// # }
/// ```
pub type Bytes<T = bytes::Bytes> = Encoded<codec::Binary, T>;

/// One type accepted and sent as several content types.
///
/// `C` is a tuple of two to five [codecs](crate::codec), in preference
/// order. The handler reads and returns the plain `T`.
///
/// A payload is decoded with the codec matching the request's
/// `Content-Type`, and answers `415` when none does.
///
/// A response is encoded with the codec the request's `Accept` header
/// prefers: the highest `q` value that matches, ties going to the earlier
/// codec. With no usable `Accept` header, or when nothing matches, the first
/// codec is used, so Ruse never answers `406 Not Acceptable`. The response
/// gets `Vary: Accept`. A typed client asks for one codec with
/// [`Args::accept`](crate::client::Args::accept).
///
/// Every codec encodes the same `T`. When the representations need
/// different types, such as a full JSON value and a pruned YAML projection,
/// use [`Representations`](crate::Representations).
///
/// # Examples
///
/// ```
/// use ruse::{Accepts, Body, Endpoint, Responses, Router, codec, response, Input};
///
/// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// struct Signup {
///     email: String,
/// }
///
/// // A browser posts a form; API clients send JSON. Either can ask for either back.
/// const SIGNUP: Endpoint<
///     Input<(), (), (), Accepts<Signup, (codec::Form, codec::Json)>>,
///     response::Created<Accepts<Signup, (codec::Json, codec::Form)>>,
/// > = Endpoint::post("signup", "/signup");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = Router::new().with(SIGNUP.handle(|req| async move {
///     let signup: Signup = req.payload;
///     Ok(Responses::new(signup))
/// }));
///
/// let request = http::Request::post("/signup")
///     .header("content-type", "application/x-www-form-urlencoded")
///     .header("accept", "application/x-www-form-urlencoded, application/json;q=0.5")
///     .body(Body::from("email=ferris%40example.com"))
///     .unwrap();
/// let response = router.handle(request).await;
/// assert_eq!(response.status(), 201);
/// assert_eq!(response.headers()["content-type"], "application/x-www-form-urlencoded");
/// assert_eq!(response.headers()["vary"], "accept");
/// assert_eq!(response.into_body().collect().await.unwrap(), "email=ferris%40example.com");
///
/// // No `Accept` header: the first codec, JSON.
/// let request = http::Request::post("/signup")
///     .header("content-type", "application/json")
///     .body(Body::from(r#"{"email":"ferris@example.com"}"#))
///     .unwrap();
/// let response = router.handle(request).await;
/// assert_eq!(response.headers()["content-type"], "application/json");
///
/// // Neither codec matches the `Content-Type`.
/// let request = http::Request::post("/signup")
///     .header("content-type", "text/plain")
///     .body(Body::from("ferris@example.com"))
///     .unwrap();
/// assert_eq!(router.handle(request).await.status(), 415);
/// # }
/// ```
pub type Accepts<T, C> = Encoded<C, T>;
