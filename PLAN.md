# Ruse Plan

Ruse is a typesafe Rust web framework. Its feature set is modelled on Effect's
HttpApi (`effect/unstable/httpapi` in effect-smol / Effect 4). This document lists
what we're taking from it, how each piece maps onto the shape in
`examples/basic/src/main.rs`, and the order we'll build it in.

## Principles

1. **The definition is separate from the implementation.** An `Endpoint` const
   describes the route, its inputs, outputs and metadata. It has no handler code,
   so a client crate can depend on it without depending on the server.
2. **A definition is a function signature.** Each endpoint's types define a
   function `(inputs) -> Result<Responses, Errors>`:
   - the **client** turns the arguments into an `http::Request` and decodes the
     `http::Response` back into the `Result`;
   - the **server** decodes the `http::Request` into the same arguments and calls
     the handler.

   Calling an endpoint through the client should feel like calling the handler
   directly. Everything else (OpenAPI, URL builder, test client, tracing) is
   derived from the same definition.
3. **Types live in type parameters, metadata lives in the value.** Builder calls
   like `.path::<P>()` change the endpoint's type parameters (this works in a
   `const fn`), and the const value holds runtime metadata such as annotations
   and statuses. This resolves the concern in `DUMP` about not being able to
   attach runtime information to bodies, responses and errors.
4. **The core doesn't know about OpenAPI.** Annotations are a typed key/value map.
   `ruse-openapi`, `ruse-tracing` and others define their own keys and read them
   through reflection.
5. **Check at compile time.** That covers path params against the pattern,
   whether middleware provides what a handler needs, payloads on bodyless methods,
   and the error union.
6. **Stay platform-agnostic.** The core is an `http::Request -> http::Response`
   service. `ruse-hyper` and `ruse-workers-rs` are thin adapters.

## Decisions

| # | Question | Decision |
|---|---|---|
| 1 | One hierarchy or two? | Keep definitions (`Endpoint` consts, optionally grouped) separate from implementations (`Router`). The endpoint's signature is the wire contract (principle 2). Reflection for OpenAPI runs over the `Router`. |
| 2 | Middleware `Provides` checking | **Compile time.** Endpoints carry a type-level list of middleware, and handler extractors require that list to contain the type they need. |
| 3 | Where status codes come from | Each type gets a default from a trait (`impl HttpStatus for NotFound { const STATUS: StatusCode = NOT_FOUND; }`), and an endpoint can override it (`Response::status::<T>(404)`). A response type with no status uses `200`, an error type with no status uses `500`, and an endpoint with no declared success responds `204 No Content`. |
| 4 | Payload on GET | Same as Effect. For bodyless methods (`GET`, `HEAD`, `OPTIONS`) the payload must be **one flat record** of string-encodable fields. It's decoded from the query string, sent by the client as query params, and documented in OpenAPI as `in: query` parameters. Multiple payloads or non-record payloads on these methods are a compile error. Body methods default to JSON. |

## Target API

