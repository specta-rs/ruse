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

## Feature flags

- `brotli` (off by default): release builds compress each file with Brotli (quality 11) and embed the compressed bytes when that saves at least a tenth of the file. Already-compressed types such as images and fonts are embedded as they are, and compressed output is cached in `OUT_DIR` by content hash, so only changed files are compressed again. Adds the `brotli` and `sha2` build dependencies. It requires `ruse-static`'s `brotli` feature; enabling only this one fails to compile with a message saying so.

```toml
[dependencies]
ruse-static = { version = "0.2", features = ["brotli"] }

[build-dependencies]
ruse-static-build = { version = "0.2", features = ["brotli"] }
```

## Documentation

- [API documentation](https://docs.rs/ruse-static-build)
- [Repository](https://github.com/specta-rs/ruse)

## License

MIT
