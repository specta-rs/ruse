# ruse-client

A [reqwest](https://docs.rs/reqwest) transport for Ruse's typed client.

The client calls the same `Endpoint` consts the server serves, encoding typed arguments into a request and decoding the response into the endpoint's declared responses or errors. Nothing is generated, so a change to an endpoint's types is a compile error on both sides.

## Installation

```toml
[dependencies]
ruse = "0.2"
ruse-client = "0.2"
```

## Documentation

- [API documentation](https://docs.rs/ruse-client)
- [Repository](https://github.com/specta-rs/ruse)

## License

MIT