```rust
// ---- definitions crate (shared by the server and clients) ----

#[derive(ruse::Params)]            // provides const FIELDS for the path check
pub struct UserPath { id: u32 }

#[derive(serde::Deserialize, serde::Serialize, specta::Type)]
pub struct UserQuery { page: Option<u32>, tags: Vec<String> } // ?tags=a&tags=b

pub const GET_USER: Endpoint</* see "Writing const types" below */> =
    Endpoint::get("getUser", "/users/:id")      // the identifier is required
        .path::<UserPath>()                     // compile error if it doesn't match ":id"
        .query::<UserQuery>()
        .headers::<CommonHeaders>()             // names are matched lowercase
        .middleware::<Auth>()                   // adds Provides, errors and security
        .responses((
            Response::ok::<User>(),
            Response::status::<String>(206).text("text/csv"),
        ))
        .errors((errors::NotFound, errors::Unauthorized::no_content()))
        .annotate(openapi::Summary, "Get a user")
        .annotate(openapi::Deprecated, false);

pub const CREATE_USER: Endpoint<..> = Endpoint::post("createUser", "/users")
    .payloads((
        Payload::json::<CreateUser>().headers::<JsonHeaders>(),
        Payload::form::<CreateUser>(),
        Payload::multipart::<CreateUserUpload>().limits(Limits::default()),
    ))
    .responses((Response::created::<User>().headers::<LocationHeader>(),))
    .errors((ValidationError,));                // status comes from `impl HttpStatus`

// ---- server ----

async fn get_user(
    req: Request<GetUserReq>,            // .path / .query / .headers / .payload / .raw()
    Provided(user): Provided<CurrentUser>, // compile error unless some middleware provides it
    State(db): State<Db>,
) -> Result<Responses<GetUserRes>, Errors<GetUserErr>> { .. }

let router = Router::new()
    .group(
        Group::new("users")
            .prefix("/users")
            .annotate(openapi::Description, "User management")
            .with(GET_USER.handle(get_user))
            .with(CREATE_USER.handle(create_user).uninterruptible()),
    )
    .nest("/v2", v2_router)
    .merge(admin_router)
    .middleware::<Logger>()
    .on_decode_error(|e: DecodeError| ValidationError::from(e)) // replaces the default 400
    .fallback(not_found)
    .state(db)
    .build()?;                          // middleware and prefixes are applied here

let spec = ruse_openapi::generate(&router, ruse_openapi::Info::new("My API", "1.0.0"));
let router = router.with(ruse_openapi::scalar("/docs", &spec));
ruse_hyper::serve("0.0.0.0:3000", router).await?;

// ---- client ----

let client = ruse_client::Client::new("https://api.example.com");
let user: Result<Responses<..>, ClientError<Errors<..>>> =
    GET_USER.call(&client, GetUserReq { path, query, headers }).await;
let url = GET_USER.url(&path, &query);  // typed URL builder
```

## Feature inventory

Each item gives the Effect feature, then the Ruse design. Checkboxes track
progress.

### 1. Endpoint definition (core)
- [ ] `Endpoint::{get,post,put,patch,delete,head,options}(identifier, path)`. The
  identifier becomes the OpenAPI `operationId`, the client method name and the
  tracing span name. It's required: the two `Endpoint::new` calls in the example
  currently disagree on this.
- [ ] Type parameters for path, query, headers, payloads, responses, errors and
  middleware, all set through `const fn` builder methods.
- [ ] `.prefix("/x")` on endpoints.
- [ ] `.annotate(key, value)` with `trait Annotation { type Value: 'static; }`.
  Values must be const-constructible (`&'static` data and `fn` pointers are fine).
- [ ] Path pattern parsing in a `const fn`. `#[derive(Params)]` provides
  `const FIELDS: &[&str]`, and a const assertion fails the build when fields are
  missing or extra. This answers the TODO about type-safe path params.
- [ ] Catch-all routes through `Router::fallback`. They're left out of OpenAPI.

### 2. Request decoding
- [ ] Path, query and headers decode from strings ("string tree" codecs) via
  serde. A `Vec<T>` accepts repeated keys and `Option<T>` makes a key optional.
- [ ] Header names are lowercased before matching.
- [ ] Payload encodings:
  - `json` (the default for body methods)
  - `form` (urlencoded)
  - `text`
  - `bytes`
  - `multipart`: files are saved to disk, with size and count limits
  - `multipart_stream`

  Each encoding can override its content type (`.content_type("…")`).
- [ ] With several payloads, the request's `Content-Type` picks one and the
  handler receives an enum, `Payloads<(A, B, C)>`. Each payload can declare
  typed headers (Ruse addition).
- [ ] Bodyless methods: the payload must be one flat record decoded from the
  query string (Decision 4), enforced through a trait bound on
  `Endpoint<Method = Get, ..>::payloads`.
- [ ] Raw access: `req.raw()` returns the `http::Request` parts, and
  `.handle_raw(f)` skips payload decoding and passes the body stream.
- [ ] Cookies: there's no `.cookies()` option, same as Effect. Validated cookies go
  through the `ApiKey` cookie security scheme, and unvalidated cookies are read
  through `req.raw().cookies()`.

### 3. Responses
- [ ] `Response::{ok, created, accepted, no_content, ..}` and
  `Response::status::<T>(code)`. Each status's default comes from `HttpStatus`
  (Decision 3).
- [ ] Response encodings: `json` (default), `text` (with a custom type such as
  `text/csv`), `bytes` and `form`.
