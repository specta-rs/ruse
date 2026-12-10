# Vendored schemas

`openapi-3.1.json` is the official OpenAPI 3.1 JSON Schema, downloaded from
<https://spec.openapis.org/oas/3.1/schema/2022-10-07> (`$id`:
`https://spec.openapis.org/oas/3.1/schema/2022-10-07`). It is vendored so the
schema-validation tests run offline and cannot drift with the network.

Only `tests/schema_validation.rs` reads it.