# ruse-openapi

[OpenAPI 3.1](https://spec.openapis.org/oas/v3.1.0) documents generated from [Ruse](https://crates.io/crates/ruse) endpoints.

A Ruse endpoint's type already declares its path, query, headers, payload, responses, errors, middleware and security. `generate` turns exactly that metadata into an OpenAPI document, so the document cannot drift from what the router serves. Optional features serve interactive documentation with Scalar or Swagger UI.

## Installation

```toml
[dependencies]
ruse = "0.2"
ruse-openapi = "0.2"
```

## Documentation

- [API documentation](https://docs.rs/ruse-openapi)
- [Repository](https://github.com/specta-rs/ruse)

## License

MIT
