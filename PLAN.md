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
- **Status codes:** a type's default status comes from
  `trait HttpStatus { const STATUS: StatusCode; }`, and an endpoint can
  override it (`Response::status::<T>(206)`). Without one, responses default
  to `200`, errors to `500`, and an endpoint with no responses to
  `204 No Content`.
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
  - `.responses((..))`, with `Response::{ok, created, accepted, no_content}` and
    `Response::status::<T>(code)`, each taking optional `.headers::<H>()`
  - `.errors((..))`
  - `.annotate(key, value)`
- **Compile-time checks** (checked with `trybuild` compile-fail tests):
  - the path pattern's `:params` must match the fields of `P`, checked by a
    `const fn` against `const FIELDS` from `#[derive(ruse::Params)]`;
  - a payload on `GET`, `HEAD` or `OPTIONS` must be a single flat record;
  - the handler's signature must match the endpoint;
  - the handler can only return declared response and error types;
  - the same status code can't be used twice in one endpoint.
- **Handler shape:**
  `async fn(Request<E>) -> Result<Responses<R>, Errors<X>>`.
  - `Request<E>` exposes `.path`, `.query`, `.headers` and `.payload`.
  - Responses and errors are unions. `From` impls make
    `Ok(user.into())` and `?` work.
  - The error type parameter defaults to `Infallible`.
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
  - `build()` rejects duplicate routes and duplicate identifiers;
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

## Target example (`examples/basic`)

```rust
use ruse::{Endpoint, Payload, Request, Response, Responses, Errors, Router, HttpStatus};
use ruse_openapi::openapi;

#[derive(ruse::Params, serde::Deserialize, specta::Type)]
pub struct UserPath { id: u32 }

#[derive(serde::Deserialize, specta::Type)]
pub struct ListQuery { page: Option<u32>, tags: Vec<String> }

#[derive(serde::Serialize, specta::Type)]
pub struct User { id: u32, name: String }

#[derive(serde::Deserialize, specta::Type)]
pub struct CreateUser { name: String }

#[derive(serde::Serialize, specta::Type)]
pub struct UserNotFound { id: u32 }
impl HttpStatus for UserNotFound { const STATUS: StatusCode = StatusCode::NOT_FOUND; }

pub const GET_USER: Endpoint<..> = Endpoint::get("getUser", "/users/:id")
    .path::<UserPath>()
    .responses((Response::ok::<User>(),))
    .errors((UserNotFound,))   // 404 comes from HttpStatus
    .annotate(openapi::Summary, "Fetch a user by id");

pub const CREATE_USER: Endpoint<..> = Endpoint::post("createUser", "/users")
    .payload(Payload::json::<CreateUser>())
    .responses((Response::created::<User>().headers::<Location>(),));

async fn get_user(req: Request<GetUser>) -> Result<Responses<(User,)>, Errors<(UserNotFound,)>> {
    if req.path.id == 0 {
        return Err(UserNotFound { id: 0 }.into());
    }
    Ok(User { id: req.path.id, name: "Ferris".into() }.into())
}

#[tokio::main]
async fn main() {
    let router = Router::new()
        .with(GET_USER.handle(get_user))
        .with(CREATE_USER.handle(create_user))
        .build()
        .unwrap();

    let spec = ruse_openapi::generate(&router, ruse_openapi::Info::new("Basic", "0.1.0"));
    let router = router.with(ruse_openapi::json_endpoint("/openapi.json", spec));

    ruse_hyper::serve("0.0.0.0:3000", router).await.unwrap();
}
```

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
  - (b) a type alias per endpoint, e.g. `type GetUser = ..`, which the handler
    also uses;
  - (c) a `#[ruse::endpoint]` macro on the handler signature that generates the
    const.

  Prototype (a) and (b) first; this decides how type inference feels.
- **Union ergonomics.** `Responses<(A, B)>` and `Errors<(A, B)>` need `From`
  impls for each member without overlapping impls. The likely tools are
  index-marker generics or a derive. Decide which during step 1.
- **Async handlers** with the `rust-version = 1.85` MSRV: `impl Future`
  bounds versus boxed futures inside the router.

## Steps

1. **Core types:** `Method`, the `Endpoint` builder with type-changing
   generics, annotations, `HttpStatus`, and the `Responses` and `Errors`
   unions. Settle the const-type spelling.
2. **Compile-time checks:** the const path check, the bodyless-method payload
   rule and handler signature matching, each with `trybuild` tests.
3. **Request decoding and response encoding** (JSON or empty), and
   `DecodeError`.
4. **Router:** matching, `404` and `405`, and `build()` validation.
5. **`ruse-hyper`:** `serve` and `IntoListener`.
6. **`ruse-openapi`:** reflection over the router, spec generation, the JSON
   endpoint, annotations, and snapshot, validation and round-trip tests.
7. **`examples/basic`:** rewrite it to the target example and check it with
   `curl` and the spec tests.

## Done when

- `examples/basic` compiles and serves both endpoints and `/openapi.json`.
- The compile-fail tests cover a path mismatch, a body on `GET`, a wrong
  handler signature, an undeclared response type and a duplicate status.
- The spec passes OpenAPI 3.1 validation, and the round-trip tests pass.