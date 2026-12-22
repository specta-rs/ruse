# Scalar browser bundle

`standalone.js.br` is `dist/browser/standalone.js` from
[`@scalar/api-reference`](https://www.npmjs.com/package/@scalar/api-reference),
pinned to the version in `../../src/scalar/generated.rs`, compressed with
Brotli (`brotli -q 11 -w 24`).

Update it with:

```sh
scripts/update-scalar.sh <version>
```

The script downloads the exact file from jsDelivr, compresses it here, computes
its SHA-384 subresource integrity hash, and regenerates
`../../src/scalar/generated.rs`. It needs the `brotli` CLI. The decompressed
copy and the CDN file are byte-identical, so the SRI test checks both against
the same hash.

ruse-openapi embeds the compressed file, sends it as-is to browsers that accept
`br`, and decompresses it in memory for other clients.

Scalar is MIT licensed.