- [ ] `()` (or any unit-like body) gives an empty response. `Response::empty(code)`
  is also available.
- [ ] Typed response headers for each response (Ruse addition).
- [ ] Streaming:
  - `Response::sse::<Event, Err>()`, with typed events, a typed failure sent as a
    reserved failure event, and a data-only mode;
  - `Response::stream()` returning `impl Stream<Item = Bytes>`.

  Both appear in OpenAPI.
- [ ] Response descriptions come from `.annotate(openapi::Description, ..)` on the
  `Response`, defaulting to `"Success"`.
- [ ] Escape hatches:
  - `Response::raw(http::Response)` for redirects and one-off responses, left out
    of the schema;
  - `ResponseExt` for extra headers and `Set-Cookie` that the schema doesn't
    describe.

### 4. Errors
- [ ] `Errors<(A, B, ..)>` is an error union. `From<A>` lets `?` work, and
  middleware errors are added to the union automatically.
- [ ] The error type parameter defaults to `Infallible`. This answers the TODO:
  the error type stays, because OpenAPI error responses and typed client
  `Result`s depend on it, but simple endpoints don't have to name it.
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
- [ ] A built-in `DecodeError { message }` responds with `400` and is documented
  on every operation. `.on_decode_error(fn)` replaces it at endpoint, group or
  router scope; when it's replaced, the replacement's type and status are what
  OpenAPI shows.

### 5. Routing and composition
- [ ] `Group::new(id)` with `.top_level(true)`. A top-level group doesn't prefix
  operationIds or client namespaces with its name.
- [ ] `Group` takes `.prefix`, `.middleware`, `.annotate` and
  `.annotate_endpoints`, all resolved at `build()`. Effect only applies these to
  endpoints added *before* the call; Ruse doesn't copy that behaviour.
- [ ] `Router::nest(prefix, router)` and `Router::merge(router)`. Annotations
  keep their scope, from least to most specific: router, merged router, group,
  endpoint.
- [ ] `Router::endpoints()` is reflection: each `EndpointMeta` carries merged
  annotations, the middleware list and responses grouped by status. OpenAPI, the
  test client and tracing are built on it.
- [ ] `Router::build()` fails on duplicate routes or identifiers.

### 6. Middleware (compile-time checked)
- [ ] ```rust
      trait Middleware {
          type Provides;   // a type-level list
          type Requires;   // a type-level list
          type Errors;     // added to the endpoint's error union
          const SECURITY: &'static [SecurityScheme];
          async fn call(&self, req: Request, next: Next) -> Result<Response, Self::Errors>;
      }
      ```
- [ ] Endpoints carry the type-level list `M`. `Provided<T>` is an extractor bound
  by `M: Contains<T, Idx>` (the HList index trick). Each middleware's `Requires`
  is checked the same way against the middleware ordered *after* it: Effect's
  rule is that a consumer comes before its provider.
- [ ] Middleware attached at router or group scope has to reach each endpoint's
  type. Group and router middleware therefore apply through a type-changing
  builder (`Group<M>`), not at runtime. See the open questions.
- [ ] Each middleware can have a client-side counterpart (`requiredForClient` in
  Effect), e.g. one that attaches auth headers to client requests.

### 7. Security
- [ ] Schemes:
  - `Bearer` (with `bearerFormat`)
  - `Basic`, which yields `Credentials { username, password: Redacted }`
  - `ApiKey { in: Header | Query | Cookie, key }`
- [ ] Credentials are wrapped in `Redacted<T>`, which doesn't appear in `Debug`
  output or logs.
- [ ] A middleware can list several schemes, tried in order.
- [ ] OpenAPI gets `securitySchemes` and a per-operation `security` list, plus
  description annotations.
- [ ] `set_security_cookie(scheme, value)` sets a cookie that is HttpOnly and
  Secure by default.

