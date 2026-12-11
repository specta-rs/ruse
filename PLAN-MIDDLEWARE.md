# Ruse Plan: Middleware and Security

**Status:** research / design proposal. This replaces sections 4 and 5 of
[PLAN-NEXT.md](./PLAN-NEXT.md) once approved. No code is changed here.

The owner deferred middleware and security with one concern:

> middleware changing types breaks the idea of having a Rust client because
> the endpoint would need to have the middleware typed in which means they
> are not cleanly composable.

That concern is correct about the plan as written, but it is a problem with
*where* types change, not with compile-time checking. The recommendation is:
**contract middleware lives in the endpoint type and implementations are
supplied with the handler; groups and routers never rewrite endpoint types;
server-only behaviour is an untyped layer.**

---

## 1. How Effect does it

Source: `Effect-TS/effect-smol`, branch `main`,
`packages/effect/src/unstable/httpapi/`. Line numbers are from the current
files.

### 1.1 Declarations are service keys with phantom metadata

`HttpApiMiddleware.ts` makes a middleware a `Context.Service` whose phantom
`[TypeId]` carries `provides`, `requires`, `error` (schema or schemas),
`clientError` and `requiredForClient`. `Service<Self, { provides, requires }>()(
id, { error, security, requiredForClient })` attaches them; all are compile-time
types.

`HttpApiEndpoint` has two extra type parameters, `Middleware` and
`MiddlewareServices` (`HttpApiEndpoint.ts:140-152`), and `.middleware(m)`
returns a new endpoint type (`:200-212`) applying:

```ts
export type ApplyServices<A extends AnyId, R> = Exclude<R, Provides<A>> | Requires<A>
```

`HttpApiGroup.middleware` maps that over the group's *current* endpoints
(`HttpApiGroup.ts`, `Proto.middleware`); the doc comment states the gotcha:
"Endpoints added after this method is called do not have the middleware
applied." `HttpApi.middleware` does the same over groups (`HttpApi.ts:97-106`,
`179-184`). Middleware is applied by rewriting the endpoint type when it is
added.

### 1.2 Implementations are Layers

Declarations are inert; a `Layer` provides the service key. `applyMiddleware`
(`HttpApiBuilder.ts:836-852`) looks each service up from the context and wraps
`handler` in endpoint middleware order, choosing `makeSecurityMiddleware` for
security services.

The middleware function wraps the endpoint effect:
`(httpEffect: Effect<HttpServerResponse, unhandled, Provides>, { endpoint,
 group }) => Effect<HttpServerResponse, unhandled | E, Requires>`. Its
`Provides` go into the effect context; `Requires` is its own outer
environment. It can inspect endpoint/group metadata, which is how tracing gets
the operation id and route.

### 1.3 How `Provides`/`Requires` appear in handler types

They do **not** add arguments to the handler. The handler still receives only
`~Request`. `HttpApiBuilder.ts:164-175`:

```ts
type HandlerRequirements<Endpoint, R1, R = HttpApiEndpoint.ExcludeProvided<...>> =
  | HttpApiEndpoint.Middleware<Endpoint>
  | HttpApiEndpoint.MiddlewareServices<Endpoint>
  | HttpRouter.Request<"Requires", R>

// HttpApiEndpoint.ts:700-711
type ExcludeProvided<Endpoint, R> = Exclude<R,
  HttpRouter.Provided | HttpApiMiddleware.Provides<Middleware<Endpoint>>>
```

A handler whose effect environment is `Session` type-checks when the endpoint's
middleware provides `Session`; the *handler function* never mentions the
middleware. The ambient `Context` supplies it and the type system subtracts it
from the caller's requirements. That is why one handler works under different
middleware stacks.

Rust has no ambient context, so this cannot be copied literally. The choice is
between adding an argument (couples the handler to the stack) and putting the
middleware in the endpoint type with typed accessors (couples the endpoint,
not the group).

### 1.4 Errors

The endpoint error type does not gain a parameter; the computed type adds the
middleware errors (`HttpApiEndpoint.ts:426-437`):

