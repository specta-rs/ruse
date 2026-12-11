# Ruse Plan: MVP

Get simple HTTP working end to end:

1. define typed endpoints;
2. have the compiler check handlers against them;
3. validate routers and requests;
4. serve an OpenAPI document generated from exactly the same definitions.

[`examples/basic/src/main.rs`](./examples/basic/src/main.rs) is the reference
for the syntax. Every feature in this plan appears there, and the plan and the
example must always agree.

Everything else (middleware, security, client, other body encodings, groups,
docs UIs, tracing, Workers) is in [`PLAN-NEXT.md`](./PLAN-NEXT.md).

## Constraints

- **Ruse has no macros:** no proc macros, derives, attribute macros or
  `macro_rules!`. Users bring `serde` and `specta` derives for their own
  types.
- **Type checking can't be skipped.** A handler that doesn't match its endpoint,
  or returns a type the endpoint doesn't declare, fails `cargo check` (and so
  shows in rust-analyzer).
- **Rust 1.95** (MSRV, set by specta 2's release candidates), edition 2024,
  no `unsafe`.

## Design

### Endpoint definitions

An endpoint's type declares everything about its shape. Its value holds the
method, identifier, path and annotations, never types or handler code:

```rust
type GetUserApi = Endpoint<
    (Path<UserPath>, Headers<CommonHeaders>),
    response::Ok<User>,
    response::Of<UserNotFound>,
>;

pub const GET_USER: GetUserApi = Endpoint::get("getUser", "/users/:id")
    .responses(Response::new().annotate(OpenAPI::Description("The user")))
    .annotate(OpenAPI::Summary("Fetch a user by id"));
```

- **Type shape:** `Endpoint<In = (), Out = (), Err = ()>`.
  - `In` lists the request parts the endpoint has, in any order: `Path<T>`,
    `Query<T>`, `Headers<T>` and a payload type such as `Json<T>`. One part
    stands alone, several go in a tuple (up to four), and `()` takes nothing.
    Each part maps the four slots to `Unset` or `Set<T>` and a tuple merges
    them slot by slot, so a part declared twice fails to compile, naming the
    part. Tuples nest, so shared parts can live in an alias:
    `(Common, Json<T>)`. A filled slot is declared even when its type is
    `()`, so `Path<()>` fails validation instead of vanishing. The part
    traits are sealed, so a new part kind can be added later. A missing
    payload is `NoPayload`, so `.payload(..)` fails to compile when there's
    nothing to annotate. A bare `T` isn't a part, because a blanket impl
    would overlap `()` and the tuples; it's written `Json<T>`.
  - `Out` and `Err` are a single response declaration, or a tuple of up to
    16.
  - Each endpoint gets a type alias, which the const and the handler share.
- **One way to declare types.** The endpoint's type parameters are the only
  place types are declared. Builder calls only attach metadata. The
  parameters come from:
  - a `const`'s type annotation;
  - a turbofish, `Endpoint::<In, Out, Err>::get(..)` or `GetUserApi::get(..)`.

  The constructors require `In: InputType` and `Out, Err: ResponseSet`, so a
  malformed endpoint type such as `Endpoint<(), (User,)>` fails where it's
  defined.

  They are never inferred from the handler: `.handle(f)` checks `f` against
  the endpoint, and a closure takes its argument and return types from it.
  `Endpoint::get(..).handle(get_user)` is a "type annotations needed" error.
- **Constructors:** `Endpoint::{get, post, put, patch, delete, head, options}`
  take an identifier and a path. The identifier is required, becomes the
  OpenAPI `operationId`, and must be unique within a router. Path parameters
  are written `:name`.
- **Request parts:**
  - Path, query and header types are flat structs that implement
    `Deserialize` and `specta::Type`. `Option<T>` makes a field optional, and in
    a query `Vec<T>` accepts a repeated key.
  - Header names are matched lowercase.
  - Payload types implement `Deserialize` and `specta::Type`.
- **Bodyless methods** (`GET`, `HEAD`, `OPTIONS`) can't take a payload;
  their input goes in the query. On the wire this is what Effect does: the
  input comes from the query string and is documented as query parameters.
- **Responses and errors** use one vocabulary,
  `Response<Status, Body = (), Headers = NoHeaders>`:
  - `status::Code<N>` is a literal status; `status::Of` takes it from
    `Body: HttpStatus`; any type implementing `status::Status` (`const CODE:
    StatusCode`) names a custom one. `cargo check` validates a `Status` impl,
    but only `cargo build` validates `Code<N>`'s range;
  - the aliases in `ruse::response` name the common ones: `Of`, `Ok`,
    `Created`, `Accepted`, `NoContent`, `BadRequest`, `Unauthorized`,
    `Forbidden`, `NotFound`, `Conflict`, `UnprocessableEntity` and
    `InternalServerError`. `response::Created<User, Location>` is
    `Response<status::Code<201>, User, Location>`;
  - with headers, the handler supplies `WithHeaders<Body, Headers>`. `Headers`
    is a flat struct implementing `Serialize` and `specta::Type`.

  Body types implement `Serialize` and `specta::Type` and are sent as JSON.
  `Bytes<A>` is the exception: `A: AsRef<[u8]> + specta::Type` is sent as-is,
  with the content type set on the declaration's value
  (`Response::new().content_type("text/html")`), and the handler returns
  `Bytes(value)`.
- **Fixed response headers:** `Response::new().header(name, value)` adds a
  header with a static value, up to 16 per response.
- **Status defaults:** `trait HttpStatus { const STATUS: StatusCode; }` is a
  plain trait users implement. `response::Of<T>` requires it. An endpoint
  with no responses responds `204 No Content`.
- **Annotations:** `.annotate(annotation)` works on endpoints, `Payload`s
  and `Response`s.
  - `.payload(Payload::new().annotate(..))` annotates the declared payload,
    and doesn't compile for an endpoint without one.
  - `.responses((..))` and `.errors((..))` take a value of the endpoint's
    `Out` and `Err` types: one `Response` per declaration, in order, each
    carrying its annotations. The element types are inferred, so a declaration
    without annotations is `Response::new()`. A tuple that doesn't match the
    declarations fails to compile. They set the tuple rather than add to it,
    because a `const fn` can't update one element of a generic tuple.
  - `ruse::Annotation` is a small `Copy` struct: a key's `TypeId` and a
    value. It's built with `const fn` constructors:
    `Annotation::str::<K>(&'static str)`, `Annotation::bool::<K>(bool)` and
    `Annotation::strs::<K>(&'static [&'static str])`.
  - `Annotations::get::<K>()` reads a value back.
  - Annotations are stored in fixed-capacity inline arrays: up to 16 on the
    endpoint, on the payload, and on each response. That keeps the builder usable in a `const fn` and keeps
    annotations out of the endpoint's type.
  - Extension crates expose annotations as `const fn`s on a namespace struct
    (`OpenAPI::Summary("..")`). Each key `K` is a private marker type, so only
    the crate that owns it can create or read it.
  - The core defines no annotations. `ruse-openapi` does.
- **Runtime metadata** (statuses, `fn` pointers to each part's
  `specta::Type::definition`, encoders) is derived from the type parameters
  when the endpoint is handled.

### Handlers

```rust
async fn get_user(req: RequestOf<GetUserApi>) -> ReplyOf<GetUserApi> {
    let user = find_user(req.path.id).declared()?;
    Ok(Responses::new(user))
}
```

- **Signature:** `Fn(Request<In>) -> impl Future<Output = Reply<Out, Err>>`,
  where `Reply<Out, Err>` is `Result<Responses<Out>, Errors<Err>>`.
  - `RequestOf<E>` and `ReplyOf<E>` read those types off an endpoint alias.
  - `.handle(f)` links the handler's types to the endpoint's through
    `Specifies`, so type information only flows from the endpoint to the
    handler.
  - `.handle(f)` requires `F: Fn(..) + Send + Sync + 'static` and a
    `Future + Send + 'static`, and boxes the future internally.
  - Plain `async fn`s and closures both work. Closures are how handlers share
    state.
- **`Request<In>`** has public fields `path`, `query`, `headers` and
  `payload`, holding the decoded values.
- **`Responses::new(value)`** takes the value a declaration takes: the body,
  or `WithHeaders(body, headers)` for a declaration with headers.
- **`ruse::Result<T, E = Errors<()>>`** is `core::result::Result` with "no
  errors" as the default.
- **`.handle(f)` returns `ErasedEndpoint`.** `Router::with` takes it. An
  endpoint can be a `const`, or defined inline in an expression ending in
  `.handle(f)`. One handler can serve several endpoints if their types match.

### Unions

`Responses<L>` and `Errors<L>` are unions over the declared tuple `L`.
Membership is checked with a trait indexed by position, against the value each
declaration takes: `B` for `Response<S, B>`, and `WithHeaders<B, H>` for
`Response<S, B, H>` with headers:

```rust
pub trait Contains<T, const I: usize> {}

impl<S, B, A1> Contains<B, 0> for (Response<S, B>, A1) {}
impl<S, B, H: Serialize, A1> Contains<WithHeaders<B, H>, 0> for (Response<S, B, H>, A1) {}
impl<S, B, A0> Contains<B, 1> for (A0, Response<S, B>) {}
// ... two impls per position, for tuples up to 16.
```

- **The impls match the `Response` at their position directly**, with no
  associated type to resolve. Checking a value then costs one unification per
  candidate impl, and a position whose body isn't the value fails at once.
  `H: Serialize` keeps `NoHeaders` out of the second impl, so
  `WithHeaders(body, NoHeaders)` isn't accepted. The impls are
  `#[diagnostic::do_not_recommend]`, so errors don't list them.

- **The `Contains` impls** live in `crates/ruse/src/union/tuples.rs`, a plain
  Rust file written out in full, generated by `scripts/gen-tuples.rs`, and
  committed. Users never write impls for any error combination.
- **Building a union:**
  - `Responses::new(value)` and `Errors::new(value)` are
    `fn new<T: 'static, const I: usize>(value: T) -> Self where L: Contains<T, I>`.
  - `Responses::empty()` exists only for `Responses<()>`.
  - The `ruse::Declared` trait adds `.declared()` to `Result<T, E>`. It
    converts the error into `Errors<L>`, so `f().declared()?` works with plain
    `?` through the identity `From`.
- **Compile errors** (the trait bound fails in `cargo check`):
  - **undeclared type:** `` `Other` is not a declared response or error of
    this endpoint ``, for any number of declarations;
  - **same type declared twice:** the index can't be inferred, so it's a
    "type annotations needed" error.
- **At runtime** each union stores the value boxed. The encoder finds the
  declared response's status, headers and encoding by `TypeId`; `I` only makes
  a type declared twice ambiguous.

### Validation

Anything the type system can express is a compile error. Anything else is
checked when the router is validated. That happens in `ruse_hyper::serve` and
`ruse_openapi::generate`, both of which return the error, and in
`Router::validate()`, which tests can call directly. Validation reads struct
fields from `specta::Type`, which follows serde renames. It fails on:

- a path whose `:params` don't match the path type's fields, either way round;
- a path, query or headers type that isn't a flat struct of string-decodable
  fields;
- a payload on `GET`, `HEAD` or `OPTIONS`;
- the same status code declared twice in one endpoint;
- the same body type declared twice in one endpoint (compared by `TypeId`);
- duplicate method-and-path routes, or duplicate identifiers.

### Runtime behaviour

- **Decoding:**
  - path, query and headers decode from strings via serde;
  - the body decodes as JSON;
  - a decoding failure responds `400` with
    `DecodeError { message, location }`, where `location` is one of
    `path | query | headers | body`;
  - a missing or wrong `Content-Type` on an endpoint with a payload responds
    `415`.
- **Encoding:** bodies are JSON. `()` bodies and `204` responses are empty.
  `WithHeaders` adds the typed headers.
- **Routing:** matches on method and path. An unknown path responds `404`; a
  known path with the wrong method responds `405` with an `Allow` header.
- **Core service:** `Router` is an `http::Request -> http::Response` service
  with no runtime dependency. Tests call it directly.

### Adapter

`ruse_hyper::serve(listener, router) -> Result<(), ServeError>`. It validates
the router, then serves it with hyper on Tokio. `listener` is anything that
implements `IntoListener`: `&str`, `(Ipv4Addr, u16)`, `(Ipv6Addr, u16)`,
`(IpAddr, u16)` and `tokio::net::TcpListener`.

### OpenAPI (`ruse-openapi`)

- **API:**
  - `ruse_openapi::generate(&router, Info::new(title, version))` validates the
    router and returns an OpenAPI 3.1 document;
  - `ruse_openapi::json_endpoint(path, spec)` returns an `ErasedEndpoint`
    serving it. It's added after `generate`, so it isn't part of the document.
- **Annotations** live on `ruse_openapi::OpenAPI`, used as
  `use ruse_openapi::OpenAPI;`:

  ```rust
  pub struct OpenAPI;

  #[allow(non_snake_case)]
  impl OpenAPI {
      pub const fn Summary(value: &'static str) -> Annotation { Annotation::str::<keys::Summary>(value) }
      pub const fn Description(value: &'static str) -> Annotation { Annotation::str::<keys::Description>(value) }
      pub const fn Deprecated(value: bool) -> Annotation { Annotation::bool::<keys::Deprecated>(value) }
      pub const fn Tags(value: &'static [&'static str]) -> Annotation { Annotation::strs::<keys::Tags>(value) }
      pub const fn Exclude(value: bool) -> Annotation { Annotation::bool::<keys::Exclude>(value) }
  }

  mod keys { pub struct Summary; /* .. one private marker per annotation */ }
  ```

  - `Summary`, `Description`, `Deprecated`, `Tags` and `Exclude` apply to
    endpoints;
  - `Description` also applies to payloads and responses (the default response
    description is `"Success"`).
- **The output is better than utoipa, aide and poem-openapi.** Each point has a
  test:
  1. **One source of truth.** No separate path declaration. Every status,
     header, content type and schema comes from the endpoint const.
  2. **Every response documented:** each success status with its typed
     headers, each declared error with its status, the `400` `DecodeError` on
     every operation, and `415` on endpoints with a payload.
  3. **Exact parameters.** Path, query and header parameters come from their
     types, with `required` set from `Option`, arrays for `Vec`
     (`style: form, explode: true`), and lowercase header names.
  4. **Clean schemas.** specta produces them, and named types become `$ref`
     components. Two different types with the same name are a `generate`
     error, not something silently overwritten.
  5. **Stable operation IDs** come from the required identifier.
  6. **Checked output:** snapshot tests of the example's spec, validation
     against the OpenAPI 3.1 schema, and round-trip tests that send requests
     through the router and check each response against the spec.

## Out of scope (see `PLAN-NEXT.md`)

- form, text and multipart bodies, byte payloads; several payloads per
  endpoint;
  streaming and SSE;
- middleware, security, `State<T>`, groups, prefixes, `nest`, `merge` and
  custom fallbacks;
- the predefined `ruse::errors` set and `on_decode_error`;
- raw request and response access, and cookies;
- the client, URL builder and test client;
- docs UIs and router-level OpenAPI annotations;
- tracing, `uninterruptible` and the Workers adapter.

## Steps

1. **Core types:** `Method`, input parts, `Endpoint` and its `const fn` builder,
   `Response`, `Payload`, `HttpStatus`, annotations and `WithHeaders`.
2. **Unions:** the `Contains` tuple impls with their generator script,
   `Responses`, `Errors`, `Declared` and `ruse::Result`.
3. **Handlers:** `Request`, `.handle()`, `ErasedEndpoint`, and the `trybuild`
   compile-fail tests.
4. **Router:** matching, `404` and `405`, `Router::validate()`, and tests for
   each validation error.
5. **Runtime:** request decoding (`DecodeError`, `415`) and response encoding.
6. **`ruse-hyper`:** `serve` and `IntoListener`.
7. **`ruse-openapi`:** generation, annotation keys, the JSON endpoint, and the
   snapshot, schema-validation and round-trip tests.
8. **`examples/basic`:** make it compile and run exactly as written, then check
   it with `curl`.

## Done when

- `examples/basic` compiles unchanged and serves all its endpoints and
  `/openapi.json`.
- `trybuild` compile-fail tests cover:
  - a handler with the wrong signature;
  - an undeclared response type;
  - an undeclared error type;
  - `Responses::new` on a body type declared twice.
- Validation tests cover each rule under "Validation".
- The spec passes OpenAPI 3.1 validation, and the round-trip tests pass.