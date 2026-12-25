//! Body encodings.
//!
//! A codec turns a value into bytes and back for one content type. Payloads
//! and responses pick theirs with the wrappers at the crate root:
//! [`Json`](crate::Json), [`Form`](crate::Form), [`Text`](crate::Text),
//! [`Bytes`](crate::Bytes), `Xml` with the `xml` feature, `Yaml` with the
//! `yaml` feature, and
//! [`Accepts`](crate::Accepts) for several at once. A body type with no
//! wrapper is JSON.
//!
//! The wrappers only exist in the endpoint's type. The handler reads and
//! returns the plain value, so a `Form<CreateUser>` payload arrives as a
//! `CreateUser` and a `response::Ok<Xml<User>>` is answered with a `User`.
//!
//! | Codec | Content type | Wrapper | Feature |
//! |---|---|---|---|
//! | [`Json`] | `application/json` | [`Json<T>`](crate::Json), or no wrapper | |
//! | [`Form`] | `application/x-www-form-urlencoded` | [`Form<T>`](crate::Form) | |
//! | [`Text`] | `text/plain; charset=utf-8` | [`Text<T>`](crate::Text) | |
//! | [`Binary`] | `application/octet-stream` | [`Bytes<T>`](crate::Bytes) | |
//! | `Xml` | `application/xml` | `Xml<T>` | `xml` |
//! | `Yaml` | `application/yaml` | `Yaml<T>` | `yaml` |
//!
//! A payload's codec is picked by the request's `Content-Type`, and a
//! request no codec matches is answered with `415 Unsupported Media Type`.
//! A response's codec is picked by the request's `Accept` header, falling
//! back to the first codec, so Ruse never answers `406 Not Acceptable`. A
//! payload that fails to decode is answered with `400 Bad Request` and a
//! [`DecodeError`].
//!
//! Implement [`Codec`], [`Encoder`] and [`Decoder`] to add your own, then use
//! it as [`Encoded<YourCodec, T>`](crate::Encoded); [`Codec`] has an example.
//! Codecs also encode [`WebSocket`](crate::ws::WebSocket) messages.

mod pairs;

use std::fmt;

use bytes::{Bytes, BytesMut};
use http::HeaderValue;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use specta::Type;

use crate::{
    body::BoxError,
    meta::{Format, MediaType, Schema},
};

#[cfg(feature = "multipart")]
pub(crate) use pairs::Strings;
pub(crate) use pairs::{
    cookie_decode, from_headers, from_headers_with_fields, from_pairs, from_pairs_iter,
    from_query_with, from_single_pair, header_fields, header_pairs, parse_query, path_decode_cow,
    try_header_pairs,
};

/// Where a request part failed to decode.
///
/// It is serialized lowercase (`"path"`, `"query"`, `"headers"`,
/// `"body"`) as the `location` of a [`DecodeError`], and its
/// [`Display`](fmt::Display) is the same word.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "lowercase")]
pub enum DecodeLocation {
    /// The path parameters.
    Path,
    /// The query string.
    Query,
    /// The typed request headers.
    Headers,
    /// The request body.
    Body,
}

impl fmt::Display for DecodeLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Path => "path",
            Self::Query => "query",
            Self::Headers => "headers",
            Self::Body => "body",
        })
    }
}

/// A request that could not be decoded.
///
/// It is sent as a `400 Bad Request` JSON body, with `location` naming the
/// part that failed: `{"message": "...", "location": "query"}`. The path,
/// query and headers are decoded before the payload, so a bad path or query
/// is reported without reading the body.
///
/// An endpoint, group or router can send its own type instead with
/// [`Endpoint::on_decode_error`](crate::Endpoint::on_decode_error). A client
/// call reports the default body as
/// [`ClientError::DecodeFailed`](crate::client::ClientError::DecodeFailed).
///
/// # Examples
///
/// ```
/// use ruse::{Body, DecodeError, DecodeLocation, Endpoint, Json, Responses, Router, response, Input};
///
/// #[derive(serde::Deserialize, specta::Type)]
/// struct CreateUser {
///     name: String,
/// }
///
/// const CREATE_USER: Endpoint<Input<(), (), (), Json<CreateUser>>, response::Created> =
///     Endpoint::post("createUser", "/users");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router =
///     Router::new().with(CREATE_USER.handle(|_req| async { Ok(Responses::new(())) }));
///
/// let request = http::Request::post("/users")
///     .header("content-type", "application/json")
///     .body(Body::from(r#"{"nmae":"Ferris"}"#))
///     .unwrap();
/// let response = router.handle(request).await;
/// assert_eq!(response.status(), 400);
///
/// let body = response.into_body().collect().await.unwrap();
/// let error: DecodeError = serde_json::from_slice(&body).unwrap();
/// assert_eq!(error.location, DecodeLocation::Body);
/// assert!(error.message.contains("missing field `name`"));
/// # }
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecodeError {
    /// What went wrong, as the decoder reported it.
    pub message: String,
    /// The part of the request that failed.
    pub location: DecodeLocation,
}