```ts
type MiddlewareError<E> = HttpApiMiddleware.Error<Middleware<E>>
type Errors<E> = E["~Error"]["Type"] | HttpApiMiddleware.Error<E["~Middleware"]>
```

`getErrorSchemas` (`:270-279`) merges middleware error schemas, which is what
OpenAPI documents. `HandleAllEntry` (`HttpApiBuilder.ts:188-201`) requires the
handler's error type to include them, so a handler may fail with a middleware
error and the client type includes it.

### 1.5 Client-side middleware

Middleware with `requiredForClient: true` produces a `ForClient<Id>` service;
`layerClient` provides it, and the client constructor requires
`MiddlewareClient<Groups>` (`HttpApiClient.ts:488`, `516`, `561`, `583`). At
runtime `executeMiddleware` (`:293-320`) composes registered client middleware
around `httpClient.execute` under the key `"${tag.key}/Client"`; missing ones
are skipped, which is why construction, not each call, requires the layer.
`MethodReturn` (`:139-160`) includes the middleware's server errors and
client-side `ClientError`, so auth failures are in the client's error type;
`Provides` itself has no client-side effect.

### 1.6 Security

`HttpApiSecurity.ts` declares schemes as values with a credential type:
`http`/`bearer` and `apiKey` yield `Redacted`; `basic` yields `Credentials {
username, password: Redacted }`. A security middleware is a middleware whose
service carries a `security` record (name → scheme).

`securityDecode` (`HttpApiBuilder.ts:476-533`) reads `Authorization`, a
header, a query parameter or a cookie. Missing/malformed credentials decode to
an empty value (`Redacted("")`, empty `Credentials`); the middleware decides
whether that is a 401. `makeSecurityMiddleware` (`:859-904`) tries schemes in
order:

```ts
for (const { decode, middleware } of entries) {
  const result = yield* Effect.result(Effect.flatMap(decode, (credential) =>
    middleware(handler, { credential, endpoint, group })))
  if (Result.isFailure(result)) {
    if (isHandlerError(result.failure)) return yield* Effect.fail(result.failure.error)
    lastResult = result; continue
  }
  return result.success
}
```

Handler failures carry a `HandlerError` wrapper so they are not mistaken for
"try the next scheme". `OpenApi.ts:470-497` collects schemes and per-operation
requirements; `:809-853` emits `http`/`basic`/`apiKey`, `bearerFormat` and
descriptions, throwing on conflicting definitions for one name.
`securitySetCookie` (`:542-555`) defaults to `Secure` and `HttpOnly`.

### 1.7 What transfers

| Effect | Rust |
|---|---|
| Declaration separate from implementation | yes, with compile-time implementation registration |
| `Provides`/`Requires` phantom metadata | yes, type-level lists on the endpoint |
| Ambient `Context` + `Exclude` | no ambient context in Rust |
| Group rewriting | possible, but changes every handler type and breaks reuse |
| Client from the final API type | yes, if the endpoint type *is* the contract |
| Security as middleware | yes, and it can be fully type-level |
| Layers as DI | non-goal; values and closures |

The lesson: Effect's composability comes from **subtracting provided services
from an ambient environment**, not from `Provided<T>` arguments. Copying the
argument without the ambient environment means group rewriting must go.

---

## 2. Constraints in Ruse today

`crates/ruse/src/endpoint.rs`:

```rust
pub struct Endpoint<In = (), Out = (), Err = ()> { /* metadata only */ }
```

`In`, `Out`, `Err` are checked at construction (`In: InputType`, `Out/Err:
ResponseSet`) and the alias is shared by const and handler. `.handle` links
them with `Specifies`:

```rust
pub fn handle<F, Fut, HIn, HOut, HErr>(self, handler: F) -> ErasedEndpoint
where In: Specifies<HIn>, Out: Specifies<HOut>, Err: Specifies<HErr>, ...
```

`Specifies<T>` is implemented for `T` and `NotInferred<T>`: a known endpoint
pins the handler's type, an unknown one is ambiguous. Handling erases
immediately: `ErasedEndpoint` (`handler.rs`) keeps only method,
id, path, annotations and `Arc<dyn ErasedHandler>`; `HandlerAdapter` keeps the
input metadata and `Vec<ResponseMeta>` for successes and errors. Routers,
groups, validation and OpenAPI never see `In`/`Out`/`Err` again. This is why
PLAN-NEXT says groups/routers must be generic and rewrite endpoint types: there
is no later place to add a type parameter.

