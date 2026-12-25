//! Reading a streamed response, such as server-sent events, a chunk at a
//! time.

use std::fmt;

use bytes::{Bytes, BytesMut};
use futures_core::Stream;
use http::{Extensions, HeaderMap, Method, StatusCode};
use http_body::SizeHint;
use serde::de::DeserializeOwned;

use crate::{Body, BoxError, test::TestResponse};

/// A response whose body hasn't been read yet, from
/// [`TestRequest::send_streaming`](crate::test::TestRequest::send_streaming).
///
/// The status and headers are available straight away. Read the body with
/// [`next_chunk`](Self::next_chunk), parse it as server-sent events with
/// [`next_event`](Self::next_event) or [`sse_events`](Self::sse_events), or
/// buffer the rest with [`collect`](Self::collect).
///
/// # Examples
///
/// ```
/// use futures_util::stream;
/// use ruse::{Endpoint, Event, Input, Responses, Router, Sse, StatusCode, response, test::TestRequest};
///
/// const TICKS: Endpoint<Input, response::Ok<Sse<u32>>> = Endpoint::get("ticks", "/ticks");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = Router::new().with(TICKS.handle(|_req| async {
///     let events = stream::iter([Event::new(1).event("tick").id("a"), Event::new(2).event("tick").id("b")]);
///     Ok(Responses::new(Sse::new(events)))
/// }));
///
/// let mut stream = TestRequest::get(&router, "/ticks").send_streaming().await;
/// assert_eq!(stream.status, StatusCode::OK);
///
/// let first = stream.next_event().await.unwrap();
/// assert_eq!(first.event.as_deref(), Some("tick"));
/// assert_eq!(first.data, "1");
/// assert_eq!(first.id.as_deref(), Some("a"));
/// assert_eq!(stream.next_event().await.unwrap().data, "2");
/// assert!(stream.next_event().await.is_none());
/// # }
/// ```
pub struct TestStream {
    method: Method,
    path: String,
    /// The response status the router returned.
    pub status: StatusCode,
    /// The response headers the router returned.
    pub headers: HeaderMap,
    /// The response extensions the router returned, such as a WebSocket
    /// [`OnUpgrade`](crate::ws::OnUpgrade) or the
    /// [`Panicked`](crate::Panicked) marker.
    pub extensions: Extensions,
    body: Body,
    /// Bytes read from the body but not yet returned as a chunk or event.
    buffer: BytesMut,
    /// The event whose fields are being read.
    pending: PendingEvent,
    /// Whether the body has ended.
    done: bool,
}

impl TestStream {
    pub(super) fn new(
        method: Method,
        path: String,
        status: StatusCode,
        headers: HeaderMap,
        extensions: Extensions,
        body: Body,
    ) -> Self {
        Self {
            method,
            path,
            status,
            headers,
            extensions,
            body,
            buffer: BytesMut::new(),
            pending: PendingEvent::default(),
            done: false,
        }
    }

    /// The HTTP method of the request.
    pub fn method(&self) -> &Method {
        &self.method
    }

    /// The path and query of the request.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The first value of the header `name`, or `None` when it's absent or
    /// isn't printable ASCII.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }

