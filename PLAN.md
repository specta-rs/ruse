# Ruse Plan: MVP

Get simple HTTP working end to end:

1. define typed endpoints;
2. have the compiler infer and check handler types;
3. validate requests at runtime;
4. serve an OpenAPI document generated from exactly the same definitions.

Everything else (middleware, security, client, streaming, other body encodings,
groups and nesting, docs UIs, tracing, Workers) is in [`PLAN-NEXT.md`](./PLAN-NEXT.md).

The MVP only builds a subset, but its type design has to leave room for that
plan. In particular, an endpoint definition must hold enough information for a
client to encode requests later.

## Goals

1. **Typed endpoint definitions.** An `Endpoint` const declares the method,
   path, path params, query, headers, payload, responses (status, body and typed
   headers) and errors. It contains no handler code.
2. **Type inference.** The handler's argument and return types come from the
   endpoint. Writing a handler that doesn't match is a compile error with a
   readable message.
3. **Validation.** Mistakes the compiler can catch, it does. The rest is
   rejected at runtime with a consistent, documented `400`.
4. **Better OpenAPI than what exists today.** The spec comes from the same
   types and values that drive runtime behaviour. There's nothing to annotate
   twice, so the spec can't drift from the code.

## Decisions carried into the MVP

- **The definition is separate from the implementation.** An `Endpoint` const
  is pure data and types; `ENDPOINT.handle(f)` attaches the implementation.
- **Types live in type parameters, metadata lives in the value.** `.path::<P>()`
  and similar `const fn` builder calls change the type parameters. The const
  value carries annotations and status codes.
- **Status codes:** a body's default status comes from
  `#[ruse(status = 404)]` on its `#[derive(Body)]`, which implements
  `trait HttpStatus { const STATUS: StatusCode; }`. An endpoint can override
  it with a named constructor or `Response::status::<T>(code)`. Without a
  status, responses default to `200`, errors to `500`, and an endpoint with
  no responses to `204 No Content`.
- **Responses and errors are tuple unions:** `Responses<(A, B)>` and
  `Errors<(A, B)>`. Handlers build them with `.into()` and `?`:
  - `#[derive(ruse::Body)]` gives each body type `const ID: u128`, a hash of
    its type path. Generic bodies like `Vec<T>` and `WithHeaders<T, H>`
    derive their ID from their parts.
  - There's one blanket impl, `impl<L: List, T: Body> From<T> for Responses<L>`
    (the same for `Errors<L>`). The `T: Body` bound is what avoids a clash
    with core's `impl<T> From<T> for T`, so `Responses` and `Errors` must
    never implement `Body`.
  - Inside `from`, `const { assert!(contains(L::IDS, T::ID), ..) }` rejects
    a type the endpoint didn't declare. Endpoint construction rejects a tuple
    that lists the same body type twice, so `.into()` is never ambiguous.
  - The membership error only appears after monomorphisation, so
    `cargo build` reports it and `cargo check` and rust-analyzer don't.
  - A foreign error type, such as `sqlx::Error`, can't implement `Body`
    (orphan rule), so it's wrapped in a local type or converted first.
  - The encoder uses the stored ID to find the declared response (status,
    headers, encoding) at runtime.
- **Payload on bodyless methods** follows Effect: on `GET`, `HEAD` and
  `OPTIONS` the payload must be one flat record, decoded from the query string
  and documented as `in: query` parameters. Anything else is a compile error.
- **Annotations are a typed key/value map**
  (`trait Annotation { type Value; }`). The core crate doesn't know about
  OpenAPI; `ruse-openapi` defines its own keys.

## Scope

### In
- **Endpoint builder:**
  - `Endpoint::{get, post, put, patch, delete, head, options}(identifier, path)`.
    The identifier is required and becomes the `operationId`.
  - `.path::<P>()`, `.query::<Q>()`, `.headers::<H>()`, `.payload(Payload::json::<B>())`
  - `.responses((..))` and `.errors((..))` share one vocabulary:
    - `Response::of::<T>()` uses the status from `T: HttpStatus`;
    - named constructors set it explicitly: `ok`, `created`, `accepted`,
      `no_content`, `bad_request`, `unauthorized`, `forbidden`,
      `not_found`, `conflict`, `unprocessable` and `internal_error`;
    - `Response::status::<T>(code)` sets any other status;
    - any of these can take `.headers::<H>()`, which turns the body type into
      `WithHeaders<T, H>` so the handler must supply the headers.
  - `.annotate(key, value)` works on endpoints, payloads and responses.
  - Type shape: `Endpoint<In, Out = (), Err = Infallible>`, where
    `Input<Path = (), Query = (), Headers = (), Payload = ()>` collects the
    request parts.
  - Definitions can be consts, or inline expressions that end in `.handle(f)`.
    `.handle(f)` returns an `ErasedEndpoint`, which `Router::with` accepts.
    A handler can be reused for any endpoint with matching types.
- **Compile-time checks** (checked with `trybuild` compile-fail tests):
  - the path pattern's `:params` must match the fields of `P`, checked by a
    `const fn` against `const FIELDS` from `#[derive(ruse::Params)]`;
  - a payload on `GET`, `HEAD` or `OPTIONS` must be a single flat record;
  - the handler's signature must match the endpoint;
  - the handler can only return declared response and error types (the union
    membership assert, at `cargo build`);
  - the same status code can't be used twice in one endpoint;
  - the same body type can't be declared twice in one endpoint.