Error membership uses `Contains<T, const I: usize>` (`union/mod.rs`, generated
tuples up to 16). `I` makes a type declared twice ambiguous; the runtime finds
the declaration by `TypeId`. Merging middleware errors into the tuple reuses
all of this, up to the 16 limit, and makes duplicate status/body a validation
error.

`Request<In>` exposes `path`, `query`, `headers`, `payload`, decoded in
`decode_request`; request-scoped context is separate. `Router::validate` and
`generate` read erased metadata only, so contract contributions must be folded
into `ResponseMeta`s (and `security()`) at `.handle` time.

---

## 3. Design space

Criteria: compile-time guarantees, endpoint/handler reuse, Rust and TypeScript
client ergonomics, error growth, compile cost/diagnostics, no user macros,
security/OpenAPI fit.

### Design A — `Mid` as a fourth endpoint parameter, implementation at the handler

```rust
pub struct Endpoint<In = (), Out = (), Err = (), Mid = ()> { /* .. */ }

type GetUserApi = Endpoint<
    Path<UserPath>, response::Ok<User>, response::Of<UserNotFound>,
    (SessionAuth,),
>;
pub const GET_USER: GetUserApi = Endpoint::get("getUser", "/users/:id");

pub trait Middleware: Send + Sync + 'static {
    type Provides: TypeList;   // inserted before the handler
    type Requires: TypeList;   // read from earlier middleware
    type Errors: ResponseSet;  // merged into the reply and the client
}
pub trait SecurityMiddleware: Middleware { type Schemes: SchemeList; }
```

```rust
async fn get_user(req: RequestOf<GetUserApi>) -> ReplyOf<GetUserApi> {
    let session: &Session = req.provided();  // Mid: Provides<Session>
    // ..
}

Router::new().with(GET_USER.handle_with((SessionAuthLayer::new(store),), get_user))
```

`handle_with(layers, handler)` requires `Layers<Mid>`: one implementation per
declaration, in order. `Mid = ()` keeps `.handle(f)`; `.handle` on middleware
endpoints is a compile error ("use `handle_with`"). The runtime is an onion:
each layer gets raw request parts and `Next<Requires, Provides>`, and
`next.run(provided_tuple)` inserts the declared values into a per-request
context before the handler.

- Compile time: `Mid: Provides<T>`, `Layers<Mid>`, `Mid: Chain` (ordering,
  disjoint provides), `Errors<M::Errors>`, scheme types.
- Reuse: endpoint consts are unchanged across routers; handlers are reused
  under the same alias. Groups never rewrite; group-wide middleware is an
  alias or a typed `Group<Id, Mid>` constructor.
- Client: the alias is the contract; Rust and TS see the same errors and
  security. Cost: one defaulted parameter.

**Typed group constructor (sugar):**

```rust
pub struct Group<Id, Mid = ()> { /* .. */ }
impl<Id, Mid: MiddlewareList + Chain> Group<Id, Mid> {
    pub const fn get<In, Out, Err>(&self, id: &'static str, path: &'static str)
        -> Endpoint<In, Out, Err, Mid> { Endpoint::get(id, path) }
}
pub const USERS: Group<UsersGroup, (SessionAuth,)> = Group::new(UsersGroup);
```

### Design B — Effect-style typed `Api`/`Group` with endpoint rewriting

The literal PLAN-NEXT design:

```rust
let users = Group::new("users")
    .add(GET_USER)                 // Endpoint<In, Out, Err>
    .middleware::<SessionAuth>();  // rewrites to Endpoint<In, Out, Err, (SessionAuth,)>
```

`get_user: fn(RequestOf<GetUserApi>)` no longer matches the rewritten group;
every handler must be re-annotated or generic over `Mid` (closures cannot
be). TypeScript does not see this (structural types, one `api` value); Rust
does.