### 8. Handler runtime
- [ ] `State<T>` extractor and async router construction.
- [ ] `.uninterruptible()`: the handler runs to completion even if the client
  disconnects (`tokio::spawn`, or the platform's equivalent).
- [ ] Automatic request spans. Each span carries the identifier, method, route
  and status, plus the summary read from annotations, so handlers don't need
  `#[tracing::instrument]`. This lives in `ruse-tracing` or behind a feature flag.

### 9. OpenAPI (`ruse-openapi`, OpenAPI 3.1)
- [ ] Schemas come from `specta::Type`, and named types become `$ref` components.
- [ ] Annotations:
  - Router: Title, Version, Description, License, Summary, Servers, Override,
    Transform (`fn(&mut Spec)`), AdditionalSchemas
  - Group: Description, ExternalDocs, Override, Transform, Exclude
  - Endpoint: Description, Summary, Deprecated, ExternalDocs, Override,
    Transform, Exclude
  - Security: Description, Format
- [ ] Docs UIs: Scalar (with a CDN option and themes) and Swagger, both served at
  `/docs`.

### 10. Client and testing
- [ ] `ruse-client`:
  - `ENDPOINT.call(&client, req)` returns
    `Result<Responses<..>, ClientError<Errors<..>>>`;
  - options for `base_url`, transforming requests and responses, and a response
    mode (decoded / decoded plus raw / raw only).
- [ ] `ENDPOINT.url(&path, &query)` builds typed URLs.
- [ ] `ruse::test::client(router)`: an in-memory client that calls the router
  directly, with no network.
- [ ] A TypeScript client generated through specta (stretch goal).

## Phases

1. **Core types.** `Method`, `Endpoint` builder with type-changing generics,
   annotations, const path check, `HttpStatus`, `Responses` and `Errors` unions,
   and `Router` as an `http` service. Then fix `examples/basic` so it compiles.
2. **Encodings.** Request decoding (path, query, headers, JSON, form, text,
   bytes, bodyless-method payloads), response encoding (JSON, text, bytes, empty,
   typed headers), `DecodeError` and `ruse::errors`.
3. **Adapters.** `ruse_hyper::serve` accepting `&str`, `(Ipv4Addr, u16)`,
   `(Ipv6Addr, u16)`, `(IpAddr, u16)` and `TcpListener` (an `IntoListener` trait);
   `ruse-workers-rs` bridge; `ruse::test::client`.
4. **Composition.** `Group`, prefixes, `nest`, `merge`, `fallback`, reflection
   (`Router::endpoints()`), `build()` validation and `State`.
5. **Middleware and security.** The `Middleware` trait, type-level lists,
   `Provided<T>`, `Requires` ordering, middleware errors in the union,
   `on_decode_error`, Bearer, Basic, ApiKey and `Redacted`.
6. **`ruse-openapi`.** Spec generation, annotation keys, and the Scalar and
   Swagger UIs.
7. **`ruse-client`.** Endpoint `.call`, URL builder, client-side middleware.
8. **Advanced bodies.** Multipart (saved and streaming), SSE, byte streams,
   `handle_raw`, `uninterruptible`.
9. **Tracing** (`ruse-tracing`) and an optional TypeScript client through specta.

## Open questions

- **Writing const types.** A `const` can't use `_`, so a full
  `Endpoint<Request<P, Q, H, (..)>, (..), (..), M>` type is painful to write out.
  Options:
  - (a) a `ruse::endpoint!` macro that infers the type;
  - (b) a type alias for each endpoint;
  - (c) `#[ruse::endpoint]` on the handler's signature, generating the const (the
    "handler is the schema" sugar for principle 2).

  Pick one in phase 1.
- **Group middleware at compile time.** For router or group middleware to reach
  each endpoint's `M`, `Group` and `Router` must be generic and rewrite each
  endpoint's type when it's added. We need to confirm this stays ergonomic. If it
  doesn't, only endpoint-level middleware is compile-time checked, and group
  middleware is checked when `build()` runs.
- **Async `fn` in traits** (`Middleware::call`, handlers) versus boxed futures,
  given the `rust-version = 1.85` MSRV and the Workers target (no `Send`).
- **CDN configuration** (from `TODO`): there's nothing equivalent in Effect. Is
  this about cache headers per endpoint (an annotation) or about generating config
  for a CDN?

## Non-goals (for now)

- Effect's `Layer` system. We use plain Rust: `State`, closures and async
  construction.
- Mirroring Effect's quirks: middleware and prefixes that only apply to
  previously added endpoints, and catch-all routes declared as endpoints.