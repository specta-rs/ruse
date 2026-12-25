---
name: ruse
description: Build, extend and debug HTTP APIs with Ruse, the typesafe Rust web framework (crates ruse, ruse-hyper, ruse-workers, ruse-openapi, ruse-client, ruse-tracing, ruse-static). Use when creating a new Ruse project, adding or changing endpoints, groups, middleware, auth, encodings, OpenAPI docs, tests or deployment (Tokio/hyper or Cloudflare Workers), or when fixing Ruse compile errors.
---

# Ruse

Ruse is a Rust web framework where an endpoint's **type is its contract**.
An endpoint is a `const` of type `Endpoint<In, Out, Err, G>`; from it Ruse
type-checks the handler, decodes/encodes requests, generates OpenAPI 3.1 and
drives a typed Rust client. The core (`ruse`) is runtime-agnostic; adapters
serve a `Router`.

API docs: <https://docs.rs/ruse> (start with the crate page; it has a guided
tour). Canonical examples:
<https://github.com/specta-rs/ruse/tree/main/examples>. When unsure about a
signature, read the docs for the exact version in `Cargo.lock`
(`cargo doc -p ruse --open`, or docs.rs) instead of guessing.

## Set up a new project

```toml
[dependencies]
ruse = "0.2"
ruse-hyper = "0.2"                                                  # Tokio + hyper server
ruse-openapi = { version = "0.2", features = ["scalar-bundled"] }   # OpenAPI + /docs UI
serde = { version = "1", features = ["derive"] }
serde_json = "1"                                                    # for Json<serde_json::Value>
specta = { version = "2.0.0-rc.29", features = ["derive"] }         # same version ruse uses
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }

[dev-dependencies]
tokio = { version = "1", features = ["macros", "rt"] }
```

`specta` must resolve to the same version `ruse` depends on (check with
`cargo tree -i specta`); two versions make `specta::Type` derives not satisfy
Ruse's bounds.

Minimal `src/main.rs`:

```rust
use ruse::{Endpoint, ErasedEndpoint, Errors, HttpStatus, Responses, Router, StatusCode, response, Input};
use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Deserialize, Serialize, Type)]
struct UserPath { id: u32 }

#[derive(Deserialize, Serialize, Type)]
struct User { id: u32, name: String }

#[derive(Deserialize, Serialize, Type)]
struct UserNotFound { id: u32 }
impl HttpStatus for UserNotFound {
    const STATUS: StatusCode = StatusCode::NOT_FOUND;
}

const GET_USER: Endpoint<Input<UserPath>, response::Ok<User>, response::Of<UserNotFound>> =
    Endpoint::get("getUser", "/users/:id");

fn get_user() -> ErasedEndpoint {
    GET_USER.handle(|req| async move {
        if req.path.id == 0 {
            return Err(Errors::new(UserNotFound { id: 0 }));
        }
        Ok(Responses::new(User { id: req.path.id, name: "Ferris".into() }))
    })
}

fn router() -> Router {
    let router = Router::new().with(get_user());
    let spec = ruse_openapi::generate(&router, ruse_openapi::Info::new("My API", "0.1.0"))
        .expect("the router is valid");
    router
        .with(ruse_openapi::json_endpoint("/openapi.json", spec))
        .merge(ruse_openapi::scalar::docs("/docs", "/openapi.json"))
}

#[tokio::main]
async fn main() {
    ruse_hyper::serve("0.0.0.0:3000", router()).await.unwrap();
}
```

Recommended layout once it grows: one module per group (`src/users.rs` with
its `GroupDef`, endpoint consts and handler fns), `src/middleware.rs` for
middleware declarations and layers, and `fn router() -> Router` in `main.rs`
so tests can build the same router.

## Adding an endpoint: the workflow

1. **Define the types.** Request part types derive `Deserialize + Type`;
   response/error bodies derive `Serialize + Type` (derive both if the Rust
   client decodes them). Error bodies usually `impl HttpStatus`.