- Compile time: excellent; group-wide typed middleware is ergonomic.
- Reuse: worst. Different group middleware means new handlers; `Group` and
  `Router` become generic, `merge` needs type-level union or trait objects,
  diagnostics and type sizes grow.
- Client: must come from the rewritten API type, not the endpoint alias;
  "client from the same `Endpoint` const" stops being true. TS is unaffected
  (the spec is the same).
- This is exactly the owner's failure mode. **Do not build.**

### Design C — Security as an input part; everything else untyped layers

No `Mid`; add a fifth input slot `Auth<S, T>`:

```rust
type GetUserApi = Endpoint<
    (Path<UserPath>, Auth<Bearer<SessionToken>, Session>),
    response::Ok<User>, response::Of<UserNotFound>,
>;
```

`Auth` decodes before the handler (`req.auth: Session`); `Authenticate`
returns `Result<Session, E>` and `E` must be declared. All other middleware is
an untyped `Router::layer`/`Group::layer`: no type changes, no documented
errors.

- Compile time: security yes, general `Provides` no. Reuse is perfect; the
  Rust client calls `client.call(&EP, req)` with auth as a normal input, TS
  sees `securitySchemes`; error growth is only the auth error.
- Gap: request-scoped values (tenant, request id, flags) cannot reach the
  handler with a guarantee; no `Provided<T>`.

**Verdict:** the best minimal design if middleware means "security plus
infrastructure"; it cannot express `Provided<T>`.

### Design D — Runtime registry validated by `Router::validate()`

Middleware is a trait object on the router; the endpoint type is unchanged;
handlers read `req.get::<T>() -> Option<&T>` and declare requirements
somewhere for validation. Provides/errors are not compile-time checked. The
Rust client and TS output are unchanged, but missing typed errors. Only useful
for server-only behaviour, where A's `ServerLayer` is simpler.

### Comparison

| | A: endpoint `Mid` | B: typed API rewriting | C: auth part + layers | D: runtime registry |
|---|---|---|---|---|
| Handler `Provides` checked | yes | yes | n/a | no |
| Implementation/ordering checked | yes | yes | auth only | no |
| Middleware errors in reply | yes | yes | only auth | no |
| Endpoint const reuse | unchanged | rewritten per group | unchanged | unchanged |
| Handler reuse across groups | same alias | no | yes | yes |
| Rust client from endpoint alias | yes | no | yes | partly |
| TypeScript client | spec-only | spec-only | spec-only | spec-only |
| Group-wide typed middleware | alias/typed group | built in | auth only | no |
| Error-union growth | bounded concat | union | only auth | none |
| Compile cost/diagnostics | bounded | heavy | low | low |
| Security fit | first-class | first-class | good | ad hoc |

None of the designs needs user-facing macros; generated tuple impls are
committed Rust, like `union/tuples.rs`.

---

## 4. Recommended design (A)

### 4.1 The contract boundary

> If the handler or a client can observe it, it is in the endpoint type. If
> only the server's infrastructure observes it, it is an untyped layer.

Observable: provides a value the handler reads, fails with a client-visible
error, or changes the spec (security). Logging, tracing, metrics, CORS,
compression, timeouts and rate limiting are not.

> **Status:** the untyped half is implemented. `Router::layer(impl
> ServerLayer)` wraps each request with the matched endpoint, the request
> metadata and the inner future, and `ruse-tracing` uses it for request spans.
> Typed middleware (§4 above) and security (§5) remain deferred.

### 4.2 Endpoint, request and handler

```rust
pub struct Endpoint<In = (), Out = (), Err = (), Mid = ()> { /* .. */ }

pub trait EndpointTypes { type In; type Out; type Err; type Mid; }
pub type RequestOf<E> = Request<<E as EndpointTypes>::In, <E as EndpointTypes>::Mid>;
pub type ReplyOf<E> = Reply<<E as EndpointTypes>::Out, MergedErrors<E>>;

pub struct Request<In: InputType, Mid = ()> {
    pub path: In::Path,
    pub query: In::Query,
    pub headers: In::Headers,
    pub payload: <In::Payload as PayloadPart>::Value,
    context: Context,                 // TypeId -> Box<dyn Any + Send + Sync>
    _marker: PhantomData<fn() -> Mid>,
}

impl<In: InputType, Mid: MiddlewareList> Request<In, Mid> {
    pub fn provided<T: Send + Sync + 'static>(&self) -> &T where Mid: Provides<T>;
    pub fn provided_cloned<T: Clone + Send + Sync + 'static>(&self) -> T where Mid: Provides<T>;
}
```