impl DecodeError {
    pub(crate) fn new(location: DecodeLocation, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            location,
        }
    }
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "failed to decode {}: {}", self.location, self.message)
    }
}

impl std::error::Error for DecodeError {}

/// A content type and the rules for turning values into it.
///
/// Implement it on a marker type, together with [`Encoder`] for responses
/// and [`Decoder`] for payloads, then name it in an endpoint as
/// [`Encoded<YourCodec, T>`](crate::Encoded), or in a tuple of codecs with
/// [`Accepts`](crate::Accepts). A typed client decoding the response needs
/// both [`Encoder`] and [`Decoder`].
///
/// # Examples
///
/// A `text/csv` codec for rows of strings:
///
/// ```
/// use ruse::{
///     BoxError, Encoded, Endpoint, MediaType, Responses, Router, bytes::Bytes, client::Args, codec::{Codec, Decoder, Encoder}, response, Input,
/// };
///
/// struct Csv;
///
/// impl Codec for Csv {
///     const MEDIA_TYPE: MediaType = MediaType::new("text/csv", ruse::Format::Text);
/// }
///
/// impl Encoder<Vec<Vec<String>>> for Csv {
///     fn encode(rows: Vec<Vec<String>>) -> Result<Bytes, BoxError> {
///         let lines = rows.iter().map(|row| row.join(",") + "\n").collect::<String>();
///         Ok(Bytes::from(lines))
///     }
/// }
///
/// impl Decoder<Vec<Vec<String>>> for Csv {
///     fn decode(body: Bytes) -> Result<Vec<Vec<String>>, String> {
///         let text = std::str::from_utf8(&body).map_err(|error| error.to_string())?;
///         Ok(text.lines().map(|line| line.split(',').map(str::to_owned).collect()).collect())
///     }
/// }
///
/// const EXPORT: Endpoint<Input, response::Ok<Encoded<Csv, Vec<Vec<String>>>>> =
///     Endpoint::get("export", "/export.csv");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = Router::new().with(EXPORT.handle(|_req| async {
///     Ok(Responses::new(vec![vec!["id".to_owned(), "name".to_owned()], vec!["1".to_owned(), "Ferris".to_owned()]]))
/// }));
///
/// let client = ruse::test::client(router);
/// let reply = EXPORT.call(&client, Args::default()).await.unwrap();
/// let rows = reply.take::<Vec<Vec<String>>, _>().unwrap();
/// assert_eq!(rows[1], ["1", "Ferris"]);
/// # }
/// ```
pub trait Codec: Send + 'static {
    /// The content type the codec produces and accepts.
    ///
    /// A request matches it when the essence (the part before `;`) is the
    /// same, ignoring case. `application/json` also accepts any
    /// `application/*+json`, and `application/xml` accepts `text/xml` and
    /// any `+xml`.
    ///
    /// Its [`Format`] tells exporters how the bytes relate to
    /// the schema, and picks text or binary frames for a
    /// [`WebSocket`](crate::ws::WebSocket).
    const MEDIA_TYPE: MediaType;
}

/// Encodes values of type `T`.
///
/// Used for response bodies, client payloads and outgoing
/// [`WebSocket`](crate::ws::WebSocket) messages. See [`Codec`] for an
/// example.
pub trait Encoder<T>: Codec {
    /// Encodes `value` into the response body.
    ///
    /// # Errors
    ///
    /// Returns an error when `value` can't be represented. On the server
    /// the response then fails with `500 Internal Server Error`.
    fn encode(value: T) -> Result<Bytes, BoxError>;
}

