# Ruse

A modern typesafe web framework.

## Documentation UI

`ruse-scalar` serves an interactive [Scalar](https://scalar.com) reference for
the generated `OpenAPI` document. Its bundle is compiled into the binary by
default, or loaded from jsDelivr with a pinned version and a SHA-384
subresource integrity hash:

```rust
let router = router
    .with(ruse_openapi::json_endpoint("/openapi.json", spec))
    .merge(ruse_scalar::docs("/docs", "/openapi.json"));
```

Enable the `cdn` feature on `ruse-scalar` to keep the bundle out of the
binary.
