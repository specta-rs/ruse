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
npm install
cf dev
```

`cloudflare.config.ts` names the Worker and sets its compatibility date.
`wrangler.config.ts` holds the build command, which installs
`worker-build@0.9` if needed and builds the Worker for
`wasm32-unknown-unknown`. `wrangler.jsonc` carries the same settings for
`wrangler dev` and `wrangler deploy`.

## Encodings, streams and WebSockets

`src/encodings.rs` adds the endpoints from `examples/encodings`, served by the
Workers runtime:

```sh
# A form in, a form back (negotiated by Accept)
curl -X POST localhost:8787/signup -H 'accept: application/x-www-form-urlencoded' \
  --data 'email=f%40x.io&interests=a&interests=b'
# Buffered and streamed multipart uploads
curl -F username=ferris -F image=@photo.png localhost:8787/avatar
curl -F username=ferris -F image=@video.mp4 localhost:8787/videos
# A streamed upload and a streamed download with a Content-Length
curl --data-binary @large.bin localhost:8787/count
curl -o download.zip localhost:8787/download
# Server-sent events with keep-alive comments and a final failure event
curl -N localhost:8787/ticks
```

`/chat` is a WebSocket that speaks `chat.v2` or `chat.v1` and echoes
`{"type":"say","text":".."}` messages in upper case. Keep-alive timers use
the Workers `Delay`, and the upgrade is answered with a `WebSocketPair`.
## Deploy

```sh
cf deploy
```

The Worker is served at
`https://ruse-example-workers.<account>.workers.dev`. `cf` builds through the
Wrangler bundler, so the same `worker-build` command produces
`build/index.js`. `wrangler deploy` works too after `wrangler login`.

## Tokio event loop

`experimental_tokio` is inert on the standard `wasm32-unknown-unknown`
target. The hosted single-threaded Tokio event loop currently requires the
Emscripten preview: build with `worker-build --emscripten` and use the Tokio
and wasm-bindgen patchset from the workers-rs `examples/emscripten-tokio`
example.