    /// The response extension of type `T`, if the router inserted one.
    pub fn extension<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.extensions.get::<T>()
    }

    /// The size hint of the unread body, including bytes already read by
    /// [`next_event`](Self::next_event) but not yet returned.
    ///
    /// A buffered body has an exact hint; a streamed one usually doesn't.
    pub fn size_hint(&self) -> SizeHint {
        let hint = self.body.size_hint();
        let buffered = self.buffer.len() as u64;
        let mut total = SizeHint::new();
        total.set_lower(hint.lower().saturating_add(buffered));
        if let Some(upper) = hint.upper() {
            total.set_upper(upper.saturating_add(buffered));
        }
        total
    }

    /// Fails the test unless the response has `status`.
    ///
    /// The body isn't read, so the message only names the request and the
    /// statuses.
    #[allow(clippy::return_self_not_must_use)]
    #[track_caller]
    pub fn assert_status(self, status: StatusCode) -> Self {
        assert_eq!(
            self.status, status,
            "{} {} returned {}",
            self.method, self.path, self.status
        );
        self
    }

    /// The next chunk of the body, or `None` once it has ended.
    ///
    /// Chunks arrive as the handler produces them, so each `Sse` event or
    /// item of a `Body::from_stream` stream is usually one chunk. Bytes
    /// already read by [`next_event`](Self::next_event) but not yet parsed
    /// come back first.
    ///
    /// # Panics
    ///
    /// Panics when the body fails, naming the request and status.
    pub async fn next_chunk(&mut self) -> Option<Bytes> {
        if !self.buffer.is_empty() {
            return Some(self.buffer.split().freeze());
        }
        self.read().await
    }

    /// The next chunk of the body, or the error it failed with, or `None`
    /// once it has ended.
    ///
    /// Use it to check how a stream fails, such as a handler that panics
    /// after the head was sent. [`next_chunk`](Self::next_chunk) panics on
    /// the error instead.
    ///
    /// # Errors
    ///
    /// Returns the error the body failed with.
    pub async fn try_next_chunk(&mut self) -> Option<Result<Bytes, BoxError>> {
        if !self.buffer.is_empty() {
            return Some(Ok(self.buffer.split().freeze()));
        }
        self.try_read().await
    }

    /// Reads the next chunk from the body, marking the stream done at its end.
    async fn read(&mut self) -> Option<Bytes> {
        match self.try_read().await? {
            Ok(chunk) => Some(chunk),
            Err(error) => panic!(
                "{} {} returned {} but its body failed to read: {error}",
                self.method, self.path, self.status
            ),
        }
    }

    async fn try_read(&mut self) -> Option<Result<Bytes, BoxError>> {
        if self.done {
            return None;
        }
        let chunk = self.body.chunk().await;
        if chunk.is_none() {
            self.done = true;
        }
        chunk
    }

    /// The next server-sent event, or `None` once the body has ended.
    ///
    /// The body is parsed as `text/event-stream`: `event`, `data`, `id` and
    /// `retry` fields, several `data` lines joined with `\n`, and comment
    /// lines (`:`) skipped. A block without a `data` field isn't an event,
    /// as in a browser's `EventSource`, and neither is an unfinished block
    /// at the end of the body.
    ///
    /// # Panics
    ///
    /// Panics when the body fails, naming the request and status.
    pub async fn next_event(&mut self) -> Option<SseEvent> {
        loop {
            while let Some(line) = self.take_line() {
                if let Some(event) = self.pending.line(&line) {
                    return Some(event);
                }
            }
            let Some(chunk) = self.read().await else {
                // A last line without a terminator still counts; an event
                // isn't dispatched without the blank line after it.
                if !self.buffer.is_empty() {
                    let line = self.buffer.split().freeze();
                    let _ = self.pending.line(&line);
                }
                return None;
            };
            self.buffer.extend_from_slice(&chunk);
        }
    }

    /// Takes one complete line from the buffer, without its terminator.
    ///
    /// A trailing `\r` might be the first half of `\r\n`, so it waits for
    /// more data unless the body has ended.
    fn take_line(&mut self) -> Option<Bytes> {
        let end = self
            .buffer
            .iter()
            .position(|byte| matches!(byte, b'\n' | b'\r'))?;
        let terminator = if self.buffer[end] == b'\r' {
            match self.buffer.get(end + 1) {
                Some(b'\n') => 2,
                Some(_) => 1,
                None if self.done => 1,
                None => return None,
            }
        } else {
            1
        };
        let line = self.buffer.split_to(end).freeze();
        let _ = self.buffer.split_to(terminator);
        Some(line)
    }

    /// The rest of the body as a stream of server-sent events.
    ///
    /// The same parsing as [`next_event`](Self::next_event); use it with
    /// `StreamExt` combinators such as `take(3).collect::<Vec<_>>()`.
    pub fn sse_events(self) -> impl Stream<Item = SseEvent> + Send {
        futures_util::stream::unfold(self, |mut stream| async move {
            let event = stream.next_event().await?;
            Some((event, stream))
        })
    }

    /// Reads the rest of the body and returns a buffered [`TestResponse`].
    ///
    /// # Panics
    ///
    /// Panics when the body fails, naming the request and status.
    pub async fn collect(mut self) -> TestResponse {
        let rest = self.body.collect().await.unwrap_or_else(|error| {
            panic!(
                "{} {} returned {} but its body failed to read: {error}",
                self.method, self.path, self.status
            )
        });
        let body = if self.buffer.is_empty() {
            rest
        } else {
            self.buffer.extend_from_slice(&rest);
            self.buffer.freeze()
        };
        TestResponse {
            method: self.method,
            path: self.path,
            status: self.status,
            headers: self.headers,
            extensions: self.extensions,
            body,
        }
    }

    /// The unread body, for a test that drives it itself.
    ///
    /// Bytes already read by [`next_event`](Self::next_event) but not yet
    /// parsed are lost; call [`next_chunk`](Self::next_chunk) first to get
    /// them.
    pub fn into_body(self) -> Body {
        self.body
    }
}

impl fmt::Debug for TestStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestStream")
            .field("method", &self.method)
            .field("path", &self.path)
            .field("status", &self.status)
            .field("headers", &self.headers)
            .finish_non_exhaustive()
    }
}

/// One server-sent event read by [`TestStream::next_event`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SseEvent {
    /// The `event` field, or `None` for an unnamed (`message`) event.
    pub event: Option<String>,
    /// The `data` lines, joined with `\n`.
    pub data: String,
    /// The `id` field, when the event set one.
    pub id: Option<String>,
    /// The `retry` field in milliseconds, when the event set a valid one.
    pub retry: Option<u64>,
}

impl SseEvent {
    /// The data decoded as JSON as `T`.
    ///
    /// # Panics
    ///
    /// Panics when the data isn't valid JSON for `T`, including the data in
    /// the message.
    #[track_caller]
    pub fn json<T: DeserializeOwned>(&self) -> T {
        serde_json::from_str(&self.data).unwrap_or_else(|error| {
            panic!(
                "the event's data isn't valid JSON for the requested type ({error}): {}",
                self.data
            )
        })
    }
}

/// The fields read so far for the next event.
#[derive(Default)]
struct PendingEvent {
    event: SseEvent,
    has_data: bool,
}

impl PendingEvent {
    /// Applies one line, returning the event when a blank line ends it.
    fn line(&mut self, line: &[u8]) -> Option<SseEvent> {
        if line.is_empty() {
            let pending = std::mem::take(self);
            return pending.has_data.then_some(pending.event);
        }
        let line = String::from_utf8_lossy(line);
        if line.starts_with(':') {
            return None;
        }
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (&*line, ""),
        };
        match field {
            "event" => self.event.event = Some(value.to_owned()),
            "data" => {
                if self.has_data {
                    self.event.data.push('\n');
                }
                self.event.data.push_str(value);
                self.has_data = true;
            }
            "id" if !value.contains('\0') => self.event.id = Some(value.to_owned()),
            "retry" => {
                if let Ok(retry) = value.parse() {
                    self.event.retry = Some(retry);
                }
            }
            _ => {}
        }
        None
    }
}