2. **Write the const with its full type.** Never rely on inference:
   ```rust
   const CREATE_USER: Endpoint<
       Input<(), (), (), Json<CreateUser>>,                                     // In
       (response::Created<User, Location>, response::Accepted<Queued>), // Out
       (response::Of<ValidationError>, response::Unauthorized<Unauthorized>), // Err
   > = Endpoint::post("createUser", "/users")
       .annotate(ruse_openapi::OpenAPI::Summary("Create a user"));
   ```
   The id (`"createUser"`) is the OpenAPI `operationId` and must be unique.
   A non-top-level group puts its id in front (`"users.createUser"`). A fn
   that handles the same const more than once (say, once per runtime path)
   gives each copy its own id with `.handle(..).namespace(path)`, which makes
   it `"{namespace}.{group}.{id}"`; the client still finds it by the const.
3. **Write the handler** as a fn returning the handled endpoint. The closure
   gets its types from the const:
   ```rust
   fn create_user(db: Db) -> ErasedEndpoint {
       CREATE_USER.handle(move |req| {
           let db = db.clone();
           async move {
               let user = db.insert(req.payload).await.declared()?; // Err type must be declared
               let location = Location { location: format!("/users/{}", user.id) };
               Ok(Responses::new(WithHeaders(user, location)))
           }
       })
   }
   ```
4. **Register it**: `Router::with(create_user(db))`, or `Group::with` if the
   endpoint names a group (see below).
5. **Test it** with the in-memory client (no socket) and run
   `cargo test`; `ruse::test::client` validates the router too.

## The endpoint type, slot by slot

`Endpoint<In = Input, Out = (), Err = (), G = ()>`.

- **In** — `Input<P = (), Q = (), H = (), B = NoPayload>`, by position. Write
  `()` for a part the endpoint doesn't take and leave trailing ones off
  (`Input`, `Input<UserPath>`, `Input<(), ListQuery>`,
  `Input<UserPath, (), (), Json<UpdateUser>>`). `()` always means "not
  declared", so it can't be a real path, query or headers type.
  `P` is the path (`:name` segments; fields must match the path params exactly),
  `Q` the query (`Option<_>` optional, `Vec<_>` = repeated keys),
  `H` the headers (fields are lowercase header names, use
  `#[serde(rename = "x-request-id")]`), and `B` one payload:
  `Json<T>`, `Form<T>`, `Text`, `Bytes`, `Xml<T>` (feature `xml`),
  `Yaml<T>` (feature `yaml`),
  `Accepts<T, (codec::Json, codec::Form)>`, `OneOf<(Json<A>, Text)>`,
  `Multipart<T>`, `MultipartStream<T>`, `Body` (raw stream), `Raw<P>`
  (undecoded, documented as `P`). `GET`/`HEAD`/`OPTIONS` can't have a payload.
