# Ruse on Cloudflare Workers

This example serves the same API shape as `examples/basic` through a
Cloudflare Worker using [`worker`](https://crates.io/crates/worker)
(workers-rs).

- `/openapi.json` serves the generated document with its ETag cache support.
- `/docs` serves Scalar from jsDelivr using the `scalar-cdn` feature, so the
  browser bundle is not compiled into the worker.
- The `worker` dependency enables `experimental_tokio`, workers-rs's
  single-threaded Tokio executor. The standard `wasm32-unknown-unknown` target
  uses the Workers event loop; see below for the hosted Tokio event loop.

## Run locally

```sh
rustup target add wasm32-unknown-unknown
cargo install worker-build
npx wrangler dev
```

Wrangler runs the build command in `wrangler.toml`, which installs
`worker-build@0.9` if needed and builds the Worker for
`wasm32-unknown-unknown`.

## Deploy

```sh
npx wrangler deploy
```

## Tokio event loop

`experimental_tokio` is inert on the standard `wasm32-unknown-unknown`
target. The hosted single-threaded Tokio event loop currently requires the
Emscripten preview: build with `worker-build --emscripten` and use the Tokio
and wasm-bindgen patchset from the workers-rs `examples/emscripten-tokio`
example.
