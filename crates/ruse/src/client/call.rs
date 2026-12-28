//! Encoding a call as an HTTP request.

use http::{HeaderName, HeaderValue, header};

use crate::{
    Endpoint,
    body::Body,
    client::{
        Args, Client, ClientError, Covers, MaybeSync, Transport,
        args::{AcceptHeader, ClientPayload},
        decode,
        decode::DecodeBodyless,
        error::RequestError,
        layer::{ClientEndpoint, ClientMiddleware},
        url,
    },
    method::Method,
    middleware::{ClientRequiredOf, ErrorsWith, Stack},
    union::{DecodeResponses, Errors, ResponseSet, Responses},
};

use std::{borrow::Cow, future::Future, pin::Pin};

/// The boxed future [`Endpoint::call`] returns. Like
/// [`TransportFuture`](super::TransportFuture), it's `Send` on native
/// targets and not on `wasm32`, where browser futures aren't `Send`.
#[cfg(not(target_arch = "wasm32"))]
pub type CallFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The boxed future [`Endpoint::call`] returns. Like
/// [`TransportFuture`](super::TransportFuture), it's `Send` on native
/// targets and not on `wasm32`, where browser futures aren't `Send`.
#[cfg(target_arch = "wasm32")]
pub type CallFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// What [`Endpoint::call`] resolves to.
type CallOutput<'a, Out, G, Err> =
    CallFuture<'a, Result<Responses<Out>, ClientError<Errors<ErrorsWith<G, Err>>>>>;