/// Decodes values of type `T`.
///
/// Used for request payloads, client responses and incoming
/// [`WebSocket`](crate::ws::WebSocket) messages. See [`Codec`] for an
/// example.
pub trait Decoder<T>: Codec {
    /// Decodes a buffered request body.
    ///
    /// # Errors
    ///
    /// Returns a message when `body` isn't a valid `T`. The message is sent
    /// back in the `400` response's [`DecodeError`].
    fn decode(body: Bytes) -> Result<T, String>;
}

/// One codec or a tuple of two to five codecs, as an
/// [`Encoded`](crate::Encoded) body's first parameter. Users never implement
/// it by hand: every [`Codec`] and every tuple of them is one.
#[doc(hidden)]
pub trait Codecs: Send + 'static {
    /// Every codec's media type, in order.
    const MEDIA: &'static [MediaType];
}

/// Encodes `T` with the codec at an index of a [`Codecs`].
#[doc(hidden)]
pub trait EncodeSet<T>: Codecs {
    /// Encodes `value` with the codec at `index`.
    fn encode(index: usize, value: T) -> Result<Bytes, BoxError>;
}

/// Decodes `T` with the codec at an index of a [`Codecs`].
#[doc(hidden)]
pub trait DecodeSet<T>: Codecs {
    /// Decodes `body` with the codec at `index`.
    fn decode(index: usize, body: Bytes) -> Result<T, String>;
}

impl<C: Codec> Codecs for C {
    const MEDIA: &'static [MediaType] = &[C::MEDIA_TYPE];
}

impl<T, C: Encoder<T>> EncodeSet<T> for C {
    fn encode(_: usize, value: T) -> Result<Bytes, BoxError> {
        C::encode(value)
    }
}

impl<T, C: Decoder<T>> DecodeSet<T> for C {
    fn decode(_: usize, body: Bytes) -> Result<T, String> {
        C::decode(body)
    }
}

macro_rules! codec_tuples {
    ($(($($codec:ident $index:tt),+);)+) => {$(
        impl<$($codec: Codec),+> Codecs for ($($codec,)+) {
            const MEDIA: &'static [MediaType] = &[$($codec::MEDIA_TYPE),+];
        }

        impl<T, $($codec: Encoder<T>),+> EncodeSet<T> for ($($codec,)+) {
            fn encode(index: usize, value: T) -> Result<Bytes, BoxError> {
                match index {
                    $($index => $codec::encode(value),)+
                    _ => Err("no codec at this index".into()),
                }
            }
        }

        impl<T, $($codec: Decoder<T>),+> DecodeSet<T> for ($($codec,)+) {
            fn decode(index: usize, body: Bytes) -> Result<T, String> {
                match index {
                    $($index => $codec::decode(body),)+
                    _ => Err("no codec at this index".into()),
                }
            }
        }
    )+};
}

codec_tuples! {
    (A 0, B 1);
    (A 0, B 1, C 2);
    (A 0, B 1, C 2, D 3);
    (A 0, B 1, C 2, D 3, E 4);
}

/// `application/json`, with [`serde_json`](https://docs.rs/serde_json).
///
/// Encodes any `T: Serialize` and decodes any `T: DeserializeOwned`. A
/// payload also accepts `application/*+json` content types. It is the codec
/// of a body type with no wrapper and of [`Json<T>`](crate::Json).
///
/// ```
/// use ruse::codec::{Decoder, Encoder, Json};
///
/// let bytes = <Json as Encoder<_>>::encode(vec![1, 2]).unwrap();
/// assert_eq!(bytes, "[1,2]");
/// let numbers: Vec<u8> = <Json as Decoder<_>>::decode(bytes).unwrap();
/// assert_eq!(numbers, [1, 2]);
/// ```
#[derive(Clone, Copy, Debug)]
pub struct Json;

impl Codec for Json {
    const MEDIA_TYPE: MediaType = MediaType::new("application/json", Format::Structured);
}

impl<T: Serialize> Encoder<T> for Json {
    fn encode(value: T) -> Result<Bytes, BoxError> {
        to_json(&value)
    }
}

impl<T: DeserializeOwned> Decoder<T> for Json {
    fn decode(body: Bytes) -> Result<T, String> {
        serde_json::from_slice(&body).map_err(|error| error.to_string())
    }
}

