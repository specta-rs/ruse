# Ruse Plan: Middleware and Security

**Status:** implemented (see §6 for what each step became, including the
places it deviated from this design). This
replaces sections 4 and 5 of [PLAN-NEXT.md](./PLAN-NEXT.md).

## The problem

A typed Rust client needs to know which errors a call can return and which
credentials it has to send. At the call site, `GET_USER.call(&client, args)`,
the compiler sees two types: the endpoint's and the client's. Middleware that
adds errors or needs credentials therefore has to be reachable from one of
them.

The first draft of this plan (Design A) put the full middleware list on every
endpoint: `Endpoint<In, Out, Err, (SessionAuth, RateLimit)>`. That works, but
every endpoint has to restate the stack it runs under, and adding auth to a
group means editing every endpoint in it.

Effect avoids this because its client is built from the whole API value
(`HttpApiClient.make(api)`): middleware lives on the API and its groups, and
the endpoint never lists it. Ruse copies that hierarchy, but with **types**
instead of a value. An endpoint names its group type, the group type names its
middleware and its API type, and the API type names API-wide middleware. The
endpoint names one type. Everything else is found from it.

## Decisions

| Question | Decision |
|---|---|
| Where the middleware set lives | The endpoint names a group type; `GroupDef` and `ApiDef` list middleware |
| Levels | API, group and endpoint, like Effect. Endpoint extras are `With<G, M>` in the group slot |
| Handler signature | One fixed signature, `Fn(RequestOf<E>) -> ReplyOf<E>`, never inferred from the handler |
| Provided values | `req.provided`, typed from the endpoint's stack; `get::<T>()` finds a value by type |
| `State<S>` | Folded into Provides; `handle_state` and its inference go away |
| Implementations | Supplied on the runtime `Api`/`Group` values and `handle_with`; a missing one is a compile error (typestate) |
| `Requires` | Values provided by middleware outside it (API, then group, then endpoint); external dependencies are layer fields |
| Duplicate Provides | Compile error |
| Middleware errors | Merged into `ReplyOf<E>`, the client and `OpenAPI` |
| Client credentials | Typed set on the client, checked per call |
| Client-side middleware | Not in v1, tracked in [#3](https://github.com/specta-rs/ruse/issues/3) |
| Groups | `Endpoint<.., G = ()>`; typed `Group<G>` replaces `Group::new("id")` |
| Limits, `Redacted`, `base64`, cookie helper, scheme decoding | As in the first draft (kept in §4.7) |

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

---

## 2. Design

### 2.1 Declarations

```rust
/// A middleware declaration. Inert: no behaviour, only types.
pub trait Middleware: 'static {
    type Provides: TypeList;  // values inserted for everything inside it
    type Requires: TypeList;  // values it reads from middleware outside it
    type Errors: ResponseSet; // merged into every endpoint it applies to
}

/// API-wide middleware, like `HttpApi.middleware`.
pub trait ApiDef: 'static {
    type Middleware: MiddlewareList;
}

/// A group: identity, prefix, API and middleware, like `HttpApiGroup`.
pub trait GroupDef: 'static {
    const ID: &'static str;
    const PREFIX: Option<&'static str> = None;
    const TOP_LEVEL: bool = false;
    type Api: ApiDef;              // `()` for no API-wide middleware
    type Middleware: MiddlewareList;
}

/// Endpoint-specific middleware on top of a group's (or none).
pub struct With<G, M>(PhantomData<fn() -> (G, M)>);
```

`TypeList` and `MiddlewareList` are flat tuples up to 8 in user code;
internally they're converted to cons lists (§3). Associated type defaults are
unstable, so `type Api = ();` and `type Middleware = ();` are written out.

The endpoint's last slot is anything implementing the sealed `Stack` trait:
`()`, any `G: GroupDef` (blanket impl) and `With<S, M>`. `Stack` computes the
effective middleware, outermost first: `Api::Middleware ++
Group::Middleware ++ M`.

```rust
pub struct Users;
impl GroupDef for Users {
    const ID: &'static str = "users";
    const PREFIX: Option<&'static str> = Some("/users");
    type Api = MyApi;
    type Middleware = (SessionAuth,);
}

pub struct MyApi;
impl ApiDef for MyApi { type Middleware = (RequestId,); }
```

### 2.2 Endpoints

```rust
pub struct Endpoint<In = (), Out = (), Err = (), G = ()> { .. }

// Most endpoints name only their group.
type GetUserApi = Endpoint<Path<UserPath>, response::Ok<User>, response::Of<UserNotFound>, Users>;
pub const GET_USER: GetUserApi = Endpoint::get("getUser", "/:id");

// Endpoint-level extras, like Effect's `endpoint.middleware(..)`.
type CreateUserApi = Endpoint<Json<NewUser>, response::Created<User>, (), With<Users, (RateLimit,)>>;

// Groupless, with or without middleware.
type HealthApi = Endpoint;
type WebhookApi = Endpoint<Bytes, (), (), With<(), (Signature,)>>;
```

`G = ()` keeps every existing endpoint compiling unchanged.

### 2.3 Handlers

There is one handler signature, and every type in it comes from the endpoint:

```rust
pub type RequestOf<E> = Request<InOf<E>, ProvidesOf<E>>;
pub type ReplyOf<E> = Reply<OutOf<E>, MergedErrors<E>>;

async fn get_user(req: RequestOf<GetUserApi>) -> ReplyOf<GetUserApi> {
    let session: &Session = req.provided.get();   // index trick, I inferred
    let id: &RequestIdValue = req.provided.get();
    // ..
}
```

```rust
pub struct Request<In: InputType, P = Nil> {
    pub path: In::Path,
    pub query: In::Query,
    pub headers: In::Headers,
    pub payload: <In::Payload as PayloadPart>::Value,
    pub provided: Provided<P>,
    // raw parts, cookies
}

impl<P> Provided<P> {
    pub fn get<T, I>(&self) -> &T where P: Has<T, I>;
    pub fn take<T, I>(self) -> (T, Provided<P::Rest>) where P: Remove<T, I>;
}
```

`ProvidesOf<E>` is the concatenation of every effective middleware's
`Provides`. The handler is checked with `Specifies` exactly like `In`, `Out`
and `Err` today, so a closure takes `req`'s type from the endpoint and a named
function must match it. `RawRequest<In, P>` gains the same field.

### 2.4 Implementations and typestate

A layer implements one declaration:

```rust
pub trait Layer: Send + Sync + 'static {
    type Middleware: Middleware;

    fn call<'a>(
        &'a self,
        request: &'a mut RequestParts,
        next: Next<'a, Self::Middleware>,
    ) -> BoxFuture<'a, Result<HttpResponse<Body>, Errors<ErrorsOf<Self::Middleware>>>>;
}

impl<'a, M: Middleware> Next<'a, M> {
    /// A value from middleware outside this one. Bounded by `M::Requires`.
    pub fn get<T, I>(&self) -> &'a T where RequiresOf<M>: Has<T, I>;
    /// Runs the rest of the stack. Takes every provided value, so none can be forgotten.
    pub fn run(self, provided: M::Provides) -> BoxFuture<'a, HttpResponse<Body>>;
}
```

The layer's failures are `Errors<M::Errors>`, typed, so it can only fail with
what it declared. `next.run` returns the encoded inner response, which keeps
middleware failures apart from handler failures (security needs this for
"try the next scheme").

`RequestParts` is the raw request plus matched path parameters: method, URI,
headers, body and timer. Middleware runs before decoding; taking the body is
terminal.

Implementations are supplied on runtime values that carry a typestate list of
what's still missing. Each `.middleware(layer)` call removes
`L::Middleware` from it (`Remove<M, I>`, index inferred), so supplying one
twice, or one the type doesn't declare, fails to compile. Only a complete
value can be used:

```rust
let users = Group::<Users>::new()                  // Group<Users, Missing = (SessionAuth,)>
    .middleware(SessionAuthLayer::new(store))      // Group<Users, ()>
    .annotate(OpenAPI::Description("User management"))
    .with(GET_USER.handle(get_user))
    .with(CREATE_USER.handle_with((RateLimitLayer::new(10),), create_user));

let router = Api::<MyApi>::new()                   // Api<MyApi, Missing = (RequestId,)>
    .middleware(RequestIdLayer)
    .group(users)                                  // requires Users::Api = MyApi and a complete group
    .into_router();                                // requires the API to be complete
```

- `Endpoint::handle` exists only when the endpoint has no endpoint-level
  middleware (`G` is `()` or a group). `With<_, M>` endpoints use
  `handle_with(layers, f)`, where `layers` supplies every element of `M` in any
  order (same typestate removal, all at once).
- `handle` returns `Handled<G>`, which is an `ErasedEndpoint` tagged with its
  group. `Group<G>::with` takes `Handled<G>`, and `Router::with` takes
  `Handled<()>`. A grouped endpoint can't be added anywhere else.
- `Router::group` takes complete groups whose `Api` is `()`. Groups under an
  API go through `Api::group`.
- `Api` and `Group` erase into the existing untyped `Router`, so `merge`,
  `nest`, `ServerLayer`s and the adapters don't change.

The runtime is an onion built once per endpoint when it's added, outermost
first. Each `next.run(values)` moves the values into a per-request type map;
the adapter builds `Provided<P>` from it by `TypeId` before calling the
handler.

### 2.5 State becomes a middleware

`State<S>` and `handle_state` are removed. A built-in declaration provides a
value with no behaviour:

```rust
pub struct Provide<T>(PhantomData<T>);  // Provides = (T,), Requires = (), Errors = ()

impl GroupDef for Users { type Middleware = (Provide<AppState>, SessionAuth); .. }

Group::<Users>::new().state(app_state)     // sugar for .middleware(ProvideLayer(app_state))
```

A missing state value is now a compile error instead of a
`Router::validate` failure, and handlers read it with
`req.provided.get::<AppState>()`.

### 2.6 Errors

```rust
pub type MergedErrors<E> = Merge<ErrOf<E>, MiddlewareErrorsOf<E>>;
```

`Merge<A, B>` is a response set union. `Contains` moves from a `const I:
usize` index to a type-level one, which lets `Merge` forward to either side
(`Left<I>`/`Right<I>`) without const generic arithmetic. User code doesn't
change because the index is always inferred (`take::<T, _>()` still works).
`ResponseSet::metas` and `DecodeResponses` concatenate both sides, so the
handler, the client and `OpenAPI` see one list. An endpoint with no
middleware keeps `MergedErrors<E> = Err`.

The same status or body declared by both the endpoint and a middleware is a
`DuplicateStatus`/`DuplicateBody` validation error. A type declared twice
can't be built (`Errors::new` is ambiguous), which is the MVP's existing
trade-off.

### 2.7 Security

Security is a middleware whose declaration also lists schemes:

```rust
pub trait SecurityMiddleware: Middleware { type Schemes: SchemeList; }
pub trait SecurityLayer: Send + Sync + 'static {
    type Middleware: SecurityMiddleware;
    fn call<'a>(&'a self, credential: CredentialOf<Self::Middleware>,
                request: &'a mut RequestParts, next: Next<'a, Self::Middleware>)
        -> BoxFuture<'a, Result<HttpResponse<Body>, Errors<ErrorsOf<Self::Middleware>>>>;
}
```

These are unchanged from the first draft:
- `Name` gives the `OpenAPI` name and description.
- `Bearer<N>`, `Basic<N>` and `ApiKey<N>` decode per RFC 9110 §11.1 and RFC 7617 §2.
- A missing credential decodes to an empty value, and the layer decides on the 401.
- Several schemes are OR, tried in order with an `Either` credential.
- `Redacted<T>` lives in core, with no `Serialize` or `Type` impls.
- Core takes a pure `base64` dependency.
- `security::set_cookie(..) -> Cookie` is `Secure` and `HttpOnly` by default.
- Caps: 8 middleware per effective stack and 16 merged errors.

### 2.8 Rust client

The client gets everything from the endpoint's type:

```rust
let client = Client::new(transport)
    .base_url("http://localhost:3000")
    .credential::<Bearer<SessionToken>>(token);   // Client<T, Creds = (Bearer<SessionToken>,)>

let user = GET_USER.call(&client, args).await?;
// Ok:  Responses<response::Ok<User>>
// Err: ClientError<Errors<MergedErrors<GetUserApi>>>, including Unauthorized
```

- `call` requires `Creds: Covers<SecurityOf<E>>`. Calling an endpoint behind
  `SessionAuth` without a bearer token fails to compile. Endpoints without
  security have `SecurityOf<E> = ()`, covered by every client.
- *Revised during step 7:* "covers one of the schemes" can't be checked on
  stable Rust (with two matching credentials the index is ambiguous). The
  client authenticates per security middleware instead,
  `client.authenticate::<SessionAuth>(credential)`, where the credential
  value picks the scheme, and `call` requires an exact match for each
  security middleware in the endpoint's stack.
- The group prefix comes from `G::PREFIX`, so grouped endpoints get their
  full path without `Routes::of`. `Routes` stays for `nest`/`merge` prefixes.
- `map_request`/`map_response` stay as the untyped escape hatch. Typed client
  middleware is #3.

### 2.9 OpenAPI and TypeScript

When an endpoint is handled, the adapter records:
- the merged `ResponseMeta`s;
- `security(): &'static [SecurityScheme]` from the effective stack.

`generate` then:
- writes `components.securitySchemes`;
- writes one `{ name: [] }` per scheme per operation;
- rejects one name with two definitions;
- documents middleware errors like endpoint errors.

The TypeScript client comes from the spec, so it inherits all of this.
`ServerLayer`s never reach the spec.

### 2.10 What is checked where

| Property | Checked by |
|---|---|
| handler reads `T` | compile: `ProvidesOf<E>: Has<T, I>` |
| every declared middleware implemented, once | compile: typestate on `Api`, `Group`, `handle_with` |
| `Requires` satisfied by outer middleware | compile: checked when the endpoint is handled |
| no type provided twice | compile: ambiguity at `handle` (see §3) |
| endpoint added to its own group/API | compile: `Handled<G>` |
| middleware fails only with declared errors | compile: `Errors<M::Errors>` |
| client has the credentials | compile: `Covers<SecurityOf<E>>` |
| duplicate status/body, scheme name conflicts | `Router::validate`, `generate` |

## 3. Type-level mechanics

These were prototyped on Rust 1.100 stable before the plan was written:

- **Lists** are cons lists (`(H, Tail)`, `()`), converted from flat tuples
  by generated `TypeList` impls up to 8. Concatenation, `Has<T, I>` and
  `Remove<T, I>` are recursive and need no generated impls. `I` is a
  type-level path (`Here`, `There<I>`) and is always inferred.
- **The `Stack` slot** has impls for `()`, a blanket impl for `G: GroupDef`
  and one for `With<S, M>`. These don't overlap because `GroupDef` is local
  and sealed against `()`/`With`.
- **Typestate removal** (`Missing: Remove<L::Middleware, I>`) resolves as
  expected.
- **Duplicate detection** uses `AllUnique<Idx>`: the list must find every
  element at a single inferred index. A duplicated `T` makes `Has<T, _>`
  ambiguous, so the error is rustc's "type annotations needed … multiple impls
  satisfying `Has<A, _>`". That is a hard error, but not a friendly one.
  `const` `TypeId` comparison would give a better message, but it is still
  unstable (`PartialEq` isn't a stable const trait). The doc for `handle`
  explains the message, and a UI test pins it.
- `Specifies` still covers `P`, so a closure handler destructures
  `req.provided` with types from the endpoint.

## 4. Server-only layers

Unchanged and already implemented. `Router::layer(impl ServerLayer)` is for
behaviour the client can't observe: tracing, logging, metrics, CORS,
compression and timeouts. It never changes types or the spec.

## 5. Open items

- [#3](https://github.com/specta-rs/ruse/issues/3): typed client middleware
  (`requiredForClient`).
- Merging two `Api`-built routers works (they're untyped by then), but the
  client then needs `Routes` for `nest` prefixes, as it does today.
- `ruse-workers` builds routers lazily with non-`Send` futures. Layers follow
  the handler futures' `Send` bounds; check this during step 5.

## 6. Implementation steps

1. **Type lists.** `TypeList`, cons conversion, `Concat`, `Has`, `Remove`,
   `AllUnique`, with unit and UI tests. *(done: `middleware::list`)*
2. **Declarations and the slot.** `Middleware`, `ApiDef`, `GroupDef`, `With`,
   `Stack`; `Endpoint<In, Out, Err, G = ()>`; `EndpointTypes::Group`;
   `ProvidesOf`. Gate: every existing test and example compiles unchanged.
   *(done. `Chain` checks `Requires` and duplicates. `handle*` and `call`
   only exist for `G = ()` until steps 4–5.)*
3. **Errors.** Type-level `Contains` index, `Merge`, `MergedErrors`,
   `ReplyOf` and the client error type. *(done. `Contains<T, I>` uses
   `At<N>`/`Left<I>`/`Right<I>`; an explicit `take::<T, 0>()` becomes
   `take::<T, _>()`. `Middleware::ERRORS` annotates middleware errors. The
   client's `call`/`url` work for any group slot and include
   `GroupDef::PREFIX`, which was planned for step 9.)*
4. **Requests.** `Provided<P>`, `Request<In, P>`, `RequestOf`; `handle`
   checks `P` with `Specifies`. *(done for the types: `req.provided` with
   `get`/`get_mut`/`take`. Until step 5 every handled endpoint has `P = Nil`,
   so the `Specifies` check on `P` lands with `handle` for grouped
   endpoints.)*
5. **Runtime.** `Layer`, `Next`, `RequestParts`, the per-request map and
   the onion; typed `Group<G, Missing>`, `Api<A, Missing>`, `handle_with`,
   `Handled<G>`. Remove untyped `Group::new`. Tests: order, short-circuit,
   typed errors, provided values, streaming and WebSockets pass through.
   *(done. `handle` returns an `ErasedEndpoint` for ungrouped endpoints, so
   existing code is unchanged, and `Handled<G>` for grouped ones. Missing
   layers report "the middleware `Cons<..>` still need layers", and `handle`
   on an endpoint with its own middleware points at `handle_with`. Notes:
   `handle_state` still works for grouped endpoints whose stack has no
   middleware, until step 6. The docs UIs used a runtime group id to
   namespace operation ids; they now build `"{path}.{id}"` and leak it once
   per docs router. A middleware with no errors still makes `ReplyOf` a
   `Merge<Err, Merge<(), ..>>`, so handlers should name `ReplyOf<E>`.
   Streaming and WebSocket pass-through aren't tested yet.)*
6. **State.** `Provide<T>`, `.state(v)` sugar; remove `State`/`handle_state`
   and the validate-time state check. *(done. `State<T>` is now the layer for
   `Provide<T>`, so `.middleware(State(v))` and `Group::state(v)`/
   `Api::state(v)` supply a value. `Router::state` is gone because a router
   has no stack type: an ungrouped endpoint declares
   `With<(), (Provide<T>,)>` and uses `handle_with((State(v),), f)`. Merged
   and nested routers no longer carry state scopes; each endpoint carries its
   own layers.)*
7. **Security.** Schemes, decoding, `SecurityLayer`, try-in-order,
   `Redacted`, cookies. *(done. Schemes are declared with a new required
   `Middleware::Security` (`()` for none) rather than a `SecurityMiddleware`
   subtrait, so `OpenAPI` and the client read them from every stack. Several
   schemes give the layer a `one_of::Two`/`Three`/`Four` with the first
   scheme the request carries. Unlike Effect, a failed scheme isn't retried
   with the next: the layer sees one credential. `ApiKey::<N>::cookie(v)` is
   the cookie helper.)*
8. **OpenAPI.** Security schemes, middleware errors, snapshots. *(done.
   Each operation's `security` is every combination of one scheme per
   security middleware; two schemes with one name and different definitions
   are `Error::ConflictingSecurityScheme`. Tested against the official 3.1
   schema. The TypeScript generator reads the router, so it already sees
   middleware errors; it doesn't take credentials yet.)*
9. **Client.** `Client<T, Creds>`, `credential`, `Covers`, `G::PREFIX` paths.
   *(done as `Client<T, A>` and `authenticate::<M>(CredentialOf<M>)`: the
   credential is the type `M`'s layer receives, so several schemes are
   chosen with a `one_of` value. `call` requires `A` to cover the stack's
   security middleware, reported as "the client hasn't authenticated for
   this endpoint's security middleware". Credentials are only sent to
   endpoints behind their middleware.)*
10. **Examples and docs.** `examples/middleware`; migrate
    `examples/composition`; update PLAN-NEXT §4/§5 checkboxes. *(done.
    `examples/middleware` has an API-wide request id, a group with state and
    bearer auth, an endpoint-level rate limit that requires the session, a
    login endpoint and client tests. A streaming response is tested through
    middleware; WebSocket upgrades go through the same response path but
    aren't tested separately.)*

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