- **Out / Err** — one response alone, a tuple of several, or `()`. Each is
  `Response<Status, Body, Headers = NoHeaders>`, usually via aliases: `response::Ok<T>`, `Created`, `Accepted`, `NoContent`,
  `BadRequest`, `Unauthorized`, `Forbidden`, `NotFound`, `Conflict`,
  `UnprocessableEntity`, `InternalServerError`, `SwitchingProtocols`, status
  aliases such as `Found`, `SeeOther`, `MovedPermanently`, `TooManyRequests`,
  ... (only `response::Redirect` includes `Location` by default; use e.g.
  `Found<(), response::Location>`), or
  `Response<status::Code<N>, T>`. `response::Of<T>` takes the status from
  `impl HttpStatus for T`. Ready-made error bodies: `ruse::errors::{NotFound,
  Unauthorized, Conflict, ...}` (use `response::Of<errors::NotFound>`).
  No `Out` at all → `204 No Content` (`Ok(Responses::empty())`).
  Response bodies: plain `T` (JSON; request payloads must be `Json<T>`), `Text`, `Bytes`, `Form<T>`,
  `Accepts<T, ..>` (by `Accept`), `Representations<(Json<A>, Yaml<B>)>`
  (a different type per media type, picked by `Accept`; hand over
  `one_of::Two::A(a)`/`Two::B(b)`, ask with `req.negotiated::<Body>()`),
  `Body` (stream), `Sse<T, E>`,
  `WebSocket<In, Out>` (as `response::SwitchingProtocols<..>` on a `GET`).
  `Json<serde_json::Value>` is supported for dynamic JSON bodies.
  `response::Tagged<Status, Body, Headers>` (`Headers` defaults to
  `NoHeaders`) lets the same body type appear at several statuses. Build the
  value with `WithStatus::<ruse::status::Code<...>, _>::new(body)` (naming the status when
  several tagged declarations share a value type) and
  `Responses::new`/`Errors::new`; with typed headers wrap it as
  `WithHeaders(WithStatus::<ruse::status::Code<...>, _>::new(body), headers)`. Read it
  with `take_tagged::<ruse::status::Code<...>, BodyValue, _>()`, or
  `take::<WithHeaders<WithStatus<ruse::status::Code<...>, BodyValue>, H>, _>()` with
  headers. `BodyValue` is the body's value type: `T` for `Json<T>`, `String`
  for the default `Text`, `bytes::Bytes` for `Bytes`, `Body` for `Body`.
  Redirects use `response::Location` with `response::Redirect` or
  `Found<(), response::Location>`. `Responses::redirect(url)` and
  `Errors::redirect(url)` work on single untagged redirect declarations; in a
  mixed/tuple set use `Responses::new(response::redirect(url))`. For a tagged
  redirect declaration use
  `WithHeaders(WithStatus::<ruse::status::Code<...>, _>::new(()), response::Location::new(url))`.
- **G** — `()`, a `GroupDef` type, or `With<G, (Mw1, Mw2)>` for
  endpoint-level middleware.

Each handed-over value type may appear only once across `Out` and `Err`,
and each status only once — `Responses::new(value)` picks the declaration by
type. The handed-over type is the body's value type (`T` for `Json<T>`) or
`WithHeaders<value, H>` with typed headers. Different body types can still
hand over the same value (e.g. `Ok<Json<User>>` and `Created<User>`);
use `response::Tagged<Status, Body>` to distinguish statuses with the same
body.

Builder methods (all `const fn`, metadata only): `.annotate(..)`,
`.payload(Payload::new().max_size(..))`, `.responses(..)` / `.errors(..)`
(one `Response::new()` per declaration, in order, for annotations,
`.content_type(..)`, `.header(..)`, `.no_content()`), `.prefix("/api")`,
`.on_decode_error::<T>()`, `.uninterruptible()`.

## Handlers

`handle(|req| async move { .. })` → `ErasedEndpoint` (or `Handled<G>` if
grouped). `req` has `path`, `query`, `headers`, `payload`, `provided`
(middleware values: `req.provided.get::<T>()`), `raw()` (method, URI,
headers, extensions), `cookie(name)`.

Return `Reply<Out, Err>` = `Result<Responses<Out>, Errors<Err>>`:
`Ok(Responses::new(v))`, `Ok(Responses::empty())`, `Err(Errors::new(e))`,
`result.declared()?` (needs `use ruse::Declared`), `Responses::raw(http_response)`
for an undocumented response, and `ResponseExt` (`.header(..)`,
`.set_cookie(Cookie::new(..))`) on either union.

A panicking handler answers an empty `500` (with a `ruse::Panicked`
extension) and the server keeps going; declare `CatchPanic` middleware to
send a typed error instead (`references/middleware.md`).

State: move it into the closure (clone per request, `Arc` inside), or declare
`Provide<AppState>` middleware on a group and supply it with
`.state(value)`; per-endpoint: `G = With<(), (Provide<S>,)>` and
`.handle_with((State(value),), |req| ..)`.

## Composition

```
Endpoint const ─handle→ ErasedEndpoint ─────────────with→ Router
Endpoint<.., G> ─handle→ Handled<G> ─with→ Group<G> ─group→ Router or Api<A>
Api<A> ─into_router→ Router ─merge/nest/layer/fallback→ Router ─→ adapter
```

