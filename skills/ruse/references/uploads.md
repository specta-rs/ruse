# Uploads

API docs: `ruse::multipart` (the full guide), `Payload`, `File`. Canonical
example: the "Uploads" section of
<https://github.com/specta-rs/ruse/blob/main/examples/encodings/src/main.rs>.

## Pick a shape

| Need | Declare | Handler reads |
|---|---|---|
| Form with files that fits in memory | `Multipart<T>`, `T: Deserialize + Type` (+ `Serialize` for the client) | `T`; `File`, `Option<File>`, `Vec<File>` fields |
| Large files through the server | `MultipartStream<T>` (`T` only documents the form) | `Parts`: `while let Some(mut part) = parts.next_part().await? { part.chunk().await? }` |
| One file as the whole body | `Body` | stream: `body.chunk().await` |
| Files too large for the server | presigned URLs (see below) | JSON only |

```rust
#[derive(Deserialize, Serialize, Type)]
struct Upload {
    title: String,
    avatar: File,
    attachments: Vec<File>, // no parts = empty list
}

const UPLOAD: Endpoint<Input<(), (), (), Multipart<Upload>>, response::Created> =
    Endpoint::post("upload", "/uploads").payload(
        Payload::new()
            .max_size(20 << 20)       // whole body; buffered default is DEFAULT_MAX_SIZE (2 MiB)
            .max_parts(10)
            .max_field_size(4 << 10)  // each text field
            .max_file_size(8 << 20)   // each file
            .file_content_types(&[("avatar", &["image/png", "image/jpeg"])]),
    );
```

## Status codes

- `415`: the request isn't `multipart/form-data`, or a file's content type
  isn't allowed for its field. Allowed entries are `type/subtype`,
  `type/*` or `*/*`; matching ignores case and parameters; only `*/*`
  accepts a file without a `Content-Type`; unlisted fields accept anything.
- `413`: any limit exceeded.
- `400` + `DecodeError`: missing boundary, malformed form, or `T` doesn't
  decode (missing field, text where a `File` is expected or the reverse, two
  files for one `File`).
- `MultipartStream`: only the request's `Content-Type` and boundary are
  checked before the handler runs. Limits and disallowed types come back as `MultipartError::TooLarge`
  / `MultipartError::UnsupportedMediaType { field, content_type }` from
  `next_part()`/`chunk()`.

`file_content_types` is checked by `Router::validate`
(`ValidationErrorKind::FileContentTypes`): the payload must be multipart, each
field must exist on `T`, and each entry must be a media range. OpenAPI
documents it as `encoding: { avatar: { contentType: "image/png, image/jpeg" } }`.

## Never trust the client's metadata

- `File::file_name()` / `Part::file_name()` are attacker-controlled (`..`,
  `/`, control characters). Store under a generated name (UUID, content
  hash); keep the original only as data.
- `content_type()` and `file_content_types` reflect what the client claimed.
  Sniff the bytes before trusting them (e.g. before serving an upload back).

## Sending from the client

`Endpoint::call` sends `Multipart<T>` when `T: Serialize`, through
`ruse::test::client` and `ruse-client`:

```rust
let upload = Upload {
    title: "Holiday".into(),
    avatar: File::new("me.png", "image/png", png_bytes),
    attachments: vec![File::new("notes.txt", "text/plain", "sunny")],
};
UPLOAD.call(&client, Args::new((), (), (), upload)).await?;
```

Each field becomes one part per value: `File` → file part, scalar → text
part, `Vec` → repeated parts, `None` → nothing. Nested structs or maps are an
encode error. Serializing a `File` with anything else (e.g. `serde_json`) is
an error. `MultipartStream` and `OneOf` payloads can't be sent by the client
(compile error); declare a `Multipart<T>` endpoint of the same shape, or build
the request yourself and use the `Transport`.

## Presigned uploads straight to storage

For large files, keep the bytes off the API server:

1. `POST /uploads` (JSON): the client sends each file's size and SHA-256.
   The server authorises, skips files it already has, and returns either a
   presigned `PUT` URL (+ required headers) or, above the store's single-PUT
   limit, a multipart upload: part size, part count and a **signed** upload
   id.
2. `POST /uploads/:upload_id/parts/:n` (JSON) presigns one part's URL on
   demand. The client `PUT`s bytes directly to the store.
3. `POST /uploads/:upload_id/complete` with the parts' `ETag`s finishes it
   and records the file; `DELETE /uploads/:upload_id` aborts.

Sign or store the upload id server-side so clients can't complete uploads
they didn't start, and bind presigned URLs to the expected size/checksum.
When storage can't presign (local disk in development), return the URL of a
raw `Body` endpoint instead, so the client has one code path.

## Raw body uploads

```rust
const PUT_BLOB: Endpoint<Input<BlobPath, (), (), Body>, response::NoContent> =
    Endpoint::put("putBlob", "/blobs/:sha256")
        .payload(Payload::new().max_size(1 << 30).content_type("application/octet-stream"));
```

No size limit unless `max_size` is set; `content_type` restricts the
request's `Content-Type` (`415` otherwise). Put metadata in the path, query
or headers, and verify the hash after reading the stream.
