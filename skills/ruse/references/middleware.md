# Middleware, state and security

Typed middleware is for behaviour a handler or client can observe: values
handed to handlers, errors added to endpoints, credentials. Server-only
behaviour (logging, tracing, metrics, CORS-like header tweaks) is a
`ServerLayer` on the `Router` instead and never touches endpoint types.

Canonical example:
<https://github.com/specta-rs/ruse/blob/main/examples/middleware/src/main.rs>.

## Declare

A declaration is an empty type implementing `Middleware`; write every
associated type out (`()` means none):

```rust
use ruse::{Middleware, errors, response, Input};

struct SessionAuth;
impl Middleware for SessionAuth {
    type Provides = (Session,);                       // handed to everything inside
    type Requires = ();                               // read from middleware outside
    type Errors = response::Of<errors::Unauthorized>; // joins every endpoint's errors
    type Security = (ruse::security::Bearer<SessionToken>,); // documented + client must authenticate
}
```

`Provides`/`Requires` are tuples of up to eight types. External dependencies
(a DB pool) are fields of the layer, not `Requires`.

## Attach

- API-wide: `impl ApiDef for MyApi { type Middleware = (RequestIds,); type Policy = (); }`
  and `GroupDef::Api = MyApi`.
- Group-wide: `GroupDef::Middleware = (Provide<AppState>, SessionAuth)`.
- One endpoint: `G = With<Users, (RateLimit,)>` (or `With<(), (..)>` without
  a group).

Order, outermost first: API → group → endpoint. A middleware's `Requires` must
be provided by one earlier in that order (compile-time check).

The endpoint never lists middleware errors itself: `ME: Endpoint<Input,
response::Ok<User>, (), Users>` can still fail with `Unauthorized`.

## Implement

```rust
use ruse::{Body, Errors, LayerRequest, Next, Input};
use http::Response as HttpResponse;

struct RequestIdsLayer { next: std::sync::atomic::AtomicU64 }

impl ruse::Layer for RequestIdsLayer {
    type Middleware = RequestIds;

    async fn call(
        &self,
        request: LayerRequest,
        next: Next<RequestIds>,
    ) -> Result<HttpResponse<Body>, Errors<()>> {   // Errors<the declaration's Errors>
        let id = self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut response = next.run(request, (RequestId(id),)).await; // pass Provides
        response.headers_mut().insert("x-request-id", id.into());
        Ok(response)
    }
}
```

Read a required value inside a layer with `next.get::<T>()`.

## Security middleware

A security middleware implements `ruse::security::SecurityLayer` instead of
`Layer`. It checks one credential and returns the `Provides` tuple; it never
sees `Next`:

```rust
use ruse::{Errors, errors, security::{AuthCx, AuthResult, CredentialOf, SecurityLayer}};

impl SecurityLayer for SessionAuthLayer {
    type Middleware = SessionAuth;

    async fn authenticate(
        &self,
        token: CredentialOf<SessionAuth>,       // Redacted<String> for bearer/API key, Credentials for basic
        cx: &mut AuthCx<'_, SessionAuth>,       // method/uri/headers/path_param/cookie, get::<Required>(), on_response
    ) -> AuthResult<SessionAuth> {              // Result<Provides, Errors<Errors>>
        let user = self.sessions.get(token.expose()).ok_or_else(|| Errors::new(errors::Unauthorized))?;
        Ok((Session { user },))
    }
}
```

With several schemes (`type Security = (ApiKey<Cookie>, Bearer<Token>)`) the
credential is a `one_of::Two`/`Three`/`Four`, and ruse tries **every
credential the request carries, in declaration order**:

- the first `Ok` wins; the rest of the stack runs once with its values;
- if all fail, the **last** failure is the response;
- with none present, `authenticate` runs once with the first scheme's empty
  credential (empty token / empty `Credentials`) — reject it.

So an expired cookie plus a valid bearer token gets in (Effect's security
loop). `OpenAPI` is unchanged: schemes in one middleware are alternatives,
separate middleware are all required.

Schemes: `Bearer<N>`, `Basic<N>`, `ApiKey<N>` (with `ApiKeyName`: header,
query or cookie), `OAuth2<N>` (`OAuth2Name` with `OAuthFlows`),
`OpenIdConnect<N>`. `N: security::Name` gives the OpenAPI scheme name and
description.

### Custom schemes

Implement `security::Scheme` for anything else (DPoP, signed requests) rather
than faking an `ApiKey`:

```rust
use ruse::security::{self, Redacted, Scheme, SchemeKind, SchemeMeta};

struct Dpop;
impl Scheme for Dpop {
    const META: SchemeMeta = SchemeMeta {
        name: "dpop",
        description: None,
        kind: SchemeKind::Http { scheme: "DPoP" },     // {"type":"http","scheme":"DPoP"}
    };
    type Credential = DpopToken;                       // your type, Send + Sync

    fn decode(request: &ruse::LayerRequest) -> DpopToken { /* never fails; empty when missing */ }
    fn present(credential: &DpopToken) -> bool { !credential.token.expose().is_empty() }
    fn apply(credential: &DpopToken, request: &mut http::Request<ruse::Body>) {
        security::set_authorization(request, "DPoP", credential.token.expose());
        // + the `DPoP` proof header
    }
}
```