- `Router::with`, `merge`, `nest("/prefix", router)`, `group(group)`,
  `fallback(|req| async { http::Response<Body> })`,
  `on_decode_error::<T>()`, `layer(ServerLayer)`, `validate()`.
- Groups: `struct Users; impl GroupDef for Users { const ID = "users";
  const PREFIX = Some("/users"); type Api = (); type Middleware = (); }`.
  Operation ids become `users.<id>` unless `const TOP_LEVEL: bool = true`.
- Generate OpenAPI **before** adding the docs endpoints, then add
  `json_endpoint` and `scalar::docs` / `swagger::docs`.

Details and middleware/security recipes: `references/middleware.md`.
Encodings, streaming, SSE, WebSockets: `references/encodings.md`.
File uploads (multipart, limits, allowed types, client sending, presigned
URLs, raw bodies): `references/uploads.md`.
Servers, Workers, tracing, static files, OpenAPI and clients:
`references/integrations.md`.

## Testing

```rust
#[tokio::test]
async fn gets_a_user() {
    let client = ruse::test::client(router()); // panics if the router is invalid
    let user = GET_USER
        .call(&client, ruse::client::Args::new(UserPath { id: 7 }, (), (), ruse::NoPayload))
        .await
        .unwrap()
        .take::<User, _>()
        .unwrap();
    assert_eq!(user.id, 7);
}
```

`Args::new(path, query, headers, payload)`; use `()` for absent parts and
`ruse::NoPayload` for no payload. Declared errors come back as
`Err(ClientError::Declared(errors))`; use `errors.take::<T, _>()` /
`errors.is::<T, _>()`. `call_with_raw` also returns the response parts
(headers). Authenticate a client for security middleware with
`client.authenticate::<SessionAuth>(Redacted::new(token))` (for a middleware
with several schemes, pass the `one_of` variant: `Two::B(key)`), per request
with `authenticate_with::<M>(|cx: ClientCx| async move { Ok::<_, E>(cred) })`,
or for every middleware accepting a scheme with
`authenticate_scheme::<Bearer<Token>>(provider)`. Anything else a middleware
needs from the client is a `ClientLayer<M>` added with `client.layer::<M>(..)`;
see `references/middleware.md`. Ask for one
representation with `Args::default().accept::<codec::Yaml>()` and read a
`Representations` entry with `reply.take_representation::<codec::Yaml, _>()`.
`Args` has a second type parameter for this (`Args<In, A = AcceptDeclared>`);
build it with `Args::new`/`Args::default`, not a struct literal. Always keep a`router().validate().unwrap()` test: some rules (path params, duplicate
routes/statuses, payload on GET) are checked at run time, not compile time.

For HTTP-level checks use `ruse::test::TestRequest` (always compiled, no
feature). Prefer `TestRequest::endpoint(&router, &ENDPOINT, args)` over
hand-written URLs and JSON: it encodes path, query, headers and payload like
the client and resolves group/`nest` prefixes.

```rust
let response = TestRequest::endpoint(&router, &GET_USER, Args::new(UserPath { id: 7 }, (), (), ruse::NoPayload))
    .authenticate::<SessionAuth>(&Redacted::new(token)) // or .bearer(..) / .cookie(..) / .header(..)
    .send()
    .await
    .assert_status(StatusCode::OK)
    .assert_header("cache-control", "no-store");
let user = response.decode(&GET_USER).await.unwrap().take::<User, _>().unwrap();

// Declared error with a fixed status (`E: HttpStatus + Deserialize`):
let error = TestRequest::get(&router, "/users/0").send().await.assert_error::<UserNotFound>();
```

- Builders: `get/post/put/patch/delete/head/options(&svc, path)`,
  `method(&svc, "PROPFIND" | Method, path)`, `.query(&value)`,
  `.cookie(name, value)`, `.json(&v)`, `.form(&[(k, v)])`,
  `.encoded(codec::Form, &v)` (any codec), `.multipart(&form)` (a
  `Serialize` struct with `File` fields, encoded like the client),
  `.extension(value)` (a request extension such as a `Spawner` or `Timer`),
  `.header_value(name, HeaderValue)` (non-UTF-8 bytes),
  `.body(raw)`, `.unchecked()` (skip router validation to test an invalid
  router).
