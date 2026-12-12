//! Encoding a call as an HTTP request.

use http::{HeaderName, HeaderValue, header};

use crate::{
    Endpoint,
    body::Body,
    client::{
        Args, Client, ClientError, Transport, args::ClientPayload, decode, decode::DecodeBodyless,
        error::RequestError, url,
    },
    input::InputType,
    method::Method,
    middleware::{Authenticated, ErrorsWith, SecuredOf, Stack},
    union::{DecodeResponses, Errors, ResponseSet, Responses},
};

use serde::Serialize;

impl<In, Out, Err, G> Endpoint<In, Out, Err, G>
where
    In: InputType,
    Err: ResponseSet,
    G: Stack,
    In::Path: Serialize,
    In::Query: Serialize,
    In::Headers: Serialize,
    In::Payload: ClientPayload,
{
    /// Calls the endpoint, decodes a declared response, and returns it.
    ///
    /// The arguments have the endpoint's input types, exactly as a handler
    /// reads them. A declared error comes back as
    /// [`ClientError::Declared`], and `.take::<T, _>()` reads it:
    ///
    /// ```ignore
    /// match GET_USER.call(&client, Args::new(UserPath { id: 7 }, (), (), ruse::NoPayload)).await {
    ///     Ok(responses) => { let user = responses.get().expect("a user"); }
    ///     Err(ClientError::Declared(errors)) => {
    ///         let not_found = errors.take::<ruse::errors::NotFound, _>();
    ///     }
    ///     Err(error) => eprintln!("{error}"),
    /// }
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
    pub async fn call<T: Transport, A, Idx>(
        &self,
        client: &Client<T, A>,
        args: Args<In>,
    ) -> Result<Responses<Out>, ClientError<Errors<ErrorsWith<G, Err>>>>
    where
        A: Authenticated<SecuredOf<G>, Idx>,
        Out: ResponseSet + DecodeResponses + DecodeBodyless,
        ErrorsWith<G, Err>: DecodeResponses + DecodeBodyless,
    {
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
    }

    /// Calls the endpoint and returns the decoded response with its raw
    /// HTTP parts.
    ///
    /// This is [`call`](Self::call) plus the response's status, headers and
    /// extensions, for a header no declaration describes:
    ///
    /// ```ignore
    /// let (responses, parts) = GET_USER.call_with_raw(&client, args).await?;
    /// let trace = parts.headers.get("x-trace-id");
    /// ```
    pub async fn call_with_raw<T: Transport, A, Idx>(
        &self,
        client: &Client<T, A>,
        args: Args<In>,
    ) -> Result<(Responses<Out>, http::response::Parts), ClientError<Errors<ErrorsWith<G, Err>>>>
    where
        A: Authenticated<SecuredOf<G>, Idx>,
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
    pub async fn call_raw<T: Transport, A, Idx>(
        &self,
        client: &Client<T, A>,
        args: Args<In>,
    ) -> Result<http::Response<Body>, ClientError<Errors<ErrorsWith<G, Err>>>>
    where
        A: Authenticated<SecuredOf<G>, Idx>,
    {
        self.send(client, args).await
    }

    /// Builds the request and sends it.
    async fn send<T: Transport, A>(
        &self,
        client: &Client<T, A>,
        args: Args<In>,
    ) -> Result<http::Response<Body>, ClientError<Errors<ErrorsWith<G, Err>>>> {
        let request = self.request(client, args)?;
        Ok(client.execute(request).await?)
    }

    /// Builds the request a call sends.
    fn request<T, A>(
        &self,
        client: &Client<T, A>,
        args: Args<In>,
    ) -> Result<http::Request<Body>, RequestError> {
        let endpoint_path = self.resolved_path().0;
        let full_path = client.route(self.method(), self.id(), &endpoint_path)?;
        let path_pairs = url::path_pairs(&args.path)?;
        let query_pairs = url::query_pairs(&args.query)?;
        let relative = url::join(&full_path, &path_pairs, &query_pairs);
        let uri = url::absolute_url(client.base_url_str(), &relative);
        let uri = http::Uri::try_from(&uri)
            .map_err(|error| RequestError::Encode(format!("invalid URL `{uri}`: {error}")))?;

        let mut builder = http::Request::builder()
            .method(http_method(self.method()))
            .uri(uri);
        for (name, value) in url::header_pairs(&args.headers)? {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|error| RequestError::Encode(format!("invalid header name: {error}")))?;
            let value = HeaderValue::from_str(&value)
                .map_err(|error| RequestError::Encode(format!("invalid header value: {error}")))?;
            builder = builder.header(name, value);
        }

        let (body, content_type) =
            In::Payload::encode(args.payload, self.payload_options().content_type)?;
        let mut request = builder
            .body(body)
            .map_err(|error| RequestError::Encode(error.to_string()))?;
        let mut slots = Vec::new();
        G::slots(&mut slots);
        let keys: Vec<_> = slots
            .iter()
            .filter(|slot| !slot.security.is_empty())
            .map(|slot| slot.key)
            .collect();
        client.authenticate_request(&keys, &mut request);
        if let Some(content_type) = content_type
            && !request.headers().contains_key(header::CONTENT_TYPE)
        {
            request
                .headers_mut()
                .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        }
        Ok(request)
    }
}

/// The `http` method for a Ruse method.
fn http_method(method: Method) -> http::Method {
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
