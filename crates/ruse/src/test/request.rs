//! Raw HTTP requests against a [`Router`] for tests that can't call an endpoint const.

use std::fmt;

use bytes::Bytes;
use http::{
    HeaderMap, HeaderName, HeaderValue, Method, StatusCode,
    header::{AUTHORIZATION, CONTENT_TYPE, SET_COOKIE},
};
use serde::{Serialize, de::DeserializeOwned};

use crate::{Body, Router, codec::form_encode};

/// A request being built against a [`Router`] in memory.
///
/// Construct one with [`TestRequest::new`] or a method constructor such as
/// [`TestRequest::get`], set headers and a body, then call
/// [`send`](Self::send) to receive a [`TestResponse`]. It validates the router
/// and sends an `http::Request` through [`Router::handle`], so the router runs
/// its matching, decoding, middleware and encoding exactly as it does for a
/// served request.
///
/// Use [`test::client`](crate::test::client) to call a declared
/// [`Endpoint`](crate::Endpoint) with typed arguments and responses. Use this
/// builder to test parts the typed client doesn't cover, such as an undeclared
/// path, a malformed payload or a raw header.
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
/// let response = TestRequest::get(&router, "/ping")
///     .header("accept", "application/json")
///     .send()
///     .await
///     .assert_status(StatusCode::OK);
/// assert_eq!(response.header("content-type"), Some("application/json"));
/// assert_eq!(response.json::<String>(), "pong");
/// # }
/// ```
#[must_use = "call .send().await to run the request"]
pub struct TestRequest<'a> {
    router: &'a Router,
    method: Method,
    path: String,
    headers: HeaderMap,
    body: Body,
}

impl<'a> TestRequest<'a> {
    /// Builds a request with any `http` method.
    ///
    /// Use [`get`](Self::get), [`post`](Self::post) and the other method
    /// constructors for the methods Ruse routes, or this one to send a method
    /// Ruse doesn't route, such as `TRACE`.
    pub fn new(router: &'a Router, method: Method, path: impl Into<String>) -> Self {
        Self {
            router,
            method,
            path: path.into(),
            headers: HeaderMap::new(),
            body: Body::empty(),
        }
    }

    /// Builds a `GET` request.
    pub fn get(router: &'a Router, path: impl Into<String>) -> Self {
        Self::new(router, Method::GET, path)
    }

    /// Builds a `POST` request.
    pub fn post(router: &'a Router, path: impl Into<String>) -> Self {
        Self::new(router, Method::POST, path)
    }

    /// Builds a `PUT` request.
    pub fn put(router: &'a Router, path: impl Into<String>) -> Self {
        Self::new(router, Method::PUT, path)
    }

    /// Builds a `PATCH` request.
    pub fn patch(router: &'a Router, path: impl Into<String>) -> Self {
        Self::new(router, Method::PATCH, path)
    }

    /// Builds a `DELETE` request.
    pub fn delete(router: &'a Router, path: impl Into<String>) -> Self {
        Self::new(router, Method::DELETE, path)
    }

    /// Builds a `HEAD` request.
    pub fn head(router: &'a Router, path: impl Into<String>) -> Self {
        Self::new(router, Method::HEAD, path)
    }

    /// Builds an `OPTIONS` request.
    pub fn options(router: &'a Router, path: impl Into<String>) -> Self {
        Self::new(router, Method::OPTIONS, path)
    }

    /// Appends a request header.
    ///
    /// Repeated calls with the same name append values, such as several
    /// `Cookie` or `Accept` lines.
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
    /// Fields are encoded in order, so repeated keys are allowed.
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

    /// Sends a raw body without setting a content type.
    pub fn body(mut self, body: impl Into<Body>) -> Self {
        self.body = body.into();
        self
    }

    /// Validates the router, sends the request through [`Router::handle`] and
    /// buffers the whole response body.
    ///
    /// The body is read to completion with no size limit, so this is for
    /// finite responses. For a streamed response (`Body`, `Sse`, a
    /// `WebSocket` upgrade) call [`Router::handle`] directly instead.
    ///
    /// # Panics
    ///
    /// Panics when the router is invalid, matching [`test::client`](crate::test::client),
    /// when the request can't be built, or when the response body fails to
    /// read. The body failure names the request method, path and status.
    pub async fn send(self) -> TestResponse {
        let Self {
            router,
            method,
            path,
            headers,
            body,
        } = self;
        if let Err(error) = router.validate() {
            panic!("the router is invalid: {error}");
        }
        let mut request = http::Request::builder()
            .method(method.clone())
            .uri(path.as_str())
            .body(body)
            .unwrap_or_else(|error| panic!("{method} {path} isn't a valid test request: {error}"));
        *request.headers_mut() = headers;

        let response = router.handle(request).await;
        let (parts, body) = response.into_parts();
        let body = body.collect().await.unwrap_or_else(|error| {
            panic!(
                "{} {} returned {} but its body failed to read: {error}",
                method, path, parts.status
            )
        });

        TestResponse {
            method,
            path,
            status: parts.status,
            headers: parts.headers,
            body,
        }
    }
}

impl fmt::Debug for TestRequest<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestRequest")
            .field("method", &self.method)
            .field("path", &self.path)
            .field("headers", &self.headers)
            .field("body", &self.body)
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
    method: Method,
    path: String,
    /// The response status the router returned.
    pub status: StatusCode,
    /// The response headers the router returned.
    pub headers: HeaderMap,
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

    /// The first value of the header `name`, or `None` when it's absent or
    /// isn't printable ASCII.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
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
