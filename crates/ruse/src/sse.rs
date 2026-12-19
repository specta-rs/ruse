//! Server-sent events.
//!
//! Declare a `response::Ok<Sse<T>>` and return a stream of `T`s. Each item
//! is sent as one event whose `data` is the item as JSON. The response has
//! `Content-Type: text/event-stream` and `Cache-Control: no-cache`:
//!
//! ```
//! use futures_util::stream;
//! use ruse::{Body, Endpoint, Responses, Router, Sse, response, Input};
//!
//! #[derive(serde::Serialize, specta::Type)]
//! struct Tick {
//!     n: u32,
//! }
//!
//! const TICKS: Endpoint<Input, response::Ok<Sse<Tick>>> = Endpoint::get("ticks", "/ticks");
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() {
//! let router = Router::new().with(TICKS.handle(|_req| async {
//!     let ticks = stream::iter((1..=2).map(|n| Tick { n }));
//!     Ok(Responses::new(Sse::new(ticks)))
//! }));
//!
//! let response = router.handle(http::Request::get("/ticks").body(Body::empty()).unwrap()).await;
//! assert_eq!(response.headers()["content-type"], "text/event-stream");
//! assert_eq!(response.headers()["cache-control"], "no-cache");
//! let body = response.into_body().collect().await.unwrap();
//! assert_eq!(body, "data: {\"n\":1}\n\ndata: {\"n\":2}\n\n");
//! # }
//! ```
//!
//! An item can be a plain `T` or an [`Event<T>`] with an event name, id or
//! retry delay. With a failure type, `Sse<T, E>`, items can also be
//! `Result<T, E>`: an `Err` is sent as a final [`FAILURE_EVENT`] whose data
//! is the error as JSON, and the stream ends. Exporters such as
//! [`ruse-openapi`](https://docs.rs/ruse-openapi) document both `T` and `E`.
//!
//! Every event is written as one chunk, so nothing is buffered between the
//! handler's stream and the connection. The typed client can't decode an
//! event stream; read it with
//! [`Endpoint::call_raw`](crate::Endpoint::call_raw).

use std::{
    borrow::Cow,
    fmt,
    future::Future,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use bytes::{BufMut, Bytes, BytesMut};
use futures_core::Stream;
use http::{HeaderValue, header};
use serde::{Serialize, Serializer};
use specta::{Type, Types, datatype::DataType};

use crate::{
    body::{Body, BoxError},
    meta::{BodyKind, BodyMeta, Format, MediaType, Schema},
    response::{EncodeCx, EncodeError, Encoding, ResponseBody, Untagged, content_type},
    timer::Timer,
};

/// The event name a typed failure is sent with: `ruse/failure`.
///
/// A client listens for it with `addEventListener("ruse/failure", ..)` to
/// read the `E` of an [`Sse<T, E>`]. It is reserved: an [`Event`] named
/// this way is sent unnamed.
pub const FAILURE_EVENT: &str = "ruse/failure";

/// The media type of an event stream.
const MEDIA: &[MediaType] = &[MediaType::new("text/event-stream", Format::Structured)];

/// A stream of server-sent events whose data is `T`, which may end with a
/// failure `E`.
///
/// Declare it as a response body, `response::Ok<Sse<T>>` or
/// `response::Ok<Sse<T, E>>`, and return it from the handler with
/// [`Sse::new`]. `T` and `E` are serialized as JSON. Without `E` the
/// failure type is [`NoFailure`], and the stream can't end with one.
///
/// # Examples
///
/// Named events with ids, ending with a typed failure:
///
/// ```
/// use futures_util::stream;
/// use ruse::{Body, Endpoint, Event, Responses, Router, Sse, response, Input};
///
/// #[derive(serde::Serialize, specta::Type)]
/// struct Price {
///     cents: u64,
/// }
///
/// #[derive(serde::Serialize, specta::Type)]
/// struct MarketClosed {
///     reopens_in_secs: u64,
/// }
///
/// const PRICES: Endpoint<Input, response::Ok<Sse<Price, MarketClosed>>> =
///     Endpoint::get("prices", "/prices");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = Router::new().with(PRICES.handle(|_req| async {
///     let items = stream::iter([
///         Ok(Event::new(Price { cents: 1000 }).event("price").id("1")),
///         Err(MarketClosed { reopens_in_secs: 60 }),
///         Ok(Event::new(Price { cents: 1001 })), // never sent
///     ]);
///     Ok(Responses::new(Sse::new(items)))
/// }));
///
/// let response = router.handle(http::Request::get("/prices").body(Body::empty()).unwrap()).await;
/// let body = response.into_body().collect().await.unwrap();
/// assert_eq!(
///     body,
///     "event: price\nid: 1\ndata: {\"cents\":1000}\n\n\
///      event: ruse/failure\ndata: {\"reopens_in_secs\":60}\n\n",
/// );
/// # }
/// ```
pub struct Sse<T, E = NoFailure> {
    items: Pin<Box<dyn DynItems<T, E>>>,
    keep_alive: Option<Duration>,
}

impl<T, E> Sse<T, E> {
    /// Sends each item of `stream` as an event.
    ///
    /// Items are `T`, [`Event<T>`], `Result<T, E>` or
    /// `Result<Event<T>, E>`; anything else fails to compile. The response
    /// ends when the stream does, or after the first `Err`.
    pub fn new<S>(stream: S) -> Self
    where
        S: Stream + Send + 'static,
        S::Item: IntoItem<T, E>,
    {
        Self {
            items: Box::pin(stream),
            keep_alive: None,
        }
    }

    /// Sends a `:` comment whenever no event has been sent for `interval`.
    ///
    /// Proxies and load balancers close connections that stay quiet, so a
    /// stream with long gaps between events should set this. Clients ignore
    /// comments. It needs the adapter's [`Timer`]; without one, for example
    /// when calling [`Router::handle`](crate::Router::handle) directly with no
    /// timer in the request's extensions, no comments are sent.
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use futures_util::stream;
    /// use ruse::Sse;
    ///
    /// let quiet = Sse::<u32>::new(stream::pending::<u32>()).keep_alive(Duration::from_secs(15));
    /// ```
    #[must_use]
    pub const fn keep_alive(mut self, interval: Duration) -> Self {
        self.keep_alive = Some(interval);
        self
    }
}

impl<T, E> fmt::Debug for Sse<T, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sse").finish_non_exhaustive()
    }
}

