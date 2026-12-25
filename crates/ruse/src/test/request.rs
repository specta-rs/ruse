//! Raw HTTP requests against a [`TestService`] for tests that can't call an
//! endpoint const, or want the raw response of one.

use std::fmt;

use bytes::Bytes;
use http::{
    HeaderMap, HeaderName, HeaderValue, Method, StatusCode,
    header::{AUTHORIZATION, CONTENT_TYPE, COOKIE, SET_COOKIE},
};
use serde::{Serialize, de::DeserializeOwned};

use crate::{
    Body, Cookie, Endpoint, HttpStatus, Middleware, Router,
    client::{
        AcceptHeader, Args, ClientError, ClientInput, args::ClientPayload, decode,
        error::RequestError,
    },
    codec::{Encoder, form_encode},
    method::Method as RuseMethod,
    middleware::{ErrorsWith, Stack},
    security::{CredentialOf, SchemeList},
    test::{TestService, TestStream},
    union::{DecodeResponses, Errors, ResponseSet, Responses},
};

/// A request being built against a [`Router`], or any other
/// [`TestService`], in memory.
///
/// Construct one with [`TestRequest::new`], [`TestRequest::method`], a method
/// constructor such as [`TestRequest::get`], or from a typed endpoint with
/// [`TestRequest::endpoint`]. Set headers, cookies, a query and a body, then
/// call [`send`](Self::send) to receive a buffered [`TestResponse`], or
/// [`send_streaming`](Self::send_streaming) to read a streamed one. It
/// validates the router and sends an `http::Request` through
/// [`Router::handle`], so the router runs its matching, decoding, middleware
/// and encoding exactly as it does for a served request.
///
/// Use [`test::client`](crate::test::client) to call a declared
/// [`Endpoint`] and get typed results back. Use this builder to test the
/// parts the typed client hides: the status and headers of a declared
/// response, an undeclared path, a malformed payload or a raw header.
///
/// # Examples
///
/// ```
/// use ruse::{Endpoint, Input, Responses, Router, StatusCode, response, test::TestRequest};
///
/// const PING: Endpoint<Input, response::Ok<String>> = Endpoint::get("ping", "/ping");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = Router::new()
///     .with(PING.handle(|_req| async { Ok(Responses::new("pong".to_owned())) }));
///
/// TestRequest::get(&router, "/ping")
///     .header("accept", "application/json")
///     .send()
///     .await
///     .assert_status(StatusCode::OK)
///     .assert_header("content-type", "application/json")
///     .assert_json(&"pong");
/// # }
/// ```
#[must_use = "call .send().await to run the request"]
pub struct TestRequest<'a, S = Router> {
    service: &'a S,
    method: Method,
    path: String,
    headers: HeaderMap,
    body: Body,
    extensions: http::Extensions,
    validate: bool,
}

impl<'a, S: TestService> TestRequest<'a, S> {
    /// Builds a request with any `http` method.
    ///
    /// Use [`get`](Self::get), [`post`](Self::post) and the other method
    /// constructors for the methods Ruse routes, or this one to send a method
    /// Ruse doesn't route, such as `TRACE`.
    pub fn new(service: &'a S, method: Method, path: impl Into<String>) -> Self {
        Self {
            service,
            method,
            path: path.into(),
            headers: HeaderMap::new(),
            body: Body::empty(),
            extensions: http::Extensions::new(),
            validate: true,
        }
    }