`Context` is private: the accessor is the only way in, so availability is the
endpoint's type.

```rust
impl<In, Out, Err, Mid> Endpoint<In, Out, Err, Mid>
where Mid: NoMiddleware {  // sealed, only ()
    pub fn handle<F, ..>(self, handler: F) -> ErasedEndpoint { /* existing */ }
}

impl<In, Out, Err, Mid: MiddlewareList + Chain> Endpoint<In, Out, Err, Mid> {
    pub fn handle_with<L, F, Fut, HIn, HMid, HOut, HErr>(
        self, layers: L, handler: F,
    ) -> ErasedEndpoint
    where
        In: Specifies<HIn>,
        Mid: Specifies<HMid>,
        MergedErrors<Self>: Specifies<HErr>,
        L: Layers<Mid>,
        HIn: InputType + 'static,
        HMid: MiddlewareList,
        F: Fn(Request<HIn, HMid>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Reply<HOut, HErr>> + Send + 'static;
}
```

`NoMiddleware` is sealed with an `on_unimplemented` message: "this endpoint
declares middleware; use `handle_with`". `Specifies` preserves the
no-inference-from-handler rule for `Mid`. The existing `handle_raw` stays for
`Mid = ()`; middleware endpoints that need an undecoded body use
`handle_raw_with(layers, handler)`. `RawRequest<In, Mid>` gains the same
context and accessors.

### 4.3 Declarations and well-formedness

```rust
pub trait TypeList: 'static {}
pub trait Provides<T> {}
pub trait Concat<Rhs> { type Output; }

pub trait Middleware: Send + Sync + 'static {
    type Provides: TypeList;
    type Requires: TypeList;
    type Errors: ResponseSet;
}
pub trait SecurityMiddleware: Middleware { type Schemes: SchemeList; }
```

`Mid: Chain` checks, with generated tuple impls up to 8:

1. each `Requires[i]` is a subset of `Provides[0..i]`;
2. all `Provides` are pairwise disjoint (otherwise an accessor could silently
   see one of two values).

Violations fail at the endpoint definition; diagnostics name the position and
missing type. External dependencies (database, clock) are layer fields, not
`Requires`: the "no Effect `Layer` system" non-goal.

### 4.4 Implementations, ordering and the runtime

```rust
pub trait Layer<M: Middleware>: Send + Sync + 'static {
    fn call<'a>(&'a self, request: &'a mut RequestParts,
                next: Next<'a, M::Requires, M::Provides>)
        -> BoxFuture<'a, Result<HttpResponse<Body>, ErasedErrors>>;
}
pub trait SecurityLayer<M: SecurityMiddleware>: Send + Sync + 'static {
    fn call<'a>(&'a self, credential: Credential<M::Schemes>,
                request: &'a mut RequestParts,
                next: Next<'a, M::Requires, M::Provides>)
        -> BoxFuture<'a, Result<HttpResponse<Body>, ErasedErrors>>;
}
pub struct Next<'a, R: TypeList, P: TypeList>;
impl<'a, R: TypeList, P: TypeList> Next<'a, R, P> {
    pub fn get<T: Send + Sync + 'static>(&self) -> &'a T where R: Provides<T>;
    pub fn run(self, provided: P) -> BoxFuture<'a, Result<HttpResponse<Body>, ErasedErrors>>;
}
```

`run` takes `P`, so a middleware cannot forget a provided value; the adapter
inserts every tuple element before the next layer. `get` is bounded by `R`, so
it cannot read a later value. `Chain` guarantees the runtime values exist.

