# Scalar browser bundle

`standalone.js` is `dist/browser/standalone.js` from
[`@scalar/api-reference`](https://www.npmjs.com/package/@scalar/api-reference),
pinned to the version in `../../src/scalar/generated.rs`.

Update it with:

```sh
scripts/update-scalar.sh <version>
```

The script downloads the exact file from jsDelivr, copies it here, computes its
SHA-384 subresource integrity hash, and regenerates
`../../src/scalar/generated.rs`. The
bundled copy and the CDN file are byte-identical, so the SRI test checks both
against the same hash.

Scalar is MIT licensed.