    /// Builds a request with a method given as an [`http::Method`] or a
    /// string such as `"PROPFIND"`.
    ///
    /// Useful for a helper that takes the method as a parameter, such as a
    /// test-kit `request(method, path)` wrapper.
    ///
    /// # Panics
    ///
    /// Panics when `method` isn't a valid HTTP method token.
    #[track_caller]
    pub fn method<M>(service: &'a S, method: M, path: impl Into<String>) -> Self
    where
        M: TryInto<Method>,
        M::Error: fmt::Display,
    {
        let method = method
            .try_into()
            .unwrap_or_else(|error| panic!("invalid HTTP method: {error}"));
        Self::new(service, method, path)
    }

    /// Builds a `GET` request.
    pub fn get(service: &'a S, path: impl Into<String>) -> Self {
        Self::new(service, Method::GET, path)
    }

    /// Builds a `POST` request.
    pub fn post(service: &'a S, path: impl Into<String>) -> Self {
        Self::new(service, Method::POST, path)
    }

    /// Builds a `PUT` request.
    pub fn put(service: &'a S, path: impl Into<String>) -> Self {
        Self::new(service, Method::PUT, path)
    }

    /// Builds a `PATCH` request.
    pub fn patch(service: &'a S, path: impl Into<String>) -> Self {
        Self::new(service, Method::PATCH, path)
    }

    /// Builds a `DELETE` request.
    pub fn delete(service: &'a S, path: impl Into<String>) -> Self {
        Self::new(service, Method::DELETE, path)
    }

    /// Builds a `HEAD` request.
    pub fn head(service: &'a S, path: impl Into<String>) -> Self {
        Self::new(service, Method::HEAD, path)
    }

    /// Builds an `OPTIONS` request.
    pub fn options(service: &'a S, path: impl Into<String>) -> Self {
        Self::new(service, Method::OPTIONS, path)
    }

    /// Builds the request a typed call to `endpoint` with `args` would send.
    ///
    /// The method, URL (path parameters, query, and any group or `nest`
    /// prefix the service's [`routes`](TestService::routes) know about),
    /// typed headers and encoded payload come from the same code
    /// [`Endpoint::call`] uses, so the request matches what a real client
    /// sends. Credentials aren't added: set them with
    /// [`authenticate`](Self::authenticate), [`bearer`](Self::bearer) or
    /// [`header`](Self::header), or leave them out to test the
    /// unauthenticated path.
    ///
    /// Sending it returns a raw [`TestResponse`], so a test can check the
    /// status and headers and still read the typed body with
    /// [`TestResponse::decode`].
    ///
    /// ```
    /// use ruse::{Endpoint, Input, Responses, Router, StatusCode, client::Args, response, test::TestRequest};
    /// use serde::{Deserialize, Serialize};
    /// use specta::Type;
    ///
    /// #[derive(Deserialize, Serialize, Type)]
    /// struct UserPath {
    ///     id: u32,
    /// }
    ///
    /// const GET_USER: Endpoint<Input<UserPath>, response::Ok<String>> =
    ///     Endpoint::get("getUser", "/users/:id");
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let users = Router::new()
    ///     .with(GET_USER.handle(|req| async move { Ok(Responses::new(format!("user {}", req.path.id))) }));
    /// let router = Router::new().nest("/v1", users);
    ///
    /// let response = TestRequest::endpoint(&router, &GET_USER, Args::new(UserPath { id: 7 }, (), (), ruse::NoPayload))
    ///     .send()
    ///     .await
    ///     .assert_status(StatusCode::OK);
    /// assert_eq!(response.path(), "/v1/users/7");
    /// let user = response.decode(&GET_USER).await.unwrap().take::<String, _>().unwrap();
    /// assert_eq!(user, "user 7");
    /// # }
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when the arguments can't be encoded (such as a list in a path
    /// type), or when the service's routes have the endpoint mounted more
    /// than once or not at all.
    #[track_caller]
    pub fn endpoint<In, Out, Err, G, Ac, AcIdx>(
        service: &'a S,
        endpoint: &Endpoint<In, Out, Err, G>,
        args: Args<In, Ac>,
    ) -> Self
    where
        In: ClientInput,
        In::Payload: ClientPayload,
        Out: ResponseSet,
        Err: ResponseSet,
        G: Stack,
        Ac: AcceptHeader<Out, AcIdx>,
    {
        let endpoint_path = endpoint.resolved_path().0;
        let full_path = match service.routes() {
            None => endpoint_path.into_owned(),
            Some(routes) => {
                match routes.resolve(endpoint.method(), endpoint.id(), &endpoint_path) {
                    Ok(Some(path)) => path.to_owned(),
                    Ok(None) => panic!(
                        "the endpoint `{}` isn't mounted on the service under test",
                        endpoint.id()
                    ),
                    Err(message) => panic!("{message}"),
                }
            }
        };
        let request = endpoint
            .encode_request("", &full_path, args)
            .unwrap_or_else(|error| {
                let message = match error {
                    RequestError::Route(message) | RequestError::Encode(message) => message,
                    RequestError::Transport(error) | RequestError::Layer(error) => {
                        error.to_string()
                    }
                };
                panic!(
                    "couldn't encode a request for the endpoint `{}`: {message}",
                    endpoint.id()
                )
            });
        let (parts, body) = request.into_parts();
        Self {
            service,
            method: parts.method,
            path: parts.uri.to_string(),
            headers: parts.headers,
            body,
            extensions: parts.extensions,
            validate: true,
        }
    }

    /// The request's method.
    pub fn http_method(&self) -> &Method {
        &self.method
    }

    /// The request's path and query, such as `/users/7?fields=name`.
    ///
    /// For a request built with [`endpoint`](Self::endpoint) this is the
    /// encoded URL, which a request signer (such as a `DPoP` proof) can sign.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The request headers set so far.
    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    /// Skips [`Router::validate`] before sending.
    ///
    /// Requests validate the router by default and panic on an invalid one,
    /// matching [`test::client`](crate::test::client). Use this to test how
    /// [`Router::handle`] answers a router that fails validation.
    pub fn unchecked(mut self) -> Self {
        self.validate = false;
        self
    }

    /// Appends a request header.
    ///
    /// Repeated calls with the same name append values, such as several
    /// `Accept` lines.
    ///
    /// # Panics
    ///
    /// Panics when `name` isn't a valid header name or `value` isn't a valid
    /// header value, naming the header in the message.
    #[track_caller]
    pub fn header(mut self, name: &str, value: impl AsRef<str>) -> Self {
        let value = value.as_ref();
        let header_name = HeaderName::from_bytes(name.as_bytes())
            .unwrap_or_else(|error| panic!("invalid header name `{name}`: {error}"));
        let header_value = HeaderValue::from_str(value)
            .unwrap_or_else(|error| panic!("invalid value for header `{name}`: {error}"));
        self.headers.append(header_name, header_value);
        self
    }

    /// Appends a request header with a value that may not be text, such as
    /// non-UTF-8 bytes from `HeaderValue::from_bytes`.
    ///
    /// # Panics
    ///
    /// Panics when `name` isn't a valid header name.
    #[track_caller]
    pub fn header_value(mut self, name: &str, value: HeaderValue) -> Self {
        let header_name = HeaderName::from_bytes(name.as_bytes())
            .unwrap_or_else(|error| panic!("invalid header name `{name}`: {error}"));
        self.headers.append(header_name, value);
        self
    }

    /// Sets `Authorization: Bearer <token>`.
    ///
    /// # Panics
    ///
    /// Panics when `token` can't be sent in a header value, such as when it
    /// contains a newline.
    #[track_caller]
    pub fn bearer(mut self, token: &str) -> Self {
        let value = HeaderValue::from_str(&format!("Bearer {token}"))
            .unwrap_or_else(|error| panic!("invalid bearer token: {error}"));
        self.headers.insert(AUTHORIZATION, value);
        self
    }

    /// Sends a cookie, as a browser would after a `Set-Cookie`.
    ///
    /// The value is percent-encoded the way [`Cookie`] encodes it, so
    /// [`Request::cookie`](crate::Request::cookie) reads back exactly
    /// `value`. Repeated calls add to one `Cookie` header, separated by
    /// `; `.
    ///
    /// # Panics
    ///
    /// Panics when `name` can't be sent in a header value.
    #[track_caller]
    pub fn cookie(mut self, name: &str, value: &str) -> Self {
        let pair = Cookie::new(name, value).to_string();
        let joined = match self
            .headers
            .get(COOKIE)
            .and_then(|value| value.to_str().ok())
        {
            Some(existing) if !existing.is_empty() => format!("{existing}; {pair}"),
            _ => pair,
        };
        let value = HeaderValue::from_str(&joined)
            .unwrap_or_else(|error| panic!("invalid cookie `{name}`: {error}"));
        self.headers.insert(COOKIE, value);
        self
    }

    /// Sends the credential for the security middleware `M`, in the place
    /// its [`Security`](Middleware::Security) scheme reads it from.
    ///
    /// This is what [`Client::authenticate`](crate::client::Client::authenticate)
    /// does for a typed call: a bearer token becomes an `Authorization`
    /// header, an API key a header, query parameter or cookie, and so on.
    /// The credential has the same type the server-side layer receives.
    ///
    /// # Panics
    ///
    /// Panics when the request's path isn't a valid URI.
    #[track_caller]
    pub fn authenticate<M: Middleware>(mut self, credential: &CredentialOf<M>) -> Self {
        let mut request = http::Request::builder()
            .method(self.method.clone())
            .uri(self.path.as_str())
            .body(Body::empty())
            .unwrap_or_else(|error| {
                panic!(
                    "{} {} isn't a valid test request: {error}",
                    self.method, self.path
                )
            });
        *request.headers_mut() = std::mem::take(&mut self.headers);
        <M::Security as SchemeList>::apply(credential, &mut request);
        let (parts, _) = request.into_parts();
        self.path = parts
            .uri
            .path_and_query()
            .map_or_else(|| parts.uri.to_string(), ToString::to_string);
        self.headers = parts.headers;
        self
    }

    /// Appends `query`'s fields to the URL's query string.
    ///
    /// The fields are encoded the way the typed client encodes a query type:
    /// a `Vec` becomes a repeated key and a `None` is left out. Any query
    /// already in the path is kept.
    ///
    /// # Panics
    ///
    /// Panics when `query` doesn't serialize to a struct or map of scalars
    /// and lists of scalars.
    #[track_caller]
    pub fn query(mut self, query: &impl Serialize) -> Self {
        let pairs = crate::client::url::query_pairs(query)
            .unwrap_or_else(|error| panic!("failed to encode the query: {error}"));
        for (name, value) in pairs {
            self.path
                .push(if self.path.contains('?') { '&' } else { '?' });
            form_encode(&name, &mut self.path);
            self.path.push('=');
            form_encode(&value, &mut self.path);
        }
        self
    }

    /// Sends a JSON body and sets `Content-Type: application/json`.
    ///
    /// # Panics
    ///
    /// Panics when `body` fails to serialize.
    #[track_caller]
    pub fn json(mut self, body: impl Serialize) -> Self {
        let body = serde_json::to_vec(&body)
            .unwrap_or_else(|error| panic!("failed to serialize JSON body: {error}"));
        self.body = Body::from(body);
        self.headers
            .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        self
    }

    /// Sends an `application/x-www-form-urlencoded` body and sets its content
    /// type.
    ///
    /// Fields are encoded in order, so repeated keys are allowed. To encode a
    /// struct instead, use [`encoded`](Self::encoded) with
    /// [`codec::Form`](crate::codec::Form).
    pub fn form(mut self, fields: &[(&str, &str)]) -> Self {
        let mut encoded = String::new();
        for (name, value) in fields {
            if !encoded.is_empty() {
                encoded.push('&');
            }
            form_encode(name, &mut encoded);
            encoded.push('=');
            form_encode(value, &mut encoded);
        }
        self.body = Body::from(encoded);
        self.headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        self
    }

    /// Sends `value` encoded by `codec` and sets the codec's content type.
    ///
    /// Works with every [`codec`](crate::codec), built-in or your own:
    ///
    /// ```
    /// # use ruse::{Router, codec, test::TestRequest};
    /// # #[derive(serde::Serialize)]
    /// # struct Login { email: String }
    /// # let router = Router::new();
    /// # let login = Login { email: "ferris@example.com".to_owned() };
    /// TestRequest::post(&router, "/login").encoded(codec::Form, &login);
    /// TestRequest::post(&router, "/notes").encoded(codec::Text, "hello");
    /// TestRequest::post(&router, "/blobs").encoded(codec::Binary, bytes::Bytes::from_static(b"\x00\x01"));
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when the codec fails to encode `value`.
    #[track_caller]
    // The codec is a unit marker passed by value so the call reads
    // `.encoded(codec::Form, &value)`.
    #[allow(clippy::needless_pass_by_value)]
    pub fn encoded<C: Encoder<T>, T>(mut self, codec: C, value: T) -> Self {
        let _ = codec;
        let bytes = C::encode(value).unwrap_or_else(|error| {
            panic!(
                "failed to encode the {} body: {error}",
                C::MEDIA_TYPE.content_type()
            )
        });
        self.body = Body::from(bytes);
        self.headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static(C::MEDIA_TYPE.content_type()),
        );
        self
    }