/// Serializes `value` as JSON into a single buffer.
///
/// Each thread keeps a tail of a slab buffer and splits completed slices off
/// it, so a response's bytes are written in place instead of copied. A
/// re-entrant call (from a `Serialize` impl that somehow encodes another
/// response) falls back to its own buffer.
pub(crate) fn to_json<T: Serialize + ?Sized>(value: &T) -> Result<Bytes, BoxError> {
    const SLAB: usize = 512;
    const MAX_RETAINED: usize = 16 * 1024;
    std::thread_local! {
        static BUFFER: std::cell::RefCell<BytesMut> =
            std::cell::RefCell::new(BytesMut::new());
    }
    BUFFER.with(|cell| {
        let Ok(mut buffer) = cell.try_borrow_mut() else {
            let mut buffer = BytesMut::with_capacity(128);
            serde_json::to_writer(Writer(&mut buffer), value)?;
            return Ok(buffer.freeze());
        };
        if buffer.capacity() == 0 {
            *buffer = BytesMut::with_capacity(SLAB);
        }
        if let Err(error) = serde_json::to_writer(Writer(&mut buffer), value) {
            buffer.truncate(0);
            if buffer.capacity() > MAX_RETAINED {
                *buffer = BytesMut::with_capacity(SLAB);
            }
            return Err(error.into());
        }
        let written = buffer.len();
        let bytes = buffer.split_to(written).freeze();
        if buffer.capacity() > MAX_RETAINED {
            *buffer = BytesMut::with_capacity(SLAB);
        }
        Ok(bytes)
    })
}

/// Writes serialized bytes straight into a slab buffer.
struct Writer<'a>(&'a mut BytesMut);

impl std::io::Write for Writer<'_> {
    #[inline]
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    #[inline]
    fn write_all(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.0.extend_from_slice(bytes);
        Ok(())
    }

    #[inline]
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// `application/x-www-form-urlencoded`.
///
/// Decoding follows the same rules as the query string: a repeated key fills
/// a `Vec`, an absent list is empty, and scalars are parsed from their text.
/// Encoding needs a struct of scalars or lists of scalars: a list is sent as
/// a repeated key and `None` as no key, and a nested struct fails to encode.
/// It is the codec of [`Form<T>`](crate::Form).
///
/// ```
/// use ruse::codec::{Decoder, Encoder, Form};
///
/// #[derive(Debug, PartialEq, serde::Deserialize, serde::Serialize, specta::Type)]
/// struct Search {
///     q: String,
///     tag: Vec<String>,
///     page: Option<u32>,
/// }
///
/// let search = Search { q: "red crab".into(), tag: vec!["rust".into(), "sea".into()], page: None };
/// let bytes = <Form as Encoder<_>>::encode(&search).unwrap();
/// assert_eq!(bytes, "q=red+crab&tag=rust&tag=sea");
/// let decoded: Search = <Form as Decoder<_>>::decode(bytes).unwrap();
/// assert_eq!(decoded, search);
/// ```
#[derive(Clone, Copy, Debug)]
pub struct Form;

impl Codec for Form {
    const MEDIA_TYPE: MediaType =
        MediaType::new("application/x-www-form-urlencoded", Format::Structured);
}

impl<T: Serialize> Encoder<T> for Form {
    fn encode(value: T) -> Result<Bytes, BoxError> {
        let serde_json::Value::Object(fields) = serde_json::to_value(&value)? else {
            return Err("a form body must serialize to a struct or map".into());
        };
        let mut out = String::new();
        for (name, value) in &fields {
            let values = match value {
                serde_json::Value::Array(values) => values.iter().collect::<Vec<_>>(),
                serde_json::Value::Null => continue,
                value => vec![value],
            };
            for value in values {
                let value = match value {
                    serde_json::Value::String(value) => value.clone(),
                    serde_json::Value::Number(value) => value.to_string(),
                    serde_json::Value::Bool(value) => value.to_string(),
                    serde_json::Value::Null => continue,
                    _ => return Err(format!("the form field `{name}` is not a scalar").into()),
                };
                if !out.is_empty() {
                    out.push('&');
                }
                form_encode(name, &mut out);
                out.push('=');
                form_encode(&value, &mut out);
            }
        }
        Ok(Bytes::from(out))
    }
}

