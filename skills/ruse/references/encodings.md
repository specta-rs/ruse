# Encodings, uploads, streams, SSE and WebSockets

Canonical example:
<https://github.com/specta-rs/ruse/blob/main/examples/encodings/src/main.rs>.
The wrapper chooses the wire format **in the endpoint type only**; handlers
read and return plain values.

| Endpoint declares | Request: `req.payload` | Response: `Responses::new(..)` takes |
|---|---|---|
| `Json<T>` (requests must wrap; plain `T` is JSON in responses only) | `T` (`application/json`) | `T` |
| `Form<T>` | `T` (urlencoded) | `T` |
| `Text` / `Text<&'static str>` | `String` | `String` / `&'static str` |
| `Bytes` | `bytes::Bytes` | bytes |
| `Xml<T>` (feature `xml`) | `T` | `T` |
| `Yaml<T>` (feature `yaml`, `application/yaml`; also accepts `application/x-yaml`, `text/yaml`, `+yaml`) | `T` | `T` |
| `Accepts<T, (codec::Form, codec::Json)>` | `T`, by `Content-Type` (first listed is default) | `T`, by `Accept` |
| `OneOf<(Json<A>, Text)>` | `one_of::Two::A(a)` / `Two::B(text)` | — |
| `Representations<(Json<A>, Yaml<B>)>` (2–5 entries, one codec each) | — | `one_of::Two::A(a)` / `Two::B(b)`; the variant picks the codec |
| `Multipart<T>` | `T`; `File` fields hold uploads, `Vec<File>` for many; the client sends it when `T: Serialize` (`File::new(name, type, bytes)`) | — |
| `MultipartStream<T>` | stream: `while let Ok(Some(mut part)) = parts.next_part().await { part.chunk().await }`; `T` only documents the form | — |
| `Body` | stream: `body.chunk().await`, `body.collect().await` | `Body::from(..)`, `Body::from_stream(stream).with_length(n)` |
| `Raw<Json<T>>` | undecoded `Body` (verify signatures first) | — |
| `Sse<T, E>` | — | `Sse::new(stream)` of `T`, `Event<T>` or `Result<T, E>`; `.keep_alive(dur)`; an `Err` sends a final `ruse/failure` event |
| `WebSocket<In, Out>` with `response::SwitchingProtocols<..>` on `GET` | — | `Ws::on_upgrade(\|socket\| async { socket.recv().await / socket.send(v).await })`, `.protocols(&[..])`, `socket.split()` |

Name the socket type with an alias (`type Chat = WebSocket<ClientMsg,
ServerMsg>;`) so `Chat::on_upgrade` knows its message types.

Limits: `.payload(Payload::new().max_size(8 << 20).max_file_size(4 << 20).max_parts(8))`.
Allowed file types: `.file_content_types(&[("avatar", &["image/png", "image/*"])])` (`415`). Uploads in depth: `references/uploads.md`.
Default max size is `ruse::DEFAULT_MAX_SIZE`. Failures: `400` decode error (or the `on_decode_error` replacement), `413`
too large, `415` wrong `Content-Type`. An `Accept` that matches no codec gets
the first listed codec.

## One resource, several representations

`Accept` picks the representation; there is no `?format=` selector.

- Same type in every format: `response::Ok<Accepts<T, (codec::Json, codec::Yaml)>>`.
  Ruse encodes `T` with the preferred codec and sets `Vary: Accept`.
- A different type per format (a full JSON value and a pruned YAML projection,
  a CSV with other columns): `response::Ok<Representations<(Json<Full>, Yaml<Pruned>)>>`.
  The handler asks which one `Accept` selected and hands over that variant:

  ```rust
  type ConfigBody = Representations<(Json<Config>, Yaml<EditableConfig>)>;
  const CONFIG: Endpoint<Input<Path>, response::Ok<ConfigBody>> = Endpoint::get("getConfig", "/config/:id");
  CONFIG.handle(|req| async move {
      let config = load(req.path.id);
      if req.negotiated::<ConfigBody>().is::<codec::Yaml, _>() {
          Ok(Responses::new(Two::B(EditableConfig::from(config))))
      } else {
          Ok(Responses::new(Two::A(config)))
      }
  })
  ```

  `req.negotiated::<C>()` (`C` = the `Representations` body or a codec tuple)
  uses the same rules as `Accepts`: most specific matching range sets the
  `q`, highest `q` wins, ties go to the earlier entry, no match → the first.
  Never `406`. The server may hand over another variant; the `Content-Type`
  says which. The status is shared; errors aren't negotiated.
- Alternatively keep one type and project inside a codec of your own
  (`impl Encoder<Config> for EditableYaml`, used as `Accepts<Config, (codec::Json, EditableYaml)>`).
  Less code, but OpenAPI documents the YAML with the full schema.
- OpenAPI: one `content` entry per media type, each with its entry's schema.
- Validation: `AmbiguousRepresentation` when two media types of an `Accepts` or
  `Representations` response overlap (same type, or an earlier `application/json`
  before `application/problem+json`; list the specific one first).
  `AmbiguousPayload` applies the same rule to payloads. A
  `Response::content_type` override on `Representations` is `UnsupportedBody`.
- Client: the call sends `Accept` listing every declared media type when a
  response negotiates; `Args::default().accept::<codec::Yaml>()` asks for one
  (compile error if no success response declares it). Decoding follows
  `Content-Type` into the same `Two`/`Three`… enum;
  `reply.take_representation::<codec::Yaml, _>()` returns `Result<Pruned, Responses<_>>`
  (still a `Result`: the server may send another entry).

Response metadata via `.responses(Response::new().content_type("text/csv").header("content-disposition", "attachment"))`.
Cookies: `req.cookie("name")`; `Responses::new(v).set_cookie(Cookie::new("k", "v").path("/").same_site(SameSite::Lax))` (needs `ResponseExt` in scope).