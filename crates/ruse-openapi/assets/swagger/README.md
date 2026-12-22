# Swagger UI assets

`swagger-ui-bundle.js.br` and `swagger-ui.css.br` are `swagger-ui-bundle.js`
and `swagger-ui.css` from
[`swagger-ui-dist`](https://www.npmjs.com/package/swagger-ui-dist), pinned to
the version in `../../src/swagger/generated.rs`, compressed with Brotli
(`brotli -q 11 -w 24`).

Update them with:

```sh
scripts/update-swagger.sh <version>
```

The script downloads both exact files from jsDelivr, compresses them here,
computes their SHA-384 subresource integrity hashes, and regenerates
`../../src/swagger/generated.rs`. It needs the `brotli` CLI. The decompressed
copies and the CDN files are byte-identical, so the SRI test checks both against
the same hashes.

ruse-openapi embeds the compressed files, sends them as-is to browsers that
accept `br`, and decompresses them in memory for other clients.

Swagger UI is Apache-2.0 licensed. The bundle's license banner points at
`swagger-ui-bundle.js.LICENSE.txt` in the npm package.