- **Handler shape:**
  `async fn(Request<E>) -> Result<Responses<R>, Errors<X>>`.
  - `Request<E>` exposes `.path`, `.query`, `.headers` and `.payload`.
  - Responses and errors are tuple unions (see "Decisions"), so
    `Ok(user.into())` and `?` work. `Responses::empty()` is for endpoints
    with no responses (`204`).
  - The error type parameter defaults to `Infallible`, and
    `ruse::Result<T, E = Errors<()>>` lets handlers without errors leave
    `E` out.
  - `.handle()` accepts closures, which is how the MVP shares state.
- **Runtime decoding:**
  - path, query and headers decode from strings via serde. `Vec<T>` accepts
    repeated keys and `Option<T>` makes a key optional;
  - header names are lowercased before matching;
  - bodies decode as JSON. A wrong `Content-Type` returns
    `415 Unsupported Media Type`.
- **Runtime encoding:** responses are JSON or empty, with typed response
  headers.
- **Errors:** a built-in `DecodeError { message, location }` that responds
  with `400` and is documented on every operation.
- **Router:**
  - `Router::new().with(endpoint)`;
  - method and path matching, with automatic `404` and `405`;
  - duplicate routes or identifiers are an error. There's no separate
    `build()`: `serve` and `ruse_openapi::generate` both validate;
  - the core is an `http::Request -> http::Response` service, so tests call it
    directly.
- **Adapter:** `ruse_hyper::serve(addr, router)` accepts `&str`,
  `(Ipv4Addr, u16)`, `(Ipv6Addr, u16)`, `(IpAddr, u16)` and `TcpListener`,
  through an `IntoListener` trait.
- **`ruse-openapi`:**
  - `ruse_openapi::generate(&router, Info { title, version })` produces an
    OpenAPI 3.1 document;
  - `ruse_openapi::json_endpoint("/openapi.json", spec)` serves it;
  - annotations: endpoint `Summary`, `Description`, `Deprecated`, `Tags` and
    `Exclude`; `Description` on responses and payloads.

### Out (see `PLAN-NEXT.md`)
- form, text, bytes and multipart bodies;
- several payloads per endpoint (the `.payloads((..))` tuple). The MVP has
  only `.payload(..)`, but its types should extend to a tuple;
- streaming and SSE;
- middleware and security;
- `State<T>`, groups, prefixes, `nest`, `merge` and custom fallbacks;
- the predefined `ruse::errors` set and `on_decode_error`;
- raw request and response escape hatches, and cookies;
- the client, URL builder and test client;
- Scalar and Swagger UIs, and the `Override` and `Transform` annotations;
- tracing, `uninterruptible` and the Workers adapter.

## Target example

[`examples/basic/src/main.rs`](./examples/basic/src/main.rs) is the reference
for the MVP syntax. Every item under "In" appears there at least once, and the
compile errors are listed in comments. When this plan and the example disagree,
fix one so they match again.

## How the OpenAPI output should beat existing solutions

The baseline is utoipa, aide and poem-openapi. Ruse should meet each point
below, and each one gets a test:

1. **One source of truth.** No separate `#[path(..)]` style declaration. Every
   status, header, content type and schema in the spec comes from the endpoint
   const, so the spec matches runtime behaviour by construction.
2. **Every response documented.** That includes every success status with its
   typed headers, every declared error with its status, the built-in `400`
   `DecodeError`, and `415` on body endpoints. Nothing is hand-written.
3. **Exact parameters.** Path, query and header parameters come from their
   types, with `required` set from `Option`, arrays for `Vec`
   (`style: form, explode: true`), and lowercase header names.
4. **Clean schemas.** specta produces them, and named types become `$ref`
   components with stable names and no duplicates. Names that collide are a
   `generate` error, not something silently overwritten.
5. **Stable operation IDs** come from the required identifier.
6. **Bodyless payloads** expand into query parameters, not a `requestBody`.
7. **The output is checked:**
   - snapshot tests of the example's spec;
   - spec validation against the OpenAPI 3.1 schema in CI;
   - round-trip tests that send requests through the router and check that
     each response's status, headers and body match what the spec documents.

## Open questions for the MVP

- **Writing const types.** A `const` can't use `_`, so `Endpoint<..>` needs a
  workable spelling. The options:
  - (a) a `ruse::endpoint!` macro;
  - (b) a type alias for each endpoint's input, e.g.
    `type GetUserIn = Input<..>`, shared by the const and the handler. This
    is what `main.rs` sketches now;
  - (c) a `#[ruse::endpoint]` macro on the handler signature that generates the
    const.

  Prototype (a) and (b) first; this decides how type inference feels.
- **Async handlers** with the `rust-version = 1.85` MSRV: `impl Future`
  bounds versus boxed futures inside the router.

## Steps

1. **Core types:** `Method`, the `Endpoint` builder with type-changing
   generics, annotations, `#[derive(Body)]` (ID and status), and the
   `Responses` and `Errors` unions with their const membership assert.
   Settle the const-type spelling.
2. **Compile-time checks:** the const path check, the bodyless-method payload
   rule and handler signature matching, each with `trybuild` tests.
3. **Request decoding and response encoding** (JSON or empty), and
   `DecodeError`.
4. **Router:** matching, `404` and `405`, and validation of duplicate
   routes and identifiers.
5. **`ruse-hyper`:** `serve` and `IntoListener`.
6. **`ruse-openapi`:** reflection over the router, spec generation, the JSON
   endpoint, annotations, and snapshot, validation and round-trip tests.
7. **`examples/basic`:** make it compile without changing its syntax, unless
   a change is agreed and also made in this plan. Check it with `curl` and the
   spec tests.

## Done when

- `examples/basic` compiles and serves all of its endpoints and
  `/openapi.json`.
- The compile-fail tests cover a path mismatch, a body on `GET`, a wrong
  handler signature, an undeclared response or error type, a duplicate status
  and a duplicate body type.
- The spec passes OpenAPI 3.1 validation, and the round-trip tests pass.