`Layers<Mid>` takes layer values in declaration order
(`GET_USER.handle_with((SessionAuthLayer::new(store),), get_user)`). Matching
in order keeps generated impls and errors simple; one middleware may take a
bare layer. Order-independent registration needs a `TypeId` registry (open).

`RequestParts` is the raw request plus matched path parameters: method, path,
query string, headers, body, timer. It excludes decoded parts because
middleware runs before decoding (auth rejects before a body is read) and must
not accidentally consume a streaming payload. Taking the body is terminal.
Security reads only headers and the query string.

### 4.5 Errors

```rust
type MergedErrors<E> = <<E as EndpointTypes>::Err as Concat<
    ErrorsOf<<E as EndpointTypes>::Mid>>>::Output;
```

`ErrorsOf<Mid>` concatenates each middleware's `Errors`. `ReplyOf<E>` accepts
endpoint and middleware errors; client and OpenAPI see the same list. At
`.handle_with` the adapter appends middleware `ResponseMeta`s, so encoding,
duplicate validation and the spec need no special cases.

- The merged list must fit the generated tuple impls (16); eight middleware and
  eight endpoint errors is the practical ceiling.
- A status or body declared by both endpoint and middleware is a
  `DuplicateStatus`/`DuplicateBody` validation error. The compile-time symptom
  remains "type annotations needed" at `Errors::new`, the MVP's existing
  trade-off.
- A security middleware's `Unauthorized` belongs only there, not in `Err`;
  existing 401 declarations need migrating.
- Middleware errors and handler errors are distinguished internally, which
  security needs for "try the next scheme".

### 4.6 Security

```rust
pub trait Name { const NAME: &'static str; const DESCRIPTION: Option<&'static str> = None; }
pub trait Scheme: Send + Sync + 'static {
    const SCHEME: SecurityScheme;
    type Credential: Send + Sync + 'static;
}
// Bearer<N>, Basic<N> and ApiKey<N>; credential is Redacted<String> or Credentials.

pub struct SessionAuth;
impl Middleware for SessionAuth {
    type Provides = (Session,);
    type Requires = ();
    type Errors = (errors::Unauthorized,);
}
impl SecurityMiddleware for SessionAuth {
    type Schemes = (security::Bearer<SessionToken>,);
}
```

`SessionToken: security::Name` supplies the OpenAPI name, description and
`bearerFormat`. The layer receives the decoded credential and proves what it
provides:

```rust
impl SecurityLayer<SessionAuth> for SessionAuthLayer {
    fn call<'a>(&'a self, token: Redacted<String>, _request: &'a mut RequestParts,
                next: Next<'a, (), (Session,)>) -> BoxFuture<'a, ..> {
        Box::pin(async move {
            match self.sessions.verify(token.expose()).await {
                Ok(session) => next.run((session,)).await,
                Err(_) => Err(Errors::new(errors::Unauthorized).erase()),
            }
        })
    }
}
```

Decoding mirrors Effect: Bearer is a case-insensitive scheme match after one
or more spaces (RFC 9110 §11.1); Basic is base64 split at the first colon
(RFC 7617 §2) with a `Redacted` password; ApiKey is a lowercase header, query
parameter or cookie. Missing/malformed credentials decode to an empty value;
the layer decides whether that is a 401. `SchemeList` gives `Credential`: one
scheme uses its own credential, several use a generated `Either` enum, tried
in order (auth failure means "try next", handler failure propagates).

`Redacted<T>` lives in the core (`new`, `expose`, `into_inner`; `Debug` prints
`Redacted(..)`). It deliberately does **not** implement `Serialize`/`Type`
(credentials never enter a schema) and is not constant-time.

`Basic` needs a small pure `base64` dependency. Cookies already exist:
ApiKey-in-cookie reads `Request::cookie`/`RawRequest::cookie`, and
`security::set_cookie(scheme, value) -> Cookie` defaults `Secure` and
`HttpOnly` on; the handler attaches it with `ResponseExt::set_cookie`.

### 4.7 Groups, routers, server-only layers

- `Group`/`Router` stay non-generic over `Mid` and never rewrite endpoint
  types. `Group<Id, Mid>` stamps `Mid` onto endpoints made through it, which
  is how "every endpoint in the group has auth" is written.