    /// Sends `value` as a `multipart/form-data` body and sets the content
    /// type with its boundary.
    ///
    /// The form is encoded the way the typed client sends a
    /// [`Multipart`](crate::Multipart) payload: each field becomes one part
    /// per value, a [`File`](crate::File) becomes a file part, and a `Vec`
    /// repeats the field. A struct with a `String` where the server expects a
    /// `File`, or the other way round, sends the wrong kind of part on
    /// purpose:
    ///
    /// ```
    /// # use ruse::{File, Router, test::TestRequest};
    /// #[derive(serde::Serialize)]
    /// struct Upload {
    ///     title: String,
    ///     avatar: File,
    /// }
    ///
    /// # let router = Router::new();
    /// TestRequest::post(&router, "/upload").multipart(&Upload {
    ///     title: "Hello".to_owned(),
    ///     avatar: File::new("me.png", "image/png", &b"..."[..]),
    /// });
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when `value` doesn't serialize to a struct or map of scalars,
    /// files and lists of them.
    #[cfg(feature = "multipart")]
    #[track_caller]
    pub fn multipart(mut self, value: &impl Serialize) -> Self {
        let (bytes, boundary) = crate::multipart::ser::to_form(value)
            .unwrap_or_else(|error| panic!("failed to encode the multipart body: {error}"));
        let content_type =
            HeaderValue::from_str(&format!("multipart/form-data; boundary={boundary}"))
                .unwrap_or_else(|error| panic!("invalid multipart boundary: {error}"));
        self.body = Body::from(bytes);
        self.headers.insert(CONTENT_TYPE, content_type);
        self
    }

    /// Inserts a request extension, replacing any earlier value of the same
    /// type.
    ///
    /// The router reads some of its runtime from extensions the adapter
    /// inserts, such as a [`Spawner`](crate::Spawner) for uninterruptible
    /// endpoints or a [`Timer`](crate::Timer) for timeouts. A test inserts
    /// them here:
    ///
    /// ```
    /// # use ruse::{Router, Spawner, test::TestRequest};
    /// # let router = Router::new();
    /// let spawner = Spawner::new(|future| {
    ///     tokio::spawn(future);
    /// });
    /// TestRequest::get(&router, "/slow").extension(spawner);
    /// ```
    pub fn extension<T: Clone + Send + Sync + 'static>(mut self, value: T) -> Self {
        self.extensions.insert(value);
        self
    }

    /// Sends a raw body without setting a content type.
    pub fn body(mut self, body: impl Into<Body>) -> Self {
        self.body = body.into();
        self
    }

    /// Validates the router, sends the request and buffers the whole
    /// response body.
    ///
    /// The body is read to completion with no size limit, so this is for
    /// finite responses. For a streamed response (`Body`, `Sse`) use
    /// [`send_streaming`](Self::send_streaming).
    ///
    /// # Panics
    ///
    /// Panics when the router is invalid (unless the request is
    /// [`unchecked`](Self::unchecked)), when the request can't be built, or
    /// when the response body fails to read. The body failure names the
    /// request method, path and status.
    pub async fn send(self) -> TestResponse {
        let stream = self.send_streaming().await;
        stream.collect().await
    }

    /// Validates the router, sends the request and returns the response
    /// without reading its body.
    ///
    /// Read the body a chunk at a time with
    /// [`TestStream::next_chunk`], or as server-sent events with
    /// [`TestStream::next_event`] and [`TestStream::sse_events`]. Use it for
    /// an endless stream, or to check what arrives before the stream ends.
    ///
    /// # Panics
    ///
    /// Panics when the router is invalid (unless the request is
    /// [`unchecked`](Self::unchecked)) or when the request can't be built.
    pub async fn send_streaming(self) -> TestStream {
        let Self {
            service,
            method,
            path,
            headers,
            body,
            extensions,
            validate,
        } = self;
        if validate && let Err(error) = service.validate() {
            panic!("the router is invalid: {error}");
        }
        let mut request = http::Request::builder()
            .method(method.clone())
            .uri(path.as_str())
            .body(body)
            .unwrap_or_else(|error| panic!("{method} {path} isn't a valid test request: {error}"));
        *request.headers_mut() = headers;
        *request.extensions_mut() = extensions;

        let response = service.call(request).await;
        let (parts, body) = response.into_parts();
        TestStream::new(
            method,
            path,
            parts.status,
            parts.headers,
            parts.extensions,
            body,
        )
    }
}

