# Swagger UI assets

`swagger-ui-bundle.js` and `swagger-ui.css` come from
[`swagger-ui-dist`](https://www.npmjs.com/package/swagger-ui-dist), pinned to
the version in `../../src/swagger/generated.rs`.

Update them with:

```sh
scripts/update-swagger.sh <version>
```

The script downloads both exact files from jsDelivr, copies them here, computes
their SHA-384 subresource integrity hashes, and regenerates
`../../src/swagger/generated.rs`. The bundled copies and the CDN files are
byte-identical, so the SRI test checks both against the same hashes.

Swagger UI is Apache-2.0 licensed. The bundle's license banner points at
`swagger-ui-bundle.js.LICENSE.txt` in the npm package.
