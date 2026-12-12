# Ruse Plan: After the MVP

This picks up where [`PLAN.md`](./PLAN.md) stops. It's the rest of the feature
set modelled on Effect's HttpApi (`effect/unstable/httpapi` in effect-smol /
Effect 4). Nothing here starts until the MVP is done.

## Principles

The MVP's constraints still hold: Ruse has no macros, and type checking can't
be skipped.

1. **A definition is a function signature.** An endpoint's types describe a
   function `(inputs) -> Result<Responses, Errors>`:
   - the **client** encodes the arguments as an HTTP request and decodes the
     response back into the `Result`;
   - the **server** decodes the request and calls the handler.

   The client, URL builder and test client all come from the same `Endpoint`
   const.
2. **Check at compile time** wherever possible. That includes middleware
   `Provides` and `Requires`.
3. **The core stays platform-agnostic.** Adapters stay thin.

## Decisions

- **Middleware is checked at compile time.** Each endpoint carries a
  type-level list of its middleware, and a `Provided<T>` handler argument
  requires that list to contain `T`. Effect's rule applies: a middleware that
  consumes a value must come before the one that provides it.
- **Middleware and prefixes reach every endpoint regardless of builder order.**
  Prefixes are resolved when an endpoint's group, nest or merge is applied;
  middleware (deferred to §4) will be resolved when the router is validated.
  Effect only applies them to endpoints added earlier; Ruse won't copy that.

## 1. Request and response encodings
- [x] Encodings are marker types in the endpoint's type; the handler reads and
  returns the plain value. A body with no wrapper is JSON.
  - `Json<T>`, `Form<T>`, `Xml<T>` (`xml` feature), `Text<T = String>`,
    `Bytes<T = bytes::Bytes>`, and `Encoded<C, T>` for a custom `Codec`;
  - `Accepts<T, (codec::Json, codec::Form)>`: decoded by `Content-Type`,
    encoded by `Accept` with `Vary: Accept`;
  - `Payload::new().content_type(..)` and `Response::new().content_type(..)`
    override a codec's content type;
  - limits: `Payload::new().max_size(..)` (buffered payloads default to 2 MiB),
    answered with `413`.
- [x] An empty list is sent as no key in a query string, form body or typed
  header, so an absent list field decodes as `[]`. A scalar with
  `#[serde(default)]` keeps its default and an `Option<Vec<T>>` stays `None`.
- [x] Multipart (`multipart` feature, on by default): `Multipart<T>` buffers in
  memory and decodes with serde, with `File`, `Option<File>` and `Vec<File>`
  fields; `MultipartStream<T>` gives the handler `Parts` as they arrive.
  `max_parts`, `max_field_size` and `max_file_size` limits.
- [x] Streaming: `ruse::Body` is the payload for a streamed request and the
  response body for a streamed reply (`Body::from_stream(..).with_length(..)`).
  `Router::handle` takes any `http_body::Body` and returns `Response<Body>`.
- [x] `HEAD` responses keep their status and headers but `Router::handle`
  drops the body, as RFC 9110 requires; a `Content-Length` is kept only if
  an encoder set one. A `HEAD` request with no explicit `HEAD` endpoint is
  served by the matching `GET` endpoint, which an explicit `HEAD` endpoint
  overrides, and a `405` lists `HEAD` in `Allow` wherever `GET` is allowed.
  The implicit route is not documented in OpenAPI. Typed request headers
  decode a list from one comma-separated line or several lines, and a
  non-UTF-8 value is a `400` `headers` decode error.
- [x] A response's fixed headers (`Response::new().header(..)`) are validated
  with the router, so a name or value `http` rejects is a `ValidationError`
  instead of being silently dropped at serve time.
- [x] `Sse<T, E>`: items are `T`, `Event<T>` or `Result<_, E>`; a failure is a
  final `ruse/failure` event. Streams are rejected in errors and on `HEAD`.
- [x] WebSockets: `response::SwitchingProtocols<WebSocket<In, Out, C = Json>>`,
  answered with `WebSocket::on_upgrade(|socket| ..)`. `Socket` has typed
  `recv`/`send`, raw frames and `split`. Adapters run it through the
  `ws::OnUpgrade` extension (`tokio-tungstenite` in `ruse-hyper`,
  `WebSocketPair` in `ruse-workers`). Non-handshakes get `426`.
- [x] OpenAPI: one content entry per media type, binary schemas for bytes and
  files, `x-ruse-stream` for SSE and byte streams, `x-ruse-websocket` on `101`,
  `413` only when a payload has a size limit, `415` only when the payload
  constrains its media type, and `426`. A `handle_raw` endpoint gets neither
  `413` nor `415`, because it reads the body itself.
