# ruse-restart

Zero-downtime restarts for [Ruse](https://crates.io/crates/ruse) apps served by [`ruse-hyper`](https://crates.io/crates/ruse-hyper).

No supervisor process or systemd integration is required. When a new build starts it receives a duplicate of the listening socket from the running process, starts serving from it, and the old process drains and exits. Works on Linux, macOS and Windows.

```rust
ruse_hyper::serve(ruse_restart::handoff("0.0.0.0:3000"), router)
    .await
    .unwrap();
```

## Installation

```toml
[dependencies]
ruse = "0.2"
ruse-hyper = "0.2"
ruse-restart = "0.2"
```

## Documentation

- [API documentation](https://docs.rs/ruse-restart)
- [Repository](https://github.com/specta-rs/ruse)

## License

MIT
