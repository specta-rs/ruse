# ruse-static

Static asset serving for [Ruse](https://crates.io/crates/ruse).

Serves a built frontend (a single-page app, a documentation site, a folder of images) as the fallback of a `ruse::Router`, from disk or from bytes embedded in the binary. It handles `index.html` resolution, content types, strong `ETag`s with `304 Not Modified`, cache headers, single-page app fallbacks and path traversal protection.

## Installation

```toml
[dependencies]
ruse = "0.2"
ruse-static = "0.2"
```

## Feature flags

- `brotli` (off by default): serve embedded files that are stored Brotli-compressed, which keeps the binary small. Clients that accept `br` get the compressed bytes as they are; other clients get them decompressed in memory, once, on first request. Adds the `brotli-decompressor` dependency and enables `StaticAssets::embedded_with_brotli`, `BrotliFile` and the `precompressed` module. Pair it with `ruse-static-build`'s `brotli` feature so release bundles are compressed at build time.

```toml
[dependencies]
ruse-static = { version = "0.2", features = ["brotli"] }
```

## Documentation

- [API documentation](https://docs.rs/ruse-static)
- [Repository](https://github.com/specta-rs/ruse)

## License

MIT
