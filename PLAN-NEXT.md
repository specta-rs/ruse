# Ruse Plan: After the MVP

This picks up where [`PLAN.md`](./PLAN.md) stops. It's the rest of the feature
set modelled on Effect's HttpApi (`effect/unstable/httpapi` in effect-smol /
Effect 4). Nothing here starts until the MVP is done.

## Principles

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
- **Middleware and prefixes are applied at `build()`**, so they reach every
  endpoint. Effect only applies them to endpoints added earlier; Ruse won't
  copy that.

## 1. Request and response encodings
- [ ] Payload encodings:
  - `form` (urlencoded)
  - `text`
  - `bytes`
  - `multipart`: files saved to disk, with size and count limits
  - `multipart_stream`

  Each can override its content type.
- [ ] Several payloads per endpoint with `.payloads((..))`. The request's
  `Content-Type` picks one and the handler gets an enum. Each payload can
  declare typed headers.
- [ ] Response encodings: `text` with a custom type such as `text/csv`,
  `bytes` and `form`. `Response::empty(code)`.
- [ ] Streaming:
  - `Response::sse::<Event, Err>()`, with typed events, a typed failure sent as
    a reserved failure event, and a data-only mode;
  - `Response::stream()` returning `impl Stream<Item = Bytes>`;
  - streaming request bodies.
- [ ] Escape hatches:
  - `req.raw()`;
  - `.handle_raw(f)`, which skips body decoding;
  - `Response::raw(http::Response)` for redirects;
  - `ResponseExt` for extra headers and `Set-Cookie` the schema doesn't
    describe.
- [ ] Cookies: there's no `.cookies()` option, same as Effect. Validated
  cookies go through `ApiKey` cookie security, and raw cookies through
  `req.raw()`.

## 2. Errors
- [ ] The `ruse::errors` module:
  - `BadRequest`
  - `Unauthorized`
  - `Forbidden`
  - `NotFound`
  - `MethodNotAllowed`
  - `NotAcceptable`
  - `RequestTimeout`
  - `Conflict`
  - `Gone`
  - `UnprocessableEntity`
  - `InternalServerError`
  - `NotImplemented`
  - `ServiceUnavailable`

  Each one also has a `::no_content()` variant.
- [ ] `.on_decode_error(fn)` replaces the default `400` at endpoint, group or
  router scope, for example with a `422 ValidationError`. OpenAPI shows the
  replacement.
- [ ] Middleware errors are added to each endpoint's error union (their IDs
  join the endpoint's `L::IDS`).

## 3. Composition
- [ ] `Group::new(id)`:
  - `.top_level(true)` stops the group's name prefixing `operationId`s and
    client namespaces;
  - `.prefix`, `.middleware`, `.annotate` and `.annotate_endpoints`;
  - groups become OpenAPI tags.
- [ ] `Endpoint::prefix`, `Router::nest(prefix, router)` and
  `Router::merge(router)`. Annotations keep their scope, from least to most
  specific: router, merged router, group, endpoint.
- [ ] `Router::fallback(handler)`: a catch-all route, left out of OpenAPI.
- [ ] `State<T>` extractor and async router construction.

## 4. Middleware (compile-time checked)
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
  added. If that turns out unergonomic, the fallback is checking group
  middleware when `build()` runs.
- [ ] Each middleware can have a client-side counterpart, e.g. one that adds an
  auth header.

## 5. Security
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
- [ ] Router-level annotations: Description, License, Summary, Servers,
  ExternalDocs and AdditionalSchemas.
- [ ] `Override` (merges JSON into the output) and `Transform`
  (`fn(&mut Spec)`) at router, group and endpoint level.
- [ ] Scalar (with a CDN option and themes) and Swagger UIs.

## 7. Client and testing
- [ ] `ruse-client`:
  - `ENDPOINT.call(&client, req)` returns
    `Result<Responses<..>, ClientError<Errors<..>>>`;
  - options for `base_url`, transforming requests and responses, and a response
    mode (decoded / decoded plus raw / raw only).
- [ ] `ENDPOINT.url(&path, &query)` builds typed URLs.
- [ ] `ruse::test::client(router)`: a typed in-memory client.
- [ ] A TypeScript client generated through specta.

## 8. Runtime and platforms
- [ ] `.uninterruptible()`: the handler runs to completion even if the client
  disconnects.
- [ ] `ruse-tracing`: automatic request spans carrying the identifier, method,
  route and status, plus annotations such as the summary. Handlers don't need
  `#[tracing::instrument]`.
- [ ] `ruse-workers-rs` adapter for Cloudflare Workers, where futures aren't
  `Send`.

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
- **The `#[ruse::endpoint]` macro on handler signatures**, if the MVP doesn't
  pick it.

## Non-goals

- Effect's `Layer` system. We use `State`, closures and async construction.
- Copying Effect's quirks: middleware and prefixes that only apply to
  endpoints added earlier, and catch-all routes declared as endpoints.