- Response: `status`, `headers`, `body`, `text()`, `json::<T>()`,
  `assert_json(&expected)`, `assert_no_header(name)`,
  `header_all(name)` / `assert_header_all(name, &[..])` (every value of a
  repeated header such as `Vary`), `cookie(name)`, `extension::<T>()`
  (a response extension such as `ruse::Panicked`).
- Streams: `.send_streaming().await` → `TestStream` with `next_chunk()`,
  `next_event()` / `sse_events()` (parsed `SseEvent { event, data, id,
  retry }`), `try_next_chunk()` (returns a body error instead of panicking),
  `size_hint()`, `extensions` (such as a WebSocket `OnUpgrade`),
  `collect()`.
- Targets: anything implementing `ruse::test::TestService`: `Router`,
  `ruse_static::StaticAssets`, or a closure
  `|req: http::Request<Body>| async { http::Response<Body> }`.
## Troubleshooting compile errors

| Error mentions | Cause | Fix |
|---|---|---|
| `type annotations needed` / `cannot infer type of the type parameter In` on `Endpoint::get(..).handle(..)` | Endpoint types are never inferred | Write the type on the const or use `Endpoint::<In, Out>::get(..)` |
| `` `X` is not a declared response or error of this endpoint `` | Returned a type not in `Out`/`Err`, or forgot `WithHeaders` | Add the declaration, return the right type, or wrap: `WithHeaders(body, headers)` |
| `multiple impls satisfying ... Contains<User, _>` | Same handed-over value type declared twice | Use `response::Tagged<Status, Body>` or change one declaration's handed-over value type (e.g. a newtype) |
| `` `Of` doesn't give a status to a `T` response `` | `response::Of<T>` without `HttpStatus` | `impl HttpStatus for T` or use `response::NotFound<T>` etc. |
| `expected ErasedEndpoint, found Handled<G>` | Grouped endpoint passed to `Router::with` | `Group::<G>::new().with(..)` then `Router::group(..)` |
| `the middleware ... still need layers` | A declared middleware has no implementation | `.middleware(layer)` / `.state(value)` on the group/API declaring it |
| `` `T` is not in the list `Nil` `` / `Has<T, _>` | A middleware `Requires` a value nothing outside it provides | Order the stack so a provider runs first (API → group → endpoint) |
| `the client doesn't cover every middleware this endpoint requires` | Calling an endpoint behind a security (or `ClientRequired`) middleware the client has no layer for | `client.authenticate::<Mw>(credential)`, `.authenticate_scheme::<Scheme>(provider)` or `.layer::<Mw>(layer)` |
| `type annotations needed` / `FindCover<Mw, _>` on `Endpoint::call` | The client covers a middleware twice (e.g. `authenticate::<Mw>` and `authenticate_scheme` for one of its schemes) | Cover each middleware once; choose between credentials inside one `ClientLayer` |
| `` `Accept<C>` asks for a codec none of the endpoint's success responses declare `` | `Args::accept::<C>()` with a codec no `Json`/`Accepts`/`Representations` response lists | Pick a declared codec, or add it to the response |
| `` `X` can't be an entry of `Representations` `` / `Representations<..>: ResponseBody` not satisfied | An entry with several codecs (`Accepts`) or a stream | One codec per entry: `Json<T>`, `Yaml<T>`, `Text`, … |
| `this endpoint has no payload to annotate` | `.payload(..)` on an endpoint without a payload | Declare the payload as `In`'s fourth parameter or drop `.payload` |
| `` `Body: Default` is not satisfied `` on `.no_content()` | `no_content()` needs a `Default` body | Use `()` or a `Default` type |
| `Serialize`/`Deserialize`/`Type` not implemented | Missing derives | Derive `serde` + `specta::Type` on every part/body type |

Runtime `ValidationError`s (from `validate`, `serve`, `generate`,
`test::client`) name the endpoint and the rule; see `ValidationErrorKind` on
docs.rs.