/// One event: its data and optional `event`, `id` and `retry` fields.
///
/// Yield it from an [`Sse`] stream instead of a plain `T` to set the
/// fields. The data is always serialized as JSON on one `data:` line.
///
/// ```
/// use std::time::Duration;
///
/// use ruse::Event;
///
/// let event = Event::new(42).event("count").id("7").retry(Duration::from_secs(5));
/// # let _ = event;
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(clippy::struct_field_names)]
pub struct Event<T> {
    data: T,
    event: Option<Cow<'static, str>>,
    id: Option<Cow<'static, str>>,
    retry: Option<Duration>,
}

impl<T> Event<T> {
    /// An event with only data.
    pub const fn new(data: T) -> Self {
        Self {
            data,
            event: None,
            id: None,
            retry: None,
        }
    }

    /// Names the event, which the client listens for with
    /// `addEventListener(name, ..)`.
    ///
    /// Line breaks are removed, and [`FAILURE_EVENT`] is reserved: a data
    /// event with that name is sent unnamed instead.
    #[must_use]
    pub fn event(mut self, name: impl Into<Cow<'static, str>>) -> Self {
        self.event = Some(name.into());
        self
    }

    /// Sets the event's id, which the client sends back as `Last-Event-ID`
    /// when it reconnects. Line breaks are removed.
    #[must_use]
    pub fn id(mut self, id: impl Into<Cow<'static, str>>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// Sets how long the client waits before reconnecting, sent in
    /// milliseconds.
    #[must_use]
    pub const fn retry(mut self, delay: Duration) -> Self {
        self.retry = Some(delay);
        self
    }
}

/// The failure type of an [`Sse`] that can't fail.
///
/// It is the default for `Sse<T>`, and has no values. Exporters see no
/// failure event for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoFailure {}

impl Serialize for NoFailure {
    fn serialize<S: Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
        match *self {}
    }
}

impl Type for NoFailure {
    fn definition(types: &mut Types) -> DataType {
        <() as Type>::definition(types)
    }
}

/// One item of an event stream. Users never build it.
#[doc(hidden)]
#[derive(Debug)]
pub enum Item<T, E> {
    /// An event.
    Event(Event<T>),
    /// The failure that ends the stream.
    Failure(E),
}

/// Converts a stream item into an event or a failure.
///
/// Implemented for `T`, `Event<T>`, `Result<T, E>` and
/// `Result<Event<T>, E>`. Users never implement it by hand.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be sent as an event of `Sse<{T}, {E}>`",
    note = "items must be `{T}`, `Event<{T}>`, `Result<{T}, {E}>` or `Result<Event<{T}>, {E}>`"
)]
pub trait IntoItem<T, E> {
    /// The event or failure.
    fn into_item(self) -> Item<T, E>;
}

impl<T, E> IntoItem<T, E> for T {
    fn into_item(self) -> Item<T, E> {
        Item::Event(Event::new(self))
    }
}

impl<T, E> IntoItem<T, E> for Event<T> {
    fn into_item(self) -> Item<T, E> {
        Item::Event(self)
    }
}

impl<T, E> IntoItem<T, E> for Result<T, E> {
    fn into_item(self) -> Item<T, E> {
        match self {
            Ok(data) => Item::Event(Event::new(data)),
            Err(error) => Item::Failure(error),
        }
    }
}

