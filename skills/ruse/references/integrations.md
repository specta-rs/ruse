# Servers, Workers, OpenAPI, clients, tracing and static files

## Tokio + hyper (`ruse-hyper`)

```rust
ruse_hyper::serve("0.0.0.0:3000", router).await?;          // &str, SocketAddr, (IpAddr, u16)
ruse_hyper::serve(tokio::net::TcpListener::bind(addr).await?, router).await?; // or a listener
```

`serve` validates the router and binds the listener first (returning only
`ServeError::Validation` or `ServeError::Io` on startup failure), then serves
HTTP/1.1 with streaming bodies and WebSocket upgrades until the future is
dropped; accept errors after binding are retried. Dropping the plain `serve`
`serve` returns a `#[must_use]` builder/future: configure it with builder
methods such as `.graceful_shutdown(shutdown_future)`, `.upgrades(...)`,
`.connection_timeout(...)`, or `.drain_options(DrainOptions::new()...)` and
await it to start. Without a graceful shutdown signal, dropping the future only
closes the listener, while accepted connections keep running. Build the router
however you like, including `async` setup, before calling it. Docs:
<https://docs.rs/ruse-hyper>, <https://hyper.rs>.

For zero-downtime restarts between builds, use the optional `ruse-restart`
crate: no supervisor process or systemd integration is needed. In the app, pass
`ruse_restart::handoff("0.0.0.0:3000")` as the listener to
`ruse_hyper::serve(...)`; server options stay on the `ruse_hyper::Serve`
builder. The active process owns the public listener directly and passes a
duplicate to a new build when it starts (Unix `SCM_RIGHTS`, Windows
`WSADuplicateSocket`). The new process only takes over after reporting ready;
the old process stays available during a handoff delay (default 2s) so a
new-build crash falls back to it, then drains and exits according to the
`ruse_hyper` drain options. Configure restart options on the handoff source
(`.state_dir(...)`, `.handoff_delay(...)`) and configure draining on the
server builder (`.upgrades(...)`, `.connection_timeout(...)`, etc.).
This is cross-platform and direct (not proxied), so streaming/SSE/WebSockets
work as usual. See
<https://github.com/specta-rs/ruse/blob/main/docs/zero-downtime.md> (SQLite can
overlap old/new processes with WAL mode and a busy timeout; database locks are
not handled by `ruse-restart`).

## Cloudflare Workers (`ruse-workers`)

```toml
[lib]
crate-type = ["cdylib"]

[dependencies]
ruse = "0.2"
ruse-workers = "0.2"
ruse-openapi = { version = "0.2", features = ["scalar-cdn"] } # keep the bundle out of the wasm
worker = { version = "0.9", features = ["http"] }
```

```rust
use std::sync::OnceLock;

static APP: OnceLock<ruse_workers::App> = OnceLock::new();

#[worker::event(fetch)]
async fn fetch(
    request: worker::HttpRequest,
    env: worker::Env,
    ctx: worker::Context,
) -> worker::Result<ruse_workers::HttpResponse> {
    APP.get_or_init(|| {
        // Runs once per isolate; may read `env` bindings (the future may be !Send).
        ruse_workers::App::lazy(|env| async move {
            let greeting = env.var("GREETING").map_or("Hello".to_owned(), |v| v.to_string());
            router(greeting)
        })
    })
    .handle(request, &env, &ctx)
    .await
}
```

Use `App::new(router)?` (validates, returns `Result`) when nothing needs `Env`. Build with
`worker-build` and run with `wrangler dev`; see
<https://github.com/specta-rs/ruse/tree/main/examples/workers>,
<https://docs.rs/worker> and
<https://developers.cloudflare.com/workers/languages/rust/>.
Timers inside handlers must be Workers-compatible (`worker::Delay`), not
`tokio::time`. wasm32 builds use `panic = "abort"`, so the router's panic
catch and `CatchPanic` do nothing there: a panic still fails the request
(and the isolate) the way `workers-rs` handles it.

## OpenAPI (`ruse-openapi`)

```rust
use ruse_openapi::{Info, OpenAPI, generate, json_endpoint};

let spec = generate(&router, Info::new("My API", "1.0.0"))?;    // validates too
let router = router
    .with(json_endpoint("/openapi.json", spec))                   // add AFTER generate
    .merge(ruse_openapi::scalar::docs("/docs", "/openapi.json"))  // feature scalar-bundled | scalar-cdn
    .merge(ruse_openapi::swagger::docs("/swagger", "/openapi.json")); // swagger-bundled | swagger-cdn
```

Annotations (`OpenAPI::Summary`, `Description`, `Tags`, `Deprecated`,
`Exclude`, `ExternalDocs`, `License`, `Servers`, `Override`, `Transform`,
`AdditionalSchemas`) go on endpoints, `Response::new()`/`Payload::new()`
declarations, `Group::annotate` (the tag) / `Group::annotate_endpoints`, and
`Router::annotate` (the document). Each has a table of valid levels on
<https://docs.rs/ruse-openapi>. TypeScript clients: generate from the document
with an OpenAPI generator such as Hey API
(<https://github.com/specta-rs/ruse/blob/main/docs/typescript.md>).

## Rust HTTP client (`ruse-client`)

```rust
let client = ruse_client::client("https://api.example.com")
    .routes(ruse_client::Routes::of(&router())); // applies group/nest prefixes
let user = GET_USER.call(&client, Args::new(UserPath { id: 1 }, (), (), ruse::NoPayload)).await?;
```

Uses `reqwest`; `ruse_client::client_with(reqwest_client, base_url)` takes your
own. Same API as `ruse::test::client`. On native targets, the default client
doesn't follow redirects, so declared redirect responses reach the client. A
supplied client keeps its own redirect policy: set
`reqwest::redirect::Policy::none()` to receive declared redirect responses
(native targets). On browser wasm32, `fetch` follows redirects and exposes no
redirect policy for either kind of client.

## Tracing (`ruse-tracing`)

```rust
tracing_subscriber::fmt().init();
let router = router.layer(ruse_tracing::Tracing::new());
```

One span per request (including 404s), with the endpoint's operation id and
route; see <https://docs.rs/ruse-tracing> for the exact fields and options
(`.level(..)`, `.headers(..)`). A caught panic sets `panic.message` on the
span and emits an `ERROR` event, `request panicked`.

## Static files (`ruse-static`, `ruse-static-build`)

Serve a directory at run time: `StaticAssets::disk("public").attach(router)`.
Embed a build output: in `build.rs`, `ruse_static_build::bundle!(web, "web/dist")`;
in code, `ruse_static::bundled!(web).spa_index("index.html").attach(router)`.
`attach` installs the site as the router's root fallback, so endpoints always
win and a router can have only one attached site (use `into_router()` +
`Router::nest` for several). Assets get `ETag`s and answer conditional
`GET`/`HEAD` with `304`. Use `.exclude_prefix("/api")` so unknown API paths
404 instead of getting the SPA index.
`StaticAssets` implements `ruse::test::TestService`, so
`TestRequest::get(&site, "/app.js")` tests a site without a router.

To keep embedded assets small, enable the `brotli` feature on **both**
crates (`ruse-static = { features = ["brotli"] }` and
`ruse-static-build = { features = ["brotli"] }` under build-dependencies).
Release builds then embed files Brotli-compressed; `br` clients get them
as-is and others get an in-memory decompressed copy. Enabling only the
build crate's feature is a compile error that names the missing feature.
`ruse-openapi`'s `*-bundled` features already enable `ruse-static/brotli`.