- `Router::layer`/`Group::layer` take an untyped `ServerLayer`:

```rust
pub trait ServerLayer: Send + Sync + 'static {
    fn call(&self, request: http::Request<Body>, next: ServerNext<'_>)
        -> BoxFuture<http::Response<Body>>;
}
```

It sees the request before routing/decoding and the response after encoding.
It may short-circuit, but that response is outside the contract: no typed
error, schema or client type. Tracing, logging, compression, CORS and rate
limiting belong here. This deliberately drops PLAN-NEXT's generic group/router
rewriting, which is what breaks handler and client reuse.

### 4.8 Rust client

The client is built from the endpoint alias, which includes `Mid`:

```rust
let user = GET_USER.call(&client, &GetUserRequest { path: UserPath { id } }).await?;
// Ok: Responses<response::Ok<User>>
// Err: ClientError<MergedErrors<GetUserApi>>

pub struct Client<C = ()>;
impl<C> Client<C> {
    pub fn with<S: Scheme>(self, credential: S::Credential) -> Client<(S, C)>;
    pub async fn call<E, Req>(&self, endpoint: &E, req: Req)
        -> Result<Responses<E::Out>, ClientError<MergedErrors<E>>>
    where E: EndpointTypes + ClientEndpoint, C: Covers<SecurityOf<E>>;
}
```

`SecurityOf<Mid>` flattens the `Schemes` of every security middleware;
`Covers` is a type-level subset check. No security means `SecurityOf<Mid> =
()`, covered by every client, so there is no friction. A client without a
`Bearer<SessionToken>` credential cannot call an endpoint that needs one:
`cargo check`, not a runtime surprise.

Client-side middleware is not needed: a request change the server observes is
either security (typed) or a `transformClient` decorator (section 7). Any
future client middleware must be untyped; `ENDPOINT.url(..)` is unaffected.

### 4.9 OpenAPI and TypeScript

At `.handle_with` the adapter records the merged `ResponseMeta`s and
`security(): &'static [SecurityScheme]` from `Mid`. `generate` writes
`components.securitySchemes` keyed by `Scheme::NAME`, one `{ name: [] }` per
scheme per operation (OpenAPI array = OR, "try in order"), rejects one name
with different definitions, and documents middleware errors like endpoint
errors (reserved 400/413/415/426 apply).

The TypeScript client comes from the spec (section 7), inheriting
securitySchemes, 401 and every middleware error. Server-only middleware never
appears there: only contract middleware writes to the spec.

### 4.10 Guarantee split

| Property | Checked by |
|---|---|
| handler reads `T`; middleware implemented | compile: `Mid: Provides<T>`, `Layers<Mid>` |
| ordering and unique provided types | compile: `Mid: Chain` |
| middleware error declared | compile: `Errors<M::Errors>` |
| scheme kind/location/credential | compile: `Scheme` |
| client has required credentials | compile: `C: Covers<SecurityOf<E>>` |
| scheme name conflicts | `generate` |
| duplicate status/body, routes/ids/path shapes | `Router::validate` |
| middleware behaves correctly | tests/runtime |

---

## 5. Implementation plan (replaces PLAN-NEXT sections 4 and 5)

1. **Plumbing.** Add `Mid = ()` to `Endpoint`, `EndpointTypes::Mid`,
   `Request<In, Mid>`, `RequestOf`, `ReplyOf` (merged errors via `Concat`);
   add `NoMiddleware` and the `handle`/`handle_with` split. Gate: every
   existing test and example compiles unchanged.
2. **Type lists.** `TypeList`, `Provides<T>`, `Concat`, `Contains` up to 8;
   `MiddlewareList`, `Chain` (requires subset, disjoint provides), generated
   by `scripts/gen-tuples.rs` or a sibling and committed like `tuples.rs`.
   trybuild tests for ordering, duplicates and over-cap.
3. **Runtime chain.** `RequestParts`, `Context`, `Next`, `Layer`, `Layers`,
   `handle_with`; build the onion once, insert provided tuples per request,
   put the context into the adapter. `ErasedEndpoint` gets merged error metas;
   `Request::provided`/`provided_cloned`. Tests: ordering, short-circuit,
   error encoding, provided values, streaming and WebSocket pass-through.
