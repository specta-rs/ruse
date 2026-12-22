# ruse-tracing

Automatic [`tracing`](https://docs.rs/tracing) spans for [Ruse](https://crates.io/crates/ruse) requests.

`Tracing` is a server layer: add it with `Router::layer` and every request gets one span, including `404`s, `405`s and fallbacks. Handlers don't need `#[tracing::instrument]`.

## Installation

```toml
[dependencies]
ruse = "0.2"
ruse-tracing = "0.2"
tracing = "0.1"
tracing-subscriber = "0.3"
```

## Documentation

- [API documentation](https://docs.rs/ruse-tracing)
- [Repository](https://github.com/specta-rs/ruse)

## License

MIT