impl<T, E> IntoItem<T, E> for Result<Event<T>, E> {
    fn into_item(self) -> Item<T, E> {
        match self {
            Ok(event) => Item::Event(event),
            Err(error) => Item::Failure(error),
        }
    }
}

/// A stream of items with the stream's own type erased.
trait DynItems<T, E>: Send {
    fn poll_item(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Item<T, E>>>;
}

impl<S, T, E> DynItems<T, E> for S
where
    S: Stream + Send,
    S::Item: IntoItem<T, E>,
{
    fn poll_item(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Item<T, E>>> {
        self.poll_next(cx).map(|item| item.map(IntoItem::into_item))
    }
}

/// The encoded frames of an [`Sse`].
struct Frames<T, E> {
    items: Pin<Box<dyn DynItems<T, E>>>,
    done: bool,
    keep_alive: Option<KeepAlive>,
}

/// The timer behind [`Sse::keep_alive`].
struct KeepAlive {
    timer: Timer,
    interval: Duration,
    /// The sleep since the last event, started lazily.
    sleep: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
}

/// A comment line, which clients ignore.
const KEEP_ALIVE: &[u8] = b":\n\n";

impl<T: Serialize, E: Serialize> Stream for Frames<T, E> {
    type Item = Result<Bytes, BoxError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.done {
            return Poll::Ready(None);
        }
        let item = match this.items.as_mut().poll_item(cx) {
            Poll::Ready(item) => {
                if let Some(keep_alive) = &mut this.keep_alive {
                    keep_alive.sleep = None;
                }
                item
            }
            Poll::Pending => {
                let Some(keep_alive) = &mut this.keep_alive else {
                    return Poll::Pending;
                };
                let sleep = keep_alive
                    .sleep
                    .get_or_insert_with(|| keep_alive.timer.sleep(keep_alive.interval));
                std::task::ready!(sleep.as_mut().poll(cx));
                keep_alive.sleep = None;
                return Poll::Ready(Some(Ok(Bytes::from_static(KEEP_ALIVE))));
            }
        };
        Poll::Ready(match item {
            Some(Item::Event(event)) => Some(encode_event(&event)),
            Some(Item::Failure(error)) => {
                this.done = true;
                Some(encode_frame(Some(FAILURE_EVENT), None, None, &error))
            }
            None => {
                this.done = true;
                None
            }
        })
    }
}

fn encode_event<T: Serialize>(event: &Event<T>) -> Result<Bytes, BoxError> {
    let name = event.event.as_deref().filter(|name| *name != FAILURE_EVENT);
    encode_frame(name, event.id.as_deref(), event.retry, &event.data)
}

/// Writes one event. JSON never contains a raw line break, so the data is a
/// single `data:` line.
fn encode_frame<T: Serialize + ?Sized>(
    event: Option<&str>,
    id: Option<&str>,
    retry: Option<Duration>,
    data: &T,
) -> Result<Bytes, BoxError> {
    let mut buffer = BytesMut::with_capacity(128);
    if let Some(event) = event {
        field(&mut buffer, "event", event);
    }
    if let Some(id) = id {
        field(&mut buffer, "id", id);
    }
    if let Some(retry) = retry {
        field(&mut buffer, "retry", &retry.as_millis().to_string());
    }
    buffer.put_slice(b"data: ");
    let mut writer = buffer.writer();
    serde_json::to_writer(&mut writer, data)?;
    let mut buffer = writer.into_inner();
    buffer.put_slice(b"\n\n");
    Ok(buffer.freeze())
}

fn field(buffer: &mut BytesMut, name: &str, value: &str) {
    buffer.put_slice(name.as_bytes());
    buffer.put_slice(b": ");
    for chunk in value.split(['\r', '\n']) {
        buffer.put_slice(chunk.as_bytes());
    }
    buffer.put_u8(b'\n');
}

impl<T, E> ResponseBody for Sse<T, E>
where
    T: Type + Serialize + Send + 'static,
    E: Type + Serialize + Send + 'static,
{
    type Value = Self;
    type StatusTag = Untagged;

    fn meta() -> BodyMeta {
        let failure = (std::any::TypeId::of::<E>() != std::any::TypeId::of::<NoFailure>())
            .then(Schema::of::<E>);
        BodyMeta::new::<Self>(
            Some(Schema::of::<T>()),
            MEDIA,
            BodyKind::EventStream { failure },
        )
    }

    fn encode(value: Self, cx: &EncodeCx<'_>) -> Result<Encoding, EncodeError> {
        let keep_alive = value
            .keep_alive
            .zip(cx.timer)
            .map(|(interval, timer)| KeepAlive {
                timer: timer.clone(),
                interval,
                sleep: None,
            });
        let frames = Frames {
            items: value.items,
            done: false,
            keep_alive,
        };
        let mut encoding = Encoding::new(content_type(cx, 0), Body::from_stream(frames));
        encoding.push_header(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        Ok(encoding)
    }
}