4. **Security.** `Redacted`, `Name`/`Scheme`/`Bearer`/`Basic`/`ApiKey`,
   `Credentials`, `SchemeList`/`Credential`, RFC 9110/7617 decoding, `base64`,
   `SecurityLayer`, try-in-order, `security::set_cookie`. Test each scheme,
   bad credentials, multiple schemes and the 401 body.
5. **OpenAPI.** `ErasedEndpoint::security()`, `securitySchemes`, per-operation
   `security`, name conflicts, middleware errors in responses; snapshot,
   schema-validation and round-trip tests (accept intentional changes with
   `INSTA_UPDATE=always` after review).
6. **Groups/layers.** `Group<Id, Mid>` endpoint constructors that stamp `Mid`;
   `ServerLayer` on `Router`/`Group`; tests for short-circuiting and for no
   effect on types or spec.
7. **Client hooks (section 7).** `Client<C>`, `with<S: Scheme>`,
   `Covers<SecurityOf<E>>`; client errors include merged middleware errors.
   TS stays spec-only; test that a server-only layer changes nothing.
8. **Example/docs.** New `examples/middleware` with bearer auth, a typed group
   constructor, a tracing layer and a custom 401 body; `examples/basic` stays
   the MVP reference. Document every public item.
9. **Plan rewrite.** Section 4: contract/layer boundary, `Mid`,
   `Provides`/`Requires`/`Errors`, `handle_with`, typed groups, no rewriting;
   section 5: `Scheme`/`Name`, credential decoding, OpenAPI mapping, cookies.

---

## 6. Open questions for the owner

1. **`Mid` vs auth-as-input (A vs C).** A is more capable; C is smaller. Is a
   defaulted fourth parameter acceptable?
2. **Middleware errors in `ReplyOf`.** Merge them (recommended) or keep them
   only in middleware/client? Merging costs tuple length and a 401 duplicate
   rule.
3. **Group ergonomics.** Is `Group<Id, Mid>` enough, or do you want a GAT
   `GroupDef::Endpoint<In, Out, Err>` alias? The former is const-friendly.
4. **`Requires` semantics.** Confirm "values from earlier middleware", with
   external dependencies captured in the layer value. If it means outer
   services, the design grows towards Effect and needs `State`.
5. **Layer ordering.** Declaration-order tuples (simpler, better errors) or a
   `TypeId` registry for arbitrary order?
6. **Multiple schemes.** OR semantics (`Either` credential, try in order) in
   v1, or one scheme per middleware with composition for AND?
7. **Security cookies.** Is `security::set_cookie(..) -> Cookie` (attached
   with `ResponseExt::set_cookie`) the right shape, or a pre-response hook?
8. **Limits.** Eight middleware and sixteen merged errors: reasonable?
9. **Client middleware and `base64`.** Are `transformClient` and typed
   credentials enough, and may the core take the pure `base64` dependency?

---

## Appendix: Effect source references

Relative to `packages/effect/src/unstable/httpapi/` on `main`:

- `HttpApiMiddleware.ts` — `AnyId`, `Provides`, `Requires`, `ApplyServices`,
  `Service`, the middleware/security/client types, `layerClient`.
- `HttpApiEndpoint.ts:140-176` parameters; `:200-212` `.middleware`;
  `:270-279` merged errors; `:400-437` `Middleware*`/`Errors`; `:700-711`
  `ExcludeProvided`; `:754-779` `AddMiddleware`.
- `HttpApiGroup.ts`, `HttpApi.ts:54-67`, `97-106`, `179-184` — group/API
  `.middleware` and the "added later" gotcha.
- `HttpApiBuilder.ts:164-175`, `:836-852`, `:859-904`, `:476-533`,
  `:542-555` — requirements, application, security, cookie.
- `HttpApiClient.ts:139-160`, `:293-320`, `:488`, `516`, `561`, `583`;
  `HttpApiSecurity.ts`; `OpenApi.ts:470-497`, `:809-853`.