- [x] `OneOf<(A, B, ..)>`: payloads of different types and encodings in one
  endpoint. The content type picks one and the handler gets a positional
  enum (`one_of::Two`, `Three`, `Four`). Alternatives can't share a content
  type; a binary or streamed alternative is the fallback.
- [x] `Sse::keep_alive(interval)` sends `:` comments through the adapter's
  `ruse::Timer` (Tokio in `ruse-hyper`, `Delay` in `ruse-workers`).
- [x] WebSocket subprotocols: `WebSocket::on_upgrade(..).protocols(&[..])`
  picks the server's first protocol the client offered;
  `Socket::protocol()` reads it.
- [x] Escape hatches:
  - `req.raw()` returns the request's `http::request::Parts`;
  - `.handle_raw(f)` hands the handler a `RawRequest<In>` whose `body` is the
    undecoded `ruse::Body`, with no content-type check or `415`; its OpenAPI
    operation documents the declared payload but never `413` or `415`;
  - `Responses::raw(..)` and `Errors::raw(..)` take an `http::Response<Body>`
    for redirects and other responses the schema doesn't describe;
  - `ResponseExt` adds extra headers and `Set-Cookie` to either union, on
    declared and raw responses alike.
- [x] Cookies: there's no `.cookies()` option, same as Effect.
  `req.cookie(name)` reads a raw cookie, unquoting and percent-decoding it so
  a value set with `ruse::Cookie` round-trips, and
  `ResponseExt::set_cookie` sets one with `ruse::Cookie`. `SameSite::None`
  adds `Secure` automatically. Validated cookies go through `ApiKey` cookie
  security, which stays in the deferred security section (§5).

## 2. Errors
- [x] The `ruse::errors` module: each type is an Effect-style tagged body
  `{"_tag":"NotFound"}` with its status, `HttpStatus`, `Default` and
  serde/specta support:
  - `BadRequest`, `Unauthorized`, `Forbidden`, `NotFound`,
    `MethodNotAllowed`, `NotAcceptable`, `RequestTimeout`, `Conflict`,
    `Gone`, `UnprocessableEntity`, `InternalServerError`,
    `NotImplemented`, `ServiceUnavailable`.

  Each one has a `::no_content()` declaration, and `Response::no_content()`
  marks any `B: Default` body bodyless. The response is just the status, with
  no body or content type, and OpenAPI omits `content`. A `204` or `304`
  response must have a `()` body unless it is a `no_content` declaration;
  validation rejects the rest, and a `204`/`304` decode-error replacement is
  sent with no body and no content type.
- [x] `.on_decode_error::<T>()` replaces the default `400 DecodeError` at
  endpoint, group or router scope, for example with a `422 ValidationError`.
  A router default also reaches endpoints added before it. The most specific
  wins: endpoint, group, merged or nested router, then the router. The
  replacement is a declared response: every endpoint it applies to declares a
  response with its status and body type in `Err`, so both clients see it as
  an ordinary declared error and OpenAPI documents it like one. Validation
  rejects an undeclared replacement and a replacement status that is also
  declared with a different body type. `413` and `415` are unchanged.
- [ ] Middleware errors are added to each endpoint's `Err` tuple, so
  `Errors::new` and `.declared()` accept them. (Deferred with §4.)

## 3. Composition
- [x] `Group::new(id)` with `.with(ErasedEndpoint)`:
  - `.top_level(true)` stops the group's name prefixing `operationId`s (and
    future client namespaces);
  - `.prefix` prefixes every endpoint; `.annotate` describes the group
    itself (the OpenAPI tag description) and `.annotate_endpoints` is a
    default for every endpoint in it;
  - `.on_decode_error::<T>()` sits between the endpoint and the router, and
    `.state(value)` registers a group-scoped value;
  - builder calls resolve when the group is added with `Router::group`, so
    their order doesn't matter;
  - groups become OpenAPI tags (ordered by first appearance) and the group's
    tag comes first on each operation, followed by `OpenAPI::Tags`.
- [x] `Endpoint::prefix`, `Router::nest(prefix, router)` and
  `Router::merge(router)`. A prefix must start with `/` and not end with
  `/`, and a path of `/` under it becomes the prefix. Annotations keep
  their scope, from least to most specific: merged router(s), group defaults,
  endpoint. A router's own annotations describe the router/document and are
  not copied to its endpoints; they become a merged scope when it's merged or
  nested. `ErasedEndpoint::annotation::<K>()` resolves a key and
  `annotation_scopes()` lists every scope. A later annotation with the same
  key replaces an earlier one for single-valued keys, while `get_all` keeps
  every value in insertion order for list-valued consumers such as tags.
