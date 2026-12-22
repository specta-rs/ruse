# ruse-workers

[Cloudflare Workers](https://developers.cloudflare.com/workers/) adapter for [Ruse](https://crates.io/crates/ruse).

Bridges the Workers `fetch` handler of [`worker`](https://docs.rs/worker) to `ruse::Router::handle`. It does not build or spawn a runtime: the Workers runtime already drives each request.

## Installation

```toml
[dependencies]
ruse = "0.2"
ruse-workers = "0.2"
worker = { version = "0.9", features = ["http"] }
```

## Documentation

- [API documentation](https://docs.rs/ruse-workers)
- [Repository](https://github.com/specta-rs/ruse)

## License

MIT
