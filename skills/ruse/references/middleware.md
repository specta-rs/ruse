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

Read a required value inside a layer with `next.get::<T>()`. Security
middleware implements `ruse::security::SecurityLayer::authenticate(&self,
credential: CredentialOf<Mw>, request, next)` instead; the credential is
already decoded (`Redacted<String>` for bearer/API key, `Credentials` for
basic). A missing credential arrives empty — reject it.

Schemes: `Bearer<N>`, `Basic<N>`, `ApiKey<N>` (with `ApiKeyName`: header,
query or cookie), `OAuth2<N>` (`OAuth2Name` with `OAuthFlows`),
`OpenIdConnect<N>`. `N: security::Name` gives the OpenAPI scheme name and
description.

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

```rust
let client = ruse::test::client(router)
    .authenticate::<SessionAuth>(ruse::security::Redacted::new(token));
```