`security::authorization(headers, "dpop")` reads `Authorization: DPoP <x>`
(case-insensitive). Full example: the `Scheme` docs.

## Response hooks

`LayerRequest::on_response(|parts| ..)` (and `AuthCx::on_response`) changes
the final response of the endpoint's middleware stack: the handler's
response, a handler or middleware error, or the layer's own error. Hooks run
in registration order, after every layer has returned, on any response
produced after they were registered (including ones that never reached the
handler). A `SecurityLayer` attempt that fails loses its hooks when the next
credential is tried; the returned failure keeps them, so a `401` can carry
`WWW-Authenticate`:

```rust
cx.on_response(|parts| {
    parts.headers.insert(http::header::WWW_AUTHENTICATE, http::HeaderValue::from_static("Bearer"));
});
```

Server layers (`ServerLayer`) wrap outside and see the hooked response.
Handlers can't register hooks; return headers in a typed response instead.

## Panics

Every router catches a panic in a handler (including decoding), middleware,
fallback or server layer. That request gets an empty `500` with a
`ruse::Panicked` response extension (`panicked.message()`); others carry
on, and the message is never sent. Hooks registered before the panic still
run on that `500`.

To make it a declared error, list `CatchPanic<E>` first (it catches what's
inside it) and supply `CatchPanicLayer`:

```rust
impl ApiDef for MyApi {
    type Middleware = (CatchPanic, RequestIds); // CatchPanic = CatchPanic<errors::InternalServerError>
    type Policy = ();
}

Api::<MyApi>::new()
    .middleware(CatchPanicLayer::default())     // 500 {"_tag":"InternalServerError"}
    // or a custom error: CatchPanicLayer::new(|panicked: &Panicked| Crashed { .. })
```

`response::Of<E>` then joins every endpoint's errors: handler types,
OpenAPI and the client see it. The encoded error keeps `Panicked`. A
streamed body that panics after the head ends with a `Panicked` error
(truncated response). Under `panic = "abort"` (wasm32 default) nothing is
caught.

## Supply

```rust
let users = Group::<Users>::new()
    .state(AppState::default())                 // for Provide<AppState>
    .middleware(SessionAuthLayer { .. })        // for SessionAuth
    .with(me())
    .with(rename(5));                           // endpoint-level layers: RENAME.handle_with((RateLimitLayer{..},), ..)

let router = Api::<MyApi>::new()
    .middleware(RequestIdsLayer::default())
    .group(users)
    .into_router();
```

Every declared middleware needs exactly one layer, supplied (in any order) on
the `Group`/`Api` that declares it; missing, duplicate or undeclared layers
fail to compile.

## Read in handlers

```rust
let session: &Session = req.provided.get();
let state: &AppState = req.provided.get();
```

## Client side

A client must *cover* every client-required middleware in an endpoint's stack
(API → group → endpoint) before `Endpoint::call` compiles. Client-required
means: any security middleware, plus any middleware with
`type Security = ruse::security::ClientRequired;` (request signing,
idempotency keys). `ClientOptional<(Bearer<T>,)>` makes a security middleware
optional for clients (anonymous access allowed).

```rust
use ruse::client::{ByScheme, ClientCx, ClientLayer, ClientLayerError, ClientNext};

let client = ruse::test::client(router)
    // a fixed credential, sent the way the scheme says
    .authenticate::<SessionAuth>(ruse::security::Redacted::new(token))
    // a credential per request (rotating tokens, proofs bound to method + URI)
    .authenticate_with::<AdminAuth>(|cx: ClientCx| async move {
        Ok::<_, MyError>(sign(cx.method(), cx.uri()).await?)
    })
    // one provider for EVERY middleware whose Security lists the scheme
    .authenticate_scheme::<Dpop>(|cx: ClientCx| async move { Ok::<_, MyError>(dpop(&cx)) })
    // the base: any ClientLayer<M> (or ClientLayer<ByScheme<S>>)
    .layer::<Signed>(Signer);

struct Signer;
impl ClientLayer<Signed> for Signer {
    type Error = std::convert::Infallible;          // surfaces as ClientError::Layer
    async fn call(&self, cx: &ClientCx, mut request: http::Request<ruse::Body>, next: ClientNext<'_>)
        -> Result<http::Response<ruse::Body>, ClientLayerError<Self::Error>> {
        request.headers_mut().insert("x-signature", signature(cx.method(), cx.uri()));
        Ok(next.run(request).await?)                 // can inspect/retry the response
    }
}
```

- Layers run only for endpoints behind a middleware they cover, outermost
  middleware first, each once per call. `map_request`/`map_response` run
  innermost, next to the transport, on every call; both are async and get
  `ClientCx` (`|cx, request| async move { request }`).
- `ClientCx`: `operation_id()`, `id()`, `group()`, `path()` (route
  pattern), `method()`, `uri()`, `middleware()`, `has_middleware::<M>()`.
- Cover each required middleware exactly once. Covering it twice (e.g.
  `authenticate::<M>` plus `authenticate_scheme` for one of its schemes) is a
  "type annotations needed" error. To pick a scheme at run time, write one
  `ClientLayer<ByScheme<S>>` that sets whichever credential applies.
- Provider closures need `|cx: ClientCx|` when they read `cx`; their error
  type comes back through `ClientError::Layer` / `error.layer_error::<E>()`.