impl<T: DeserializeOwned + Type + 'static> Decoder<T> for Form {
    fn decode(body: Bytes) -> Result<T, String> {
        let body = std::str::from_utf8(&body).map_err(|error| error.to_string())?;
        from_pairs(parse_query(body), Some(Schema::of::<T>()))
    }
}

/// Percent-encodes `value` for a form, with spaces as `+`.
pub(crate) fn form_encode(value: &str, out: &mut String) {
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'*' => {
                out.push(char::from(byte));
            }
            b' ' => out.push('+'),
            byte => {
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                out.push('%');
                out.push(char::from(HEX[usize::from(byte >> 4)]));
                out.push(char::from(HEX[usize::from(byte & 0xf)]));
            }
        }
    }
}

/// `text/plain; charset=utf-8`.
///
/// Encodes anything that converts into a `String` and decodes into anything
/// that converts from one. The request body must be UTF-8. It is the codec
/// of [`Text<T>`](crate::Text).
///
/// ```
/// use ruse::codec::{Decoder, Text};
///
/// let text: String = <Text as Decoder<_>>::decode("hello".into()).unwrap();
/// assert_eq!(text, "hello");
/// assert!(<Text as Decoder<String>>::decode(vec![0xff].into()).is_err());
/// ```
#[derive(Clone, Copy, Debug)]
pub struct Text;

impl Codec for Text {
    const MEDIA_TYPE: MediaType = MediaType::new("text/plain; charset=utf-8", Format::Text);
}

impl<T: Into<String>> Encoder<T> for Text {
    fn encode(value: T) -> Result<Bytes, BoxError> {
        Ok(Bytes::from(value.into()))
    }
}

impl<T: From<String>> Decoder<T> for Text {
    fn decode(body: Bytes) -> Result<T, String> {
        String::from_utf8(Vec::from(body))
            .map(T::from)
            .map_err(|error| error.to_string())
    }
}

/// `application/octet-stream`: the bytes as they are.
///
/// Encodes anything that converts into [`bytes::Bytes`] without copying,
/// such as `Vec<u8>`, `String` or `&'static [u8]`, and decodes into anything
/// that converts from it.
///
/// A binary payload accepts any request content type unless the declaration
/// sets one with [`Payload::content_type`](crate::Payload::content_type). It
/// is the codec of [`Bytes<T>`](crate::Bytes).
#[derive(Clone, Copy, Debug)]
pub struct Binary;

impl Codec for Binary {
    const MEDIA_TYPE: MediaType = MediaType::new("application/octet-stream", Format::Binary);
}

impl<T: Into<Bytes>> Encoder<T> for Binary {
    fn encode(value: T) -> Result<Bytes, BoxError> {
        Ok(value.into())
    }
}

impl<T: From<Bytes>> Decoder<T> for Binary {
    fn decode(body: Bytes) -> Result<T, String> {
        Ok(T::from(body))
    }
}

/// `application/xml`, with [`quick-xml`](https://docs.rs/quick-xml)'s serde
/// support.
///
/// The root element is named after the type. Attributes and text content
/// follow `quick-xml`'s conventions: rename a field `@name` to make it an
/// attribute and `$text` to make it the element's text. A payload also
/// accepts `text/xml` and any `+xml` content type. It is the codec of
/// [`Xml<T>`](crate::Xml).
///
/// # Feature flags
///
/// Only available with the `xml` feature, which is off by default.
///
/// ```
/// use ruse::codec::{Encoder, Xml};
///
/// #[derive(serde::Serialize)]
/// #[serde(rename = "user")]
/// struct User {
///     #[serde(rename = "@id")]
///     id: u32,
///     #[serde(rename = "$text")]
///     name: String,
/// }
///
/// let bytes = <Xml as Encoder<_>>::encode(User { id: 7, name: "Ferris".into() }).unwrap();
/// assert_eq!(bytes, r#"<user id="7">Ferris</user>"#);
/// ```
#[cfg(feature = "xml")]
#[cfg_attr(docsrs, doc(cfg(feature = "xml")))]
#[derive(Clone, Copy, Debug)]
pub struct Xml;

#[cfg(feature = "xml")]
impl Codec for Xml {
    const MEDIA_TYPE: MediaType = MediaType::new("application/xml", Format::Structured);
}

#[cfg(feature = "xml")]
impl<T: Serialize> Encoder<T> for Xml {
    fn encode(value: T) -> Result<Bytes, BoxError> {
        Ok(Bytes::from(quick_xml::se::to_string(&value)?))
    }
}

