# Ruse

A modern typesafe web framework.

## Documentation UI

`ruse-openapi`'s `scalar` module serves an interactive
[Scalar](https://scalar.com) reference for the generated `OpenAPI`
document. Enable `scalar-bundled` to compile the bundle into the binary, or
`scalar-cdn` to load it from jsDelivr with a pinned version and a SHA-384
subresource integrity hash:

```rust
let router = router
    .with(ruse_openapi::json_endpoint("/openapi.json", spec))
    .merge(ruse_openapi::scalar::docs("/docs", "/openapi.json"));
```

`scalar-cdn` keeps the bundle out of the binary. If both features are enabled,
`scalar-cdn` takes precedence. Bundled assets are served with an immutable
cache header and a versioned URL, and `json_endpoint` answers matching
`If-None-Match` requests with `304 Not Modified`.

Scalar's developer tools are disabled by default
(`showDeveloperTools: "never"`). Use `Docs::configuration` to merge a custom
Scalar configuration object into the page.

## Cloudflare Workers

`ruse-workers` validates the router and bridges the Workers `fetch` handler to
`Router::handle`. See [`examples/workers`](./examples/workers) for a deployable
worker that serves Scalar from the CDN.
