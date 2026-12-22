# ruse-static-build

Build-script helper for embedding static assets with [`ruse-static`](https://crates.io/crates/ruse-static).

Declare each asset set with `bundle!` in `build.rs` and load it with `ruse_static::bundled!`. The assets are served from disk in debug builds and from bytes embedded in the binary in release builds.

## Installation

```toml
[dependencies]
ruse = "0.2"
ruse-static = "0.2"

[build-dependencies]
ruse-static-build = "0.2"
```

## Documentation

- [API documentation](https://docs.rs/ruse-static-build)
- [Repository](https://github.com/specta-rs/ruse)

## License

MIT