- [x] `Router::fallback(handler)`: answers unmatched paths instead of the
  `404` (`405` is unchanged) and stays out of OpenAPI. A nested router's
  fallback applies under its prefix, a merged one at its root, and the
  longest prefix wins. The prefix is matched segment by segment, so it may
  declare `:params` like the routes under it. Two fallbacks at the same
  prefix fail validation.
- [x] `State<T>`: `Router::state` and `Group::state` register a cloneable
  value by type, and `Endpoint::handle_state` (or `handle_raw_state`) takes
  `State<S>` before the request. The most specific scope wins: group, merged
  or nested router, then the router. Validation rejects an endpoint whose state
  type isn't provided. Closures remain how handlers share values without a
  declared type.
- [x] Async router construction: builders stay sync. `ruse_workers::App::lazy`
  gets each request's `worker::Env`, so a router can be built from bindings,
  and its future needn't be `Send` (an isolate is one thread). It builds and
  validates the router once per isolate and reuses it, and
  `ruse_hyper::serve(listener, build().await)` needs no helper.

## 4. Middleware (compile-time checked)

Deferred: typed middleware would put middleware into endpoint types and hurt
client composability. [`PLAN-MIDDLEWARE.md`](./PLAN-MIDDLEWARE.md) compares the
options; the items below wait for a decision there. The untyped
`ServerLayer` (§8) already covers server-only behaviour.

- [ ] ```rust
      trait Middleware {
          type Provides;   // a type-level list
          type Requires;   // a type-level list
          type Errors;     // added to the endpoint's error union
          const SECURITY: &'static [SecurityScheme];
          async fn call(&self, req: Request, next: Next) -> Result<Response, Self::Errors>;
      }
      ```
- [ ] The `Provided<T>` extractor, bound by `M: Contains<T, Idx>` (the HList
  index trick). `Requires` is checked against the middleware ordered after it.
- [ ] For group and router middleware to reach each endpoint's type, `Group`
  and `Router` must be generic and rewrite each endpoint's type when it's
  added.
- [ ] Each middleware can have a client-side counterpart, e.g. one that adds an
  auth header.

## 5. Security

Deferred with §4; see [`PLAN-MIDDLEWARE.md`](./PLAN-MIDDLEWARE.md).

- [ ] Schemes:
  - `Bearer` (with `bearerFormat`)
  - `Basic`, which yields `Credentials { username, password: Redacted }`
  - `ApiKey { in: Header | Query | Cookie, key }`
- [ ] A middleware can list several schemes, tried in order.
- [ ] `Redacted<T>` hides credentials from `Debug` output and logs.
- [ ] OpenAPI gets `securitySchemes`, a per-operation `security` list, and
  description annotations.
- [ ] `set_security_cookie(scheme, value)` sets a cookie that is HttpOnly and
  Secure by default.

## 6. OpenAPI additions
- [x] Router-level annotations fill the document: `Description` and
  `Summary` (`info`), `License`, `Servers`, `ExternalDocs` and
  `AdditionalSchemas` (extra components for types no endpoint references).
  `Info` keeps the title and version. Only the top router's `Description`,
  `Summary`, `License`, `Servers`, `ExternalDocs`, document `Override` and
  `Transform` reach the document; on a merged or nested router they stay
  endpoint defaults (or have no effect). `AdditionalSchemas` is the exception:
  its lists are additive across every merged and nested scope, deduplicated by
  schema identity.
  - `ExternalDocs` also applies to a group's tag and an endpoint's
    operation; a group `Description` is its tag description.
  - `Servers` and `AdditionalSchemas` borrow a `'static` list instead of
    copying it, so both are `const fn`s and nothing is allocated.
    `Servers` takes `&'static [Server; N]`, so a `const`, a `static` or
    an inline array such as `&[Server { .. }]` works. `AdditionalSchemas`
    takes `&'static [Schema]`: pass a `const SCHEMAS: &[Schema]` or, inline,
    `const { &[Schema::of::<T>()] }` because a `const fn` call is not
    promoted on its own. `Annotation::list`/`Annotation::as_list` hold a
    list as a `'static` array without a box.
- [x] `Override(&'static str)` deep-merges a JSON object into the router's
  document, a group's tag or an endpoint's operation; invalid JSON is a
  `ruse_openapi::Error`. `Transform(fn(&mut serde_json::Value))` runs after
  the overrides, at the same three scopes. Every override or transform at a
  scope runs, in annotation order, from least to most specific.
- [x] Request parts and request bodies use the serde *deserialize* shape and
  response bodies and headers the *serialize* shape, so a field with
  `skip_serializing_if` stays required as input. A type whose two shapes
  differ becomes `<name>_Serialize` / `<name>_Deserialize` when both
  directions use it; a type used in one direction keeps its plain component
  name.
- [x] Scalar, with bundled and CDN modes and themes. `Docs::new` rejects a
  docs path containing `:parameters`, which would mount a route with no path
  input.