impl<In, Out, Err, G> Endpoint<In, Out, Err, G>
where
    In: crate::client::ClientInput,
    In::Payload: ClientPayload,
    Err: ResponseSet,
    G: Stack,
{
    /// Calls the endpoint, decodes a declared response, and returns it.
    ///
    /// The arguments have the endpoint's input types, exactly as a handler
    /// reads them; see [`Args`]. The request goes to the endpoint's path,
    /// resolved through the client's [`Routes`](crate::client::Routes) when it
    /// has them, under [`Client::base_url`], with the credentials the client
    /// was [`authenticate`](Client::authenticate)d with.
    ///
    /// A declared response comes back as [`Responses`]; read it with
    /// `.get::<T, _>()`, `.is::<T, _>()` or `.take::<T, _>()`. A declared
    /// error, including one a middleware in the endpoint's stack declares,
    /// comes back as [`ClientError::Declared`] holding [`Errors`], which reads
    /// the same way:
    ///
    /// ```
    /// use ruse::{
    ///     Endpoint, Errors, ReplyOf, RequestOf, Responses, Router, client::{Args, ClientError}, response, Input,
    /// };
    /// use serde::{Deserialize, Serialize};
    /// use specta::Type;
    ///
    /// #[derive(Deserialize, Serialize, Type)]
    /// struct UserPath {
    ///     id: u32,
    /// }
    ///
    /// #[derive(Deserialize, Serialize, Type)]
    /// struct User {
    ///     id: u32,
    ///     name: String,
    /// }
    ///
    /// #[derive(Deserialize, Serialize, Type)]
    /// struct NoSuchUser {
    ///     id: u32,
    /// }
    ///
    /// type GetUserApi = Endpoint<Input<UserPath>, response::Ok<User>, response::NotFound<NoSuchUser>>;
    /// const GET_USER: GetUserApi = Endpoint::get("getUser", "/users/:id");
    ///
    /// async fn get_user(req: RequestOf<GetUserApi>) -> ReplyOf<GetUserApi> {
    ///     match req.path.id {
    ///         1 => Ok(Responses::new(User { id: 1, name: "ferris".to_owned() })),
    ///         id => Err(Errors::new(NoSuchUser { id })),
    ///     }
    /// }
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let client = ruse::test::client(Router::new().with(GET_USER.handle(get_user)));
    ///
    /// let responses = GET_USER
    ///     .call(&client, Args::new(UserPath { id: 1 }, (), (), ruse::NoPayload))
    ///     .await
    ///     .unwrap();
    /// assert_eq!(responses.get::<User, _>().unwrap().name, "ferris");
    ///
    /// match GET_USER.call(&client, Args::new(UserPath { id: 7 }, (), (), ruse::NoPayload)).await {
    ///     Err(ClientError::Declared(errors)) => {
    ///         assert_eq!(errors.take::<NoSuchUser, _>().unwrap().id, 7);
    ///     }
    ///     other => panic!("expected a 404, got {other:?}"),
    /// }
    /// # }
    /// ```
    ///
    /// A response whose body can't be decoded, such as a stream or a
    /// `WebSocket`, fails to compile; use [`call_raw`](Self::call_raw) for
    /// those.
    ///
    /// A `HEAD` response never carries a body, so it's decoded as a bodyless
    /// declaration: the value is `()` or a
    /// [`no_content`](crate::Response::no_content) default, and the typed
    /// headers are still decoded from the response. A `HEAD` declaration with
    /// any other body type can't be recreated and is
    /// [`ClientError::Decode`].
    ///
    /// A buffered response larger than
    /// [`Client::max_response_size`] is [`ClientError::TooLarge`]. A
    /// streamed [`Body`] response is returned with the limit applied, so
    /// reading past it fails.
    ///
    /// # Errors
    ///
    /// Returns a [`ClientError`]: [`Declared`](ClientError::Declared) for a
    /// declared error, [`DecodeFailed`](ClientError::DecodeFailed) when the
    /// server couldn't decode the request,
    /// [`Unexpected`](ClientError::Unexpected) for an undeclared status,
    /// [`TooLarge`](ClientError::TooLarge), [`Decode`](ClientError::Decode)
    /// for a body that doesn't match its declaration, and
    /// [`Transport`](ClientError::Transport), [`Encode`](ClientError::Encode)
    /// or [`Route`](ClientError::Route) when the request couldn't be sent.
    ///
    /// # Compile errors
    ///
    /// The call doesn't compile when the client doesn't cover a
    /// client-required middleware in the endpoint's stack (see
    /// [`Covers`]; add [`authenticate`](Client::authenticate) or a
    /// [`ClientLayer`](crate::client::ClientLayer) for it), when a response can't be decoded (use
    /// [`call_raw`](Self::call_raw)), or when the payload has no client
    /// encoder (`Multipart`, `MultipartStream` and `OneOf` payloads).
    pub fn call<'a, T: Transport + MaybeSync, A, Idx, Ac, AcIdx>(
        &'a self,
        client: &'a Client<T, A>,
        args: Args<In, Ac>,
    ) -> CallOutput<'a, Out, G, Err>
    where
        A: Covers<ClientRequiredOf<G>, Idx>,
        Ac: AcceptHeader<Out, AcIdx> + 'a,
        AcIdx: 'a,
        Out: ResponseSet + DecodeResponses + DecodeBodyless + Send + Sync,
        ErrorsWith<G, Err>: DecodeResponses + DecodeBodyless + Send + Sync,
        Err: Send + Sync,
    {
        Box::pin(async move {
            let response = self.send(client, args).await?;
            let (parts, body) = response.into_parts();
            decode::decode_response(
                self.response_values(),
                self.merged_error_values(),
                parts.status,
                &parts.headers,
                body,
                self.method() == Method::Head,
                client.response_limit(),
            )
            .await
        })
    }

    /// Calls the endpoint and returns the decoded response with its raw
    /// HTTP parts.
    ///
    /// This is [`call`](Self::call) plus the response's status, headers and
    /// extensions, for a header no declaration describes:
    ///
    /// ```
    /// use ruse::{Endpoint, Responses, Router, client::Args, response, Input};
    ///
    /// const PING: Endpoint<Input, response::Ok<String>> = Endpoint::get("ping", "/ping");
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = Router::new()
    ///     .with(PING.handle(|_req| async { Ok(Responses::new("pong".to_owned())) }));
    /// let client = ruse::test::client(router);
    ///
    /// let (responses, parts) = PING
    ///     .call_with_raw(&client, Args::new((), (), (), ruse::NoPayload))
    ///     .await
    ///     .unwrap();
    /// assert_eq!(responses.take::<String, _>().unwrap(), "pong");
    /// assert_eq!(parts.status, 200);
    /// assert_eq!(parts.headers["content-type"], "application/json");
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// The same as [`call`](Self::call); the raw parts are only returned with
    /// a decoded response.
    pub async fn call_with_raw<T: Transport + MaybeSync, A, Idx, Ac, AcIdx>(
        &self,
        client: &Client<T, A>,
        args: Args<In, Ac>,
    ) -> Result<(Responses<Out>, http::response::Parts), ClientError<Errors<ErrorsWith<G, Err>>>>
    where
        A: Covers<ClientRequiredOf<G>, Idx>,
        Ac: AcceptHeader<Out, AcIdx>,
        Out: ResponseSet + DecodeResponses + DecodeBodyless,
        ErrorsWith<G, Err>: DecodeResponses + DecodeBodyless,
    {
        let response = self.send(client, args).await?;
        let (parts, body) = response.into_parts();
        let responses = decode::decode_response(
            self.response_values(),
            self.merged_error_values(),
            parts.status,
            &parts.headers,
            body,
            self.method() == Method::Head,
            client.response_limit(),
        )
        .await?;
        Ok((responses, parts))
    }

    /// Calls the endpoint and returns the raw HTTP response.
    ///
    /// No status is decoded, so a declared error, an undeclared status and a
    /// stream or `WebSocket` response all come back as they are. Only a
    /// transport, encoding or route failure returns `Err`.
    ///
    /// The response is returned untouched:
    /// [`Client::max_response_size`] isn't applied, so this is the escape
    /// hatch for a response larger than the client's limit.
    /// [`Client::map_response`] still runs.
    ///
    /// ```
    /// use ruse::{Endpoint, Responses, Router, client::Args, response, Input};
    ///
    /// const EXPORT: Endpoint<Input, response::Ok<String>> = Endpoint::get("export", "/export");
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = Router::new()
    ///     .with(EXPORT.handle(|_req| async { Ok(Responses::new("a,b,c".to_owned())) }));
    /// let client = ruse::test::client(router);
    ///
    /// let response = EXPORT
    ///     .call_raw(&client, Args::new((), (), (), ruse::NoPayload))
    ///     .await
    ///     .unwrap();
    /// assert_eq!(response.status(), 200);
    /// let bytes = response.into_body().collect().await.unwrap();
    /// assert_eq!(&bytes[..], br#""a,b,c""#);
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Only [`ClientError::Transport`], [`ClientError::Encode`] and
    /// [`ClientError::Route`]; every response the server sends is `Ok`.
    pub async fn call_raw<T: Transport + MaybeSync, A, Idx, Ac, AcIdx>(
        &self,
        client: &Client<T, A>,
        args: Args<In, Ac>,
    ) -> Result<http::Response<Body>, ClientError<Errors<ErrorsWith<G, Err>>>>
    where
        A: Covers<ClientRequiredOf<G>, Idx>,
        Out: ResponseSet,
        Ac: AcceptHeader<Out, AcIdx>,
    {
        self.send(client, args).await
    }

    /// Builds the request and sends it.
    async fn send<T: Transport + MaybeSync, A, Ac, AcIdx>(
        &self,
        client: &Client<T, A>,
        args: Args<In, Ac>,
    ) -> Result<http::Response<Body>, ClientError<Errors<ErrorsWith<G, Err>>>>
    where
        Out: ResponseSet,
        Ac: AcceptHeader<Out, AcIdx>,
    {
        let (request, endpoint) = self.request(client, args)?;
        Ok(client.execute(endpoint, request).await?)
    }

    /// Builds the request a call sends, and describes the endpoint for the
    /// client's layers.
    fn request<T, A, Ac, AcIdx>(
        &self,
        client: &Client<T, A>,
        args: Args<In, Ac>,
    ) -> Result<(http::Request<Body>, ClientEndpoint), RequestError>
    where
        Out: ResponseSet,
        Ac: AcceptHeader<Out, AcIdx>,
    {
        let endpoint_path = self.resolved_path().0;
        let full_path = client.route(self.method(), self.id(), &endpoint_path)?;
        let request = self.encode_request(client.base_url_str(), &full_path, args)?;
        let mut slots = Vec::new();
        G::slots(&mut slots);
        let endpoint = ClientEndpoint {
            id: self.id(),
            group: G::GROUP,
            top_level: G::TOP_LEVEL,
            path: full_path,
            middleware: slots
                .into_iter()
                .map(|slot| ClientMiddleware {
                    key: slot.key,
                    name: slot.name,
                    security: slot.security,
                    scopes: slot.scopes,
                    required: slot.client_required,
                    has_scheme: slot.has_scheme,
                })
                .collect(),
        };
        Ok((request, endpoint))
    }

    /// Encodes `args` as a request to `path`, a full path pattern such as
    /// `/v1/users/:id`, appended to `base_url` (which may be empty).
    ///
    /// This is everything a call sends except credentials: the method, the
    /// URL with path parameters and query filled in, the typed headers and
    /// the encoded payload with its content type. Shared by the client and
    /// [`TestRequest::endpoint`](crate::test::TestRequest::endpoint), so a
    /// test request and a real call can't drift apart.
    pub(crate) fn encode_request<Ac, AcIdx>(
        &self,
        base_url: &str,
        path: &str,
        args: Args<In, Ac>,
    ) -> Result<http::Request<Body>, RequestError>
    where
        Out: ResponseSet,
        Ac: AcceptHeader<Out, AcIdx>,
    {
        let path_pairs = In::path_pairs(&args.path)?;
        let query_pairs = In::query_pairs(&args.query)?;
        let relative = url::join(path, &path_pairs, &query_pairs);
        let uri = url::absolute_url(base_url, &relative);
        let uri = http::Uri::try_from(&uri)
            .map_err(|error| RequestError::Encode(format!("invalid URL `{uri}`: {error}")))?;

        let mut builder = http::Request::builder()
            .method(http_method(self.method()))
            .uri(uri);
        for (name, value) in In::header_pairs(&args.headers)? {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|error| RequestError::Encode(format!("invalid header name: {error}")))?;
            let value = HeaderValue::from_str(&value)
                .map_err(|error| RequestError::Encode(format!("invalid header value: {error}")))?;
            builder = builder.header(name, value);
        }

        let (body, content_type) = <In::Payload as ClientPayload>::encode(
            args.payload,
            self.payload_options().content_type,
        )?;
        let mut request = builder
            .body(body)
            .map_err(|error| RequestError::Encode(error.to_string()))?;
        if !request.headers().contains_key(header::ACCEPT)
            && let Some(accept) = Ac::header(
                &self.response_values().metas(),
                &self.merged_error_values().metas(),
            )
        {
            request.headers_mut().insert(header::ACCEPT, accept);
        }
        if let Some(content_type) = content_type
            && !request.headers().contains_key(header::CONTENT_TYPE)
        {
            let value = match content_type {
                Cow::Borrowed(content_type) => HeaderValue::from_static(content_type),
                Cow::Owned(content_type) => {
                    HeaderValue::try_from(content_type).map_err(|error| {
                        RequestError::Encode(format!("invalid content type: {error}"))
                    })?
                }
            };
            request.headers_mut().insert(header::CONTENT_TYPE, value);
        }
        Ok(request)
    }
}

/// The `http` method for a Ruse method.
pub(crate) fn http_method(method: Method) -> http::Method {
    match method {
        Method::Get => http::Method::GET,
        Method::Post => http::Method::POST,
        Method::Put => http::Method::PUT,
        Method::Patch => http::Method::PATCH,
        Method::Delete => http::Method::DELETE,
        Method::Head => http::Method::HEAD,
        Method::Options => http::Method::OPTIONS,
    }
}
