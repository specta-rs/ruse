# ruse-static

Static asset serving for [Ruse](https://crates.io/crates/ruse).

Serves a built frontend (a single-page app, a documentation site, a folder of images) as the fallback of a `ruse::Router`, from disk or from bytes embedded in the binary. It handles `index.html` resolution, content types, strong `ETag`s with `304 Not Modified`, cache headers, single-page app fallbacks and path traversal protection.

## Installation

```toml
[dependencies]
ruse = "0.2"
ruse-static = "0.2"
```

## Documentation

- [API documentation](https://docs.rs/ruse-static)
- [Repository](https://github.com/specta-rs/ruse)

## License

MIT