- [x] Swagger UI, with bundled and CDN modes, a syntax-highlighting theme and
  Swagger's own configuration; the CDN assets are pinned and SHA-384 checked.
  Its `Docs::new` rejects a docs path containing `:parameters` too.

## 7. Client and testing
- [x] `ruse::client` is platform-agnostic: a `Transport` returns an
  `http::Response`, and `Client` adds `base_url`, request and response
  transformations, `Routes::of(&router)` for group and `nest` prefixes, and
  `max_response_size` (2 MiB by default) for buffered response bodies.
  `ENDPOINT.call(&client, args)` returns
  `Result<Responses<..>, ClientError<Errors<..>>>`, `call_with_raw` also
  returns the response parts, and `call_raw` returns the
  `http::Response<Body>` without decoding or a size limit. Declared errors,
  the default `400 DecodeError`, an oversized body (`TooLarge`) and undeclared
  statuses are the `ClientError` variants.
- [x] `ruse-client`: `ReqwestTransport` and `client(base_url)`, with buffered
  request and response bodies on `wasm32` where `fetch` needs them.
- [x] `ENDPOINT.url(&path, &query)` builds typed relative URLs with the
  client's path and query encoding; `try_url` reports a value it can't
  encode, and `.`/`..` path segments are escaped as `%2E`/`%2E%2E`.
- [x] The client decodes a bodyless response (`204`, `304`, `no_content` or
  any `HEAD` response) from its typed headers, building the body value from
  `()` or the `no_content` default rather than decoding a body.
- [x] `ruse::test::client(router)`: a typed in-memory client that panics on
  an invalid router. `Responses` and `Errors` gain
  `get/take/is::<T, _>()` for their declared types.
- [x] Typed headers decode only the names the declaration has fields for, on
  both the client's response and the server's request, so a
  `#[serde(deny_unknown_fields)]` struct works while `content-type`,
  `content-length` and other transport headers are present. A typed request
  header that fails to serialize is `ClientError::Encode` rather than a
  silently missing header, and a declared response header whose value isn't
  UTF-8 is `ClientError::Decode`.
- [x] `ruse-typescript` generates one self-contained `.ts` module from
  `generate(&router, Config)`: the specta types, a `urls` helper, and
  `createClient` grouped like the router. Each method takes the declared path,
  query, headers and payload plus `init`, and resolves to a discriminated union
  of every declared response and error, plus the default `400 DecodeError`
  when nothing replaces it. Multipart, streams, SSE, WebSockets, `OneOf` and
  XML/custom codecs are omitted with a generated note; `OpenAPI::Exclude`
  doesn't affect it. A `Payload::content_type` or `Response::content_type`
  override is only the `Content-Type` header the client sends or expects: the
  codec comes from the body's own media types (`BodyMeta::codec_media`), so a
  `Json<T>` body declared as form or as a vendor JSON type is still JSON and a
  `Form<T>` body stays a form, like the Rust server and client.

## 8. Runtime and platforms
- [x] `.uninterruptible()`: `Endpoint::uninterruptible()` (const) and
  `Group::uninterruptible(bool)` mark the work to finish after the client
  disconnects. The router runs decode, handler and encode on the adapter's
  `ruse::Spawner` and waits for the result; without one it runs inline.
  `ruse-hyper` spawns a Tokio task and `ruse-workers` uses
  `Context::wait_until`, which `App::handle` now takes. The guarantee covers
  the handler, not a streamed or WebSocket response body.
- [x] `ruse-tracing`: `Router::layer(impl ServerLayer)` is the untyped server
  layer: it sees the matched endpoint (or none for `404`/`405`/fallback), the
  request metadata and the inner future, and never appears in types, clients
  or specs. `ruse_tracing::Tracing` opens one `request` span with
  `http.request.method`, `url.path`, `http.route`, `ruse.operation_id`,
  `ruse.group`, `ruse.summary` (`openapi` feature) and `otel.name`, and
  records `http.response.status_code`. The level is configurable (default
  INFO) and headers are off by default. Handlers don't need
  `#[tracing::instrument]`.
- [x] `ruse-workers` adapter for Cloudflare Workers, with the deployment
  example in `examples/workers`.

## Suggested order

1. Encodings and escape hatches
2. Errors
3. Composition and `State`
4. Middleware and security
5. OpenAPI additions and UIs
6. Client, URL builder and test client
7. Tracing, `uninterruptible` and Workers

## Open questions

- **CDN configuration** (from `TODO`): is this per-endpoint cache headers (an
  annotation) or generating config for a CDN?

## Non-goals

- Effect's `Layer` system. We use `State`, closures and async construction.
- Copying Effect's quirks: middleware and prefixes that only apply to
  endpoints added earlier, and catch-all routes declared as endpoints.