#[cfg(feature = "xml")]
impl<T: DeserializeOwned> Decoder<T> for Xml {
    fn decode(body: Bytes) -> Result<T, String> {
        quick_xml::de::from_reader(body.as_ref()).map_err(|error| error.to_string())
    }
}

/// `application/yaml`, with [`serde-saphyr`](https://docs.rs/serde-saphyr).
///
/// Encodes any `T: Serialize` as a single YAML document and decodes any
/// `T: DeserializeOwned`. A payload also accepts the older
/// `application/x-yaml`, `text/yaml` and `text/x-yaml` content types, and
/// any `+yaml` suffix. Decoding runs under `serde-saphyr`'s default
/// budget, which caps nesting depth and alias expansion, so a small request
/// body can't expand into a large value. It is the codec of
/// [`Yaml<T>`](crate::Yaml).
///
/// # Feature flags
///
/// Only available with the `yaml` feature, which is off by default.
///
/// ```
/// use ruse::codec::{Decoder, Encoder, Yaml};
///
/// #[derive(Debug, PartialEq, serde::Deserialize, serde::Serialize)]
/// struct Config {
///     name: String,
///     replicas: u32,
/// }
///
/// let config = Config { name: "api".into(), replicas: 3 };
/// let bytes = <Yaml as Encoder<_>>::encode(&config).unwrap();
/// assert_eq!(bytes, "name: api\nreplicas: 3\n");
/// let decoded: Config = <Yaml as Decoder<_>>::decode(bytes).unwrap();
/// assert_eq!(decoded, config);
/// ```
#[cfg(feature = "yaml")]
#[cfg_attr(docsrs, doc(cfg(feature = "yaml")))]
#[derive(Clone, Copy, Debug)]
pub struct Yaml;

#[cfg(feature = "yaml")]
impl Codec for Yaml {
    const MEDIA_TYPE: MediaType = MediaType::new("application/yaml", Format::Structured);
}

#[cfg(feature = "yaml")]
impl<T: Serialize> Encoder<T> for Yaml {
    fn encode(value: T) -> Result<Bytes, BoxError> {
        Ok(Bytes::from(serde_saphyr::to_string(&value)?))
    }
}

#[cfg(feature = "yaml")]
impl<T: DeserializeOwned> Decoder<T> for Yaml {
    fn decode(body: Bytes) -> Result<T, String> {
        serde_saphyr::from_slice(&body).map_err(|error| error.to_string())
    }
}

/// The part of a content type before its parameters, trimmed.
#[inline]
pub(crate) fn essence(content_type: &str) -> &str {
    match content_type.find(';') {
        Some(index) => content_type[..index].trim(),
        None => content_type.trim(),
    }
}

/// Whether a request's content type matches a declared one.
#[inline]
pub(crate) fn media_matches(declared: &str, actual: &str) -> bool {
    if declared.as_bytes() == actual.as_bytes() || declared.eq_ignore_ascii_case(actual) {
        return true;
    }
    let declared = essence(declared);
    let actual = essence(actual);
    if declared.eq_ignore_ascii_case(actual) {
        return true;
    }
    let suffix = |suffix: &str| {
        actual.len() > suffix.len()
            && actual
                .get(actual.len() - suffix.len()..)
                .is_some_and(|end| end.eq_ignore_ascii_case(suffix))
    };
    if declared.eq_ignore_ascii_case("application/json") {
        return actual.starts_with("application/") && suffix("+json");
    }
    if declared.eq_ignore_ascii_case("application/xml") {
        return actual.eq_ignore_ascii_case("text/xml") || suffix("+xml");
    }
    if declared.eq_ignore_ascii_case("application/yaml") {
        return ["application/x-yaml", "text/yaml", "text/x-yaml"]
            .iter()
            .any(|alias| actual.eq_ignore_ascii_case(alias))
            || suffix("+yaml");
    }
    false
}

