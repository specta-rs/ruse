# TypeScript clients

Ruse does not ship a TypeScript generator. `ruse-openapi` turns the router into
an OpenAPI 3.1 document, and existing OpenAPI generators turn that document
into a typed client. Use one of them rather than maintaining a Ruse-specific
generator.

[Hey API](https://heyapi.dev) is a good default. It supports OpenAPI 3.1 and
generates the TypeScript types, a fetch client and a typed function for every
operation.

## Serve the document

Add `json_endpoint` after generating the document, so the document endpoint is
not part of the document itself:

```rust
use ruse_openapi::{Info, generate};

let spec = generate(&router, Info::new("My API", "0.1.0"))
    .expect("the router is valid");
let router = router.with(ruse_openapi::json_endpoint("/openapi.json", spec));
```

The endpoint is also excluded from the document when you generate from a
router that already contains it. The `scalar` and `swagger` modules serve the
API documentation UIs when their features are enabled.

If you prefer to generate from a file, write the document in a build script or
a test instead:

```rust
std::fs::write(
    "openapi.json",
    serde_json::to_vec_pretty(&spec).expect("the document is serializable"),
)
.expect("write openapi.json");
```

## Generate the client

```sh
npm install --save-dev --save-exact @hey-api/openapi-ts
npx @hey-api/openapi-ts -i http://localhost:3000/openapi.json -o src/client
```

Use `-i openapi.json` instead when you wrote the document to a file. Rerun the
command whenever an endpoint or its types change, or add it to your build:

```json
{
  "scripts": {
    "generate:api": "openapi-ts -i openapi.json -o src/client"
  }
}
```

Treat `src/client` as generated output. Do not edit it by hand.

## Use the client

The generated functions are named after each endpoint's operation ID. A
non-top-level group prefixes its operation IDs with the group ID, so an
endpoint named `get` in the `users` group becomes `usersGet`.

```ts
import { client } from "./client/client.gen";
import { getUser, listUsers } from "./client/sdk.gen";

client.setConfig({ baseUrl: "http://localhost:3000" });

const { data: users, error: listError } = await listUsers();
const { data: user, error: userError } = await getUser({ path: { id: 7 } });
```

The request body, query, path and typed headers are all checked against the
document, and `error` is typed from the endpoint's declared error responses.

Any OpenAPI 3.1 generator works against the same document. Orval and Kubb are
other maintained options if you want a different client style.

## Numbers

OpenAPI represents Rust's 64-bit integers as JSON numbers, while TypeScript's
`number` cannot represent every `i64` or `u64` exactly. If your API sends
values above `2^53 - 1`, use a narrower integer type or send the value as a
string.
