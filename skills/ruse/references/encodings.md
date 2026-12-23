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
| `Multipart<T>` | `T`; `File` fields hold uploads, `Vec<File>` for many | — |
| `MultipartStream<T>` | stream: `while let Ok(Some(mut part)) = parts.next_part().await { part.chunk().await }`; `T` only documents the form | — |
| `Body` | stream: `body.chunk().await`, `body.collect().await` | `Body::from(..)`, `Body::from_stream(stream).with_length(n)` |
| `Raw<Json<T>>` | undecoded `Body` (verify signatures first) | — |
| `Sse<T, E>` | — | `Sse::new(stream)` of `T`, `Event<T>` or `Result<T, E>`; `.keep_alive(dur)`; an `Err` sends a final `ruse/failure` event |
| `WebSocket<In, Out>` with `response::SwitchingProtocols<..>` on `GET` | — | `Ws::on_upgrade(\|socket\| async { socket.recv().await / socket.send(v).await })`, `.protocols(&[..])`, `socket.split()` |

Name the socket type with an alias (`type Chat = WebSocket<ClientMsg,
ServerMsg>;`) so `Chat::on_upgrade` knows its message types.

Limits: `.payload(Payload::new().max_size(8 << 20).max_file_size(4 << 20).max_parts(8))`.
Default max size is `ruse::DEFAULT_MAX_SIZE`. Failures: `400` decode error (or the `on_decode_error` replacement), `413`
too large, `415` wrong `Content-Type`. An `Accept` that matches no codec gets
the first listed codec.

Response metadata via `.responses(Response::new().content_type("text/csv").header("content-disposition", "attachment"))`.
Cookies: `req.cookie("name")`; `Responses::new(v).set_cookie(Cookie::new("k", "v").path("/").same_site(SameSite::Lax))` (needs `ResponseExt` in scope).