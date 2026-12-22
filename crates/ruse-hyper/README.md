# ruse-hyper

[Hyper](https://hyper.rs) adapter for [Ruse](https://crates.io/crates/ruse).

Serves a `ruse::Router` over HTTP/1.1 with hyper 1 on the Tokio runtime. Request and response bodies stream in both directions, WebSocket endpoints upgrade through `tokio-tungstenite`, and graceful shutdown is built in.

## Installation

```toml
[dependencies]
ruse = "0.2"
ruse-hyper = "0.2"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

## Documentation

- [API documentation](https://docs.rs/ruse-hyper)
- [Repository](https://github.com/specta-rs/ruse)

## License

MIT