/// Picks the media type a response is encoded with from the request's
/// `Accept` header.
///
/// Each media type takes the `q` value of the most specific range that
/// matches it (`text/plain` over `text/*` over `*/*`, as RFC 9110 says), the
/// highest-quality media type wins, and ties go to the earlier declaration.
/// Without a usable `Accept` header, or when nothing matches, the first
/// media type is used: Ruse never answers `406`.
pub(crate) fn negotiate(
    media: impl Iterator<Item = MediaType>,
    accept: Option<&HeaderValue>,
) -> usize {
    let Some(accept) = accept.and_then(|accept| accept.to_str().ok()) else {
        return 0;
    };
    let mut best: Option<(u16, usize)> = None;
    for (index, media) in media.enumerate() {
        let declared = essence(media.content_type());
        let quality = accept
            .split(',')
            .filter_map(|range| {
                let mut parts = range.split(';');
                let range = parts.next()?.trim();
                let quality = parts
                    .find_map(|parameter| parameter.trim().strip_prefix("q="))
                    .map_or(1000, parse_quality);
                accept_specificity(range, declared).map(|specificity| (specificity, quality))
            })
            .max()
            .map(|(_, quality)| quality);
        if let Some(quality) = quality
            && quality > 0
            && best.is_none_or(|(best, _)| quality > best)
        {
            best = Some((quality, index));
        }
    }
    best.map_or(0, |(_, index)| index)
}

/// How specifically an `Accept` range matches a declared media type: `2`
/// for the type itself (or a structured suffix of it), `1` for `type/*` and
/// `0` for `*/*`, or `None` when it doesn't match.
fn accept_specificity(range: &str, declared: &str) -> Option<u8> {
    if range == "*/*" {
        return Some(0);
    }
    if let Some(kind) = range.strip_suffix("/*") {
        return declared
            .split('/')
            .next()
            .is_some_and(|declared| declared.eq_ignore_ascii_case(kind))
            .then_some(1);
    }
    media_matches(declared, range).then_some(2)
}

/// Parses a `q` value into thousandths.
fn parse_quality(value: &str) -> u16 {
    let value = value.trim();
    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    let whole = match whole {
        "1" => 1000,
        "0" => 0,
        _ => return 0,
    };
    let fraction = fraction
        .bytes()
        .chain(std::iter::repeat(b'0'))
        .take(3)
        .try_fold(0u16, |total, digit| {
            digit
                .is_ascii_digit()
                .then(|| total * 10 + u16::from(digit - b'0'))
        })
        .unwrap_or(0);
    (whole + fraction).min(1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    const JSON: MediaType = MediaType::new("application/json", Format::Structured);
    const XML: MediaType = MediaType::new("application/xml", Format::Structured);

    fn pick(accept: &str) -> usize {
        negotiate(
            [JSON, XML].into_iter(),
            Some(&HeaderValue::from_str(accept).unwrap()),
        )
    }

    #[test]
    fn negotiates_by_quality_and_order() {
        assert_eq!(pick("application/xml"), 1);
        assert_eq!(pick("application/json, application/xml"), 0);
        assert_eq!(pick("application/json;q=0.5, application/xml"), 1);
        assert_eq!(pick("text/*, application/*;q=0.1"), 0);
        assert_eq!(pick("text/xml"), 1);
        assert_eq!(pick("image/png"), 0);
        assert_eq!(pick("application/xml;q=0"), 0);
        // The most specific range sets a media type's quality.
        assert_eq!(pick("*/*, application/json;q=0"), 1);
        assert_eq!(pick("application/*;q=0.2, application/xml;q=0.5, */*"), 1);
    }

    #[test]
    fn matches_structured_suffixes() {
        assert!(media_matches(
            "application/json",
            "application/problem+json; charset=utf-8"
        ));
        assert!(media_matches("application/xml", "application/atom+xml"));
        assert!(media_matches("application/yaml", "application/x-yaml"));
        assert!(media_matches(
            "application/yaml",
            "text/yaml; charset=utf-8"
        ));
        assert!(media_matches(
            "application/yaml",
            "application/openapi+yaml"
        ));
        assert!(!media_matches("application/yaml", "application/json"));
        assert!(!media_matches("application/json", "text/plain"));
    }

    #[test]
    fn encodes_forms_with_repeated_keys() {
        #[derive(Serialize)]
        struct Search {
            q: String,
            tag: Vec<&'static str>,
            page: Option<u32>,
        }
        let body = <Form as Encoder<_>>::encode(Search {
            q: "a b&c".into(),
            tag: vec!["x", "y"],
            page: None,
        })
        .unwrap();
        assert_eq!(body, "q=a+b%26c&tag=x&tag=y");
    }
}