impl<S> fmt::Debug for TestRequest<'_, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestRequest")
            .field("method", &self.method)
            .field("path", &self.path)
            .field("headers", &self.headers)
            .field("body", &self.body)
            .field("extensions", &self.extensions)
            .field("validate", &self.validate)
            .finish_non_exhaustive()
    }
}

/// A response collected by a [`TestRequest`].
///
/// The status, headers and buffered body are available as fields, and the
/// assertion and decoding helpers include the request, status and body in
/// their failure messages.
#[derive(Debug)]
pub struct TestResponse {
    pub(super) method: Method,
    pub(super) path: String,
    /// The response status the router returned.
    pub status: StatusCode,
    /// The response headers the router returned.
    pub headers: HeaderMap,
    /// The response extensions the router returned, such as the
    /// [`Panicked`](crate::Panicked) marker.
    pub extensions: http::Extensions,
    /// The buffered response body.
    pub body: Bytes,
}

impl TestResponse {
    /// The HTTP method of the request.
    pub fn method(&self) -> &Method {
        &self.method
    }

    /// The path and query of the request.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Fails the test unless the response has `status`.
    ///
    /// The panic message names the request, the actual status and the
    /// response body. Returns the response for chaining, such as
    /// `.assert_status(StatusCode::OK).json::<User>()`.
    #[allow(clippy::return_self_not_must_use)]
    #[track_caller]
    pub fn assert_status(self, status: StatusCode) -> Self {
        assert_eq!(
            self.status,
            status,
            "{} {} returned {}: {}",
            self.method,
            self.path,
            self.status,
            self.text()
        );
        self
    }

