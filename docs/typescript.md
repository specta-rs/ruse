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

## Authentication

The Rust client knows each endpoint's security middleware and refuses to
compile a call without a credential. A generated TypeScript client only knows
what the OpenAPI document tells it, so this section explains what Ruse writes
into the document, then how Hey API reads it.

### What the document says

Every scheme in a middleware's `Security` tuple becomes an entry in
`components.securitySchemes`, keyed by the scheme's `Name::NAME`. A generator
decides how to send a credential from that entry's `type`, `scheme`, `in` and
`name`:

| Ruse scheme | `securitySchemes` entry | The client sends |
|---|---|---|
| `Bearer<N>` | `{"type": "http", "scheme": "bearer"}` | `Authorization: Bearer <token>` |
| `Basic<N>` | `{"type": "http", "scheme": "basic"}` | `Authorization: Basic <base64(user:password)>` |
| `ApiKey<N>`, `ApiKeyIn::Header` | `{"type": "apiKey", "in": "header", "name": KEY}` | the `KEY` header |
| `ApiKey<N>`, `ApiKeyIn::Query` | `{"type": "apiKey", "in": "query", "name": KEY}` | the `KEY` query parameter |
| `ApiKey<N>`, `ApiKeyIn::Cookie` | `{"type": "apiKey", "in": "cookie", "name": KEY}` | the `KEY` cookie |
| `OAuth2<N>` | `{"type": "oauth2", "flows": …}` | `Authorization: Bearer <access token>` |
| `OpenIdConnect<N>` | `{"type": "openIdConnect", "openIdConnectUrl": …}` | `Authorization: Bearer <ID or access token>` |

Each operation's `security` lists what that endpoint accepts, built from
`ErasedEndpoint::security()`. Any one scheme satisfies a middleware, and every
middleware in the endpoint's stack must be satisfied. OpenAPI writes "any of"
as the list and "all of" as the keys of one object, so an endpoint behind
`UserAuth` (bearer `session` or API key `apiKey`) and `AdminAuth` (basic
`admin`) gets:

```json
"security": [
  { "session": [], "admin": [] },
  { "apiKey": [], "admin": [] }
]
```

An endpoint without security middleware has no `security` field.

Any generator that implements OpenAPI security works from this. Pick scheme
names that describe the credential (`session`, `serviceKey`), because they are
what a caller sees.

### Hey API

The Hey API SDK attaches credentials for you. Set `auth` on the client. It
can be a token, or a function that receives the scheme being applied and
returns the token, possibly asynchronously:

```ts
import { client } from "./client/client.gen";

client.setConfig({
  baseUrl: "https://api.example.com",
  auth: (auth) => {
    if (auth.type === "http" && auth.scheme === "bearer") return getSessionToken();
    if (auth.type === "http" && auth.scheme === "basic") return `${user}:${password}`;
    if (auth.type === "apiKey" && auth.name === "x-api-key") return serviceKey;
    return undefined;
  },
});
```

For each operation, Hey API calls `auth` once for every scheme named anywhere
in the operation's `security` list and sends every value it gets back. It
does not choose between the alternatives, so return a value only for the
schemes this client should use, and `undefined` for the rest. Then:

- **Bearer**, `oauth2` and `openIdConnect`: return the bare token. Hey API
  adds the `Bearer ` prefix.
- **Basic**: return `user:password`. Hey API base64-encodes it with `btoa`,
  which throws on characters outside Latin-1.
- **API key**: return the key. Hey API puts it in the header, query parameter
  or cookie the scheme names.

The argument carries the entry's `type`, `scheme`, `in` and `name`, not its
name in `securitySchemes`. When two schemes would look identical, such as two
bearer schemes, Hey API also sets `auth.key` to the scheme's name so you can
tell them apart. If a request already has the header, query parameter or
cookie, Hey API leaves it alone, so a value passed to a single call wins.

On the server, a security middleware that accepts several schemes tries every
credential the request carries, in the order the middleware declares them,
and lets the request through on the first one that authenticates. So an
expired session cookie sent alongside a valid API key still gets in. When
every credential fails, the server answers with the last failure. Sending
extra credentials is therefore harmless, but each one costs a check on the
server, so send only what the client means to use.
#### Cookie sessions in the browser

Browsers don't let `fetch` set the `Cookie` header, so returning a value for
an `in: "cookie"` scheme does nothing there. Let the browser send the cookie
it already holds, and return `undefined` for that scheme:

```ts
client.setConfig({
  baseUrl: "https://api.example.com",
  credentials: "include",
});
```

`credentials` is the standard `fetch` option. `"include"` sends cookies on
cross-origin requests too, which also requires the server to answer with
`Access-Control-Allow-Credentials: true` and an explicit origin. Use
`"same-origin"` (the `fetch` default) when the API shares the page's origin.

#### Custom schemes

A scheme Hey API doesn't model, such as a DPoP proof signed over each
request's method and URL, belongs in a request interceptor. The interceptor
receives the `Request` and the resolved options, whose `security` holds the
operation's schemes, so it can skip public endpoints:

```ts
client.interceptors.request.use(async (request, options) => {
  if (!options.security?.length) return request;
  const proof = await createDpopProof(request.method, request.url);
  request.headers.set("Authorization", `DPoP ${accessToken}`);
  request.headers.set("DPoP", proof);
  return request;
});
```

On the server, declare such a scheme by implementing `security::Scheme`; see
[Custom schemes](../skills/ruse/references/middleware.md#custom-schemes) in
the middleware reference. A scheme built on `SchemeKind::Http` appears in
`securitySchemes` as `{"type": "http", "scheme": "DPoP"}`, so the interceptor
can find the operations that use it in `options.security`.
Interceptors run after `auth` has been applied, so an interceptor can also
replace what `auth` set. Hey API documents both in its
[Fetch client guide](https://heyapi.dev/docs/openapi/typescript/clients/fetch#auth).

The TypeScript client doesn't refuse to compile a call without credentials
the way the Rust client does. A missing credential shows up at runtime as the
security middleware's declared error, such as a typed `401` in `error`.
## Numbers

OpenAPI represents Rust's 64-bit integers as JSON numbers, while TypeScript's
`number` cannot represent every `i64` or `u64` exactly. If your API sends
values above `2^53 - 1`, use a narrower integer type or send the value as a
string.
