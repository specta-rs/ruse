# ruse

A modern typesafe web framework.

An endpoint is a `const` whose type declares everything about it: the request parts it decodes, every response and error it can send, and the middleware it runs behind. From that one definition Ruse checks the handler at compile time, decodes and encodes requests and responses at run time, generates an OpenAPI 3.1 document and gives you a typed Rust client.

This crate is the platform-agnostic core. Serve a router with an adapter such as [`ruse-hyper`](https://crates.io/crates/ruse-hyper) or [`ruse-workers`](https://crates.io/crates/ruse-workers).

## Installation

```toml
[dependencies]
ruse = "0.2"
ruse-hyper = "0.2"
```

## Documentation

- [API documentation](https://docs.rs/ruse)
- [Repository](https://github.com/specta-rs/ruse)

## License

MIT