    /// Fails the test unless the header `name` is present and its first
    /// value is `value`.
    #[allow(clippy::return_self_not_must_use)]
    #[track_caller]
    pub fn assert_header(self, name: &str, value: &str) -> Self {
        let actual = self.headers.get(name).map(HeaderValue::to_str);
        match actual {
            Some(Ok(actual)) => assert_eq!(
                actual, value,
                "{} {} returned the header `{name}: {actual}`, expected `{value}`",
                self.method, self.path
            ),
            Some(Err(_)) => panic!(
                "{} {} returned a header `{name}` that isn't printable ASCII, expected `{value}`",
                self.method, self.path
            ),
            None => panic!(
                "{} {} returned {} without the header `{name}`, expected `{value}`",
                self.method, self.path, self.status
            ),
        }
        self
    }

    /// Fails the test unless the header `name` has exactly `values`, in
    /// order.
    ///
    /// Use it for a header sent more than once, such as `Vary` or
    /// `Set-Cookie`, where [`assert_header`](Self::assert_header) only sees
    /// the first value. An empty `values` asserts the header is absent.
    #[allow(clippy::return_self_not_must_use)]
    #[track_caller]
    pub fn assert_header_all(self, name: &str, values: &[&str]) -> Self {
        let actual = self.header_all(name);
        assert_eq!(
            actual, values,
            "{} {} returned different values for the header `{name}`",
            self.method, self.path
        );
        self
    }

    /// Fails the test if the response has a header `name`.
    #[allow(clippy::return_self_not_must_use)]
    #[track_caller]
    pub fn assert_no_header(self, name: &str) -> Self {
        if let Some(value) = self.headers.get(name) {
            panic!(
                "{} {} returned the header `{name}: {value:?}`, expected none",
                self.method, self.path
            );
        }
        self
    }

    /// Fails the test unless the body is JSON equal to `expected`.
    ///
    /// Both sides are compared as [`serde_json::Value`], so key order and
    /// whitespace don't matter. Pass a typed value or a `serde_json::json!`
    /// literal.
    #[allow(clippy::return_self_not_must_use)]
    #[track_caller]
    pub fn assert_json(self, expected: &impl Serialize) -> Self {
        let expected = serde_json::to_value(expected)
            .unwrap_or_else(|error| panic!("failed to serialize the expected JSON: {error}"));
        let actual = self.json_value();
        assert_eq!(
            actual, expected,
            "{} {} returned {} with a different JSON body",
            self.method, self.path, self.status
        );
        self
    }

    /// Fails the test unless the response is the error `E`, and returns it.
    ///
    /// The status must be `E`'s [`HttpStatus::STATUS`], and the body must
    /// decode as JSON into `E`. Use it for errors declared with
    /// [`response::Of<E>`](crate::response::Of), or any error type with a
    /// fixed status:
    ///
    /// ```
    /// use ruse::{Endpoint, Errors, HttpStatus, Input, Router, StatusCode, response, test::TestRequest};
    /// use serde::{Deserialize, Serialize};
    /// use specta::Type;
    ///
    /// #[derive(Deserialize, Serialize, Type)]
    /// struct NoSuchThing {
    ///     id: u32,
    /// }
    ///
    /// impl HttpStatus for NoSuchThing {
    ///     const STATUS: StatusCode = StatusCode::NOT_FOUND;
    /// }
    ///
    /// const GET: Endpoint<Input, response::Ok<String>, response::Of<NoSuchThing>> =
    ///     Endpoint::get("get", "/thing");
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = Router::new()
    ///     .with(GET.handle(|_req| async { Err(Errors::new(NoSuchThing { id: 7 })) }));
    ///
    /// let error = TestRequest::get(&router, "/thing").send().await.assert_error::<NoSuchThing>();
    /// assert_eq!(error.id, 7);
    /// # }
    /// ```
    #[track_caller]
    pub fn assert_error<E: HttpStatus + DeserializeOwned>(&self) -> E {
        assert_eq!(
            self.status,
            E::STATUS,
            "{} {} returned {}, expected the error `{}` ({}): {}",
            self.method,
            self.path,
            self.status,
            std::any::type_name::<E>(),
            E::STATUS,
            self.text()
        );
        self.json()
    }

    /// The body decoded as UTF-8, replacing invalid sequences.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// The body decoded as JSON as `T`.
    ///
    /// Panics when the body isn't valid JSON or doesn't match `T`, including
    /// the request, status and body in the message.
    #[track_caller]
    pub fn json<T: DeserializeOwned>(&self) -> T {
        serde_json::from_slice(&self.body).unwrap_or_else(|error| {
            panic!(
                "{} {} returned {} with a body that isn't valid JSON for the requested type ({error}): {}",
                self.method,
                self.path,
                self.status,
                self.text()
            )
        })
    }

    /// The body decoded as a [`serde_json::Value`].
    #[track_caller]
    pub fn json_value(&self) -> serde_json::Value {
        self.json()
    }

    /// Decodes the response as `endpoint`'s declared responses and errors,
    /// exactly as [`Endpoint::call`] would.
    ///
    /// The status picks the declaration, the `Content-Type` picks the codec,
    /// and the typed headers are read back. Pair it with
    /// [`TestRequest::endpoint`] to check the raw response and the typed
    /// value from one request. See [`TestRequest::endpoint`] for an example.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Declared`] for a declared error,
    /// [`ClientError::Unexpected`] for an undeclared status and
    /// [`ClientError::Decode`] when the body doesn't match its declaration,
    /// the same as a call.
    pub async fn decode<In, Out, Err, G>(
        &self,
        endpoint: &Endpoint<In, Out, Err, G>,
    ) -> Result<Responses<Out>, ClientError<Errors<ErrorsWith<G, Err>>>>
    where
        In: crate::InputType,
        Out: ResponseSet + DecodeResponses + decode::DecodeBodyless,
        Err: ResponseSet,
        G: Stack,
        ErrorsWith<G, Err>: DecodeResponses + decode::DecodeBodyless,
    {
        decode::decode_response(
            endpoint.response_values(),
            endpoint.merged_error_values(),
            self.status,
            &self.headers,
            Body::from(self.body.clone()),
            endpoint.method() == RuseMethod::Head,
            None,
        )
        .await
    }

    /// The first value of the header `name`, or `None` when it's absent or
    /// isn't printable ASCII.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }

    /// The response extension of type `T`, if the router inserted one.
    pub fn extension<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.extensions.get::<T>()
    }

    /// Every value of the header `name`, in order, skipping values that
    /// aren't printable ASCII.
    pub fn header_all(&self, name: &str) -> Vec<&str> {
        self.headers
            .get_all(name)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .collect()
    }

    /// Every `Set-Cookie` header as a cookie name and value, without
    /// attributes.
    ///
    /// Values are unquoted and percent-decoded like
    /// [`Request::cookie`](crate::Request::cookie).
    pub fn cookies(&self) -> Vec<(String, String)> {
        self.cookie_pairs().collect()
    }

    /// The percent-decoded value of the cookie `name` set by this response.
    ///
    /// Matches what [`Request::cookie`](crate::Request::cookie) reads if the
    /// cookie is sent back.
    pub fn cookie(&self, name: &str) -> Option<String> {
        self.cookie_pairs()
            .find_map(|(key, value)| (key == name).then_some(value))
    }

    fn cookie_pairs(&self) -> impl Iterator<Item = (String, String)> + '_ {
        self.headers
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .filter_map(|value| value.split(';').next())
            .filter_map(crate::cookie::parse_pair)
    }
}
