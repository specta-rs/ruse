//! The streaming HTTP body.

use std::{
    any::Any,
    fmt,
    future::poll_fn,
    panic::{AssertUnwindSafe, catch_unwind},
    pin::Pin,
    task::{Context, Poll},
};

use bytes::{Bytes, BytesMut};
use futures_core::Stream;
use http_body::{Frame, SizeHint};

use crate::panic::Panicked;

/// A boxed error from a body or a stream.
///
/// [`Body`] reports read failures as it, and stream and codec errors are
/// converted into it with `Into`.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// An HTTP body: empty, a single buffer, or a stream of chunks.
///
/// [`Router::handle`](crate::Router::handle) reads requests through it and
/// writes responses with it, and it implements [`http_body::Body`], so
/// adapters hand it to their server without copying.
///
/// It is also a payload and a response body in its own right, documented as
/// `application/octet-stream`. As a payload, `Endpoint<Input<(), (), (), Body>, ..>`, the
/// handler reads the request as it arrives with [`chunk`](Self::chunk), as a
/// [`Stream`], or all at once with [`collect`](Self::collect). As a
/// response, `response::Ok<Body>`, the handler returns a stream that is sent
/// as it's produced. Set another content type with
/// [`Payload::content_type`](crate::Payload::content_type) or
/// [`Response::content_type`](crate::Response::content_type).
///
/// A streamed payload accepts any `Content-Type` unless one is declared, and
/// has no size limit unless [`Payload::max_size`](crate::Payload::max_size)
/// sets one; past it, the next chunk is an error rather than a `413`, since
/// the handler is already running. Use [`Bytes`](crate::Bytes) for a body
/// small enough to buffer.
///
/// A buffered body never allocates beyond its single buffer, and a stream is
/// boxed once.
///
/// # Examples
///
/// A streamed upload and a streamed download:
///
/// ```
/// use std::convert::Infallible;
///
/// use futures_util::stream;
/// use ruse::{Body, Endpoint, Responses, Router, response, Input};
///
/// const UPLOAD: Endpoint<Input<(), (), (), Body>, response::Ok<u64>> = Endpoint::post("upload", "/upload");
/// const DOWNLOAD: Endpoint<Input, response::Ok<Body>> = Endpoint::get("download", "/download");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = Router::new()
///     .with(UPLOAD.handle(|req| async move {
///         let mut body: Body = req.payload;
///         let mut bytes = 0;
///         while let Some(Ok(chunk)) = body.chunk().await {
///             // Write each chunk to storage here.
///             bytes += chunk.len() as u64;
///         }
///         Ok(Responses::new(bytes))
///     }))
///     .with(DOWNLOAD.handle(|_req| async {
///         let chunks = stream::iter((0..4).map(|_| Ok::<_, Infallible>(vec![0u8; 1024])));
///         Ok(Responses::new(Body::from_stream(chunks).with_length(4 * 1024)))
///     }));
///
/// let request = http::Request::post("/upload").body(Body::from(vec![1u8; 300])).unwrap();
/// let response = router.handle(request).await;
/// assert_eq!(response.into_body().collect().await.unwrap(), "300");
///
/// let request = http::Request::get("/download").body(Body::empty()).unwrap();
/// let response = router.handle(request).await;
/// assert_eq!(response.headers()["content-type"], "application/octet-stream");
/// assert_eq!(response.into_body().collect().await.unwrap().len(), 4 * 1024);
/// # }
/// ```
pub struct Body(Kind);

enum Kind {
    Full(Option<Bytes>),
    Body(Pin<Box<dyn DynBody>>),
    Stream {
        stream: Pin<Box<dyn DynStream>>,
        length: Option<u64>,
    },
}

/// `http_body::Body` with its error type erased.
///
/// Implemented for every body, so erasing one is a single box and never
/// needs a wrapper that would have to project its pin.
trait DynBody: Send {
    fn poll_frame_dyn(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>>;
    fn is_end_stream_dyn(&self) -> bool;
    fn size_hint_dyn(&self) -> SizeHint;
}

impl<B> DynBody for B
where
    B: http_body::Body<Data = Bytes> + Send,
    B::Error: Into<BoxError>,
{
    fn poll_frame_dyn(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        http_body::Body::poll_frame(self, cx)
            .map(|frame| frame.map(|frame| frame.map_err(Into::into)))
    }

    fn is_end_stream_dyn(&self) -> bool {
        http_body::Body::is_end_stream(self)
    }

    fn size_hint_dyn(&self) -> SizeHint {
        http_body::Body::size_hint(self)
    }
}

/// A stream of chunks with its item and error types erased.
trait DynStream: Send {
    fn poll_chunk(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Bytes, BoxError>>>;
}

impl<S, T, E> DynStream for S
where
    S: Stream<Item = Result<T, E>> + Send,
    T: Into<Bytes>,
    E: Into<BoxError>,
{
    fn poll_chunk(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Bytes, BoxError>>> {
        self.poll_next(cx)
            .map(|item| item.map(|item| item.map(Into::into).map_err(Into::into)))
    }
}

impl Body {
    /// An empty body.
    ///
    /// This is also [`Body::default`] and `Body::from(())`.
    ///
    /// ```
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let body = ruse::Body::empty();
    /// assert_eq!(body.size_hint().exact(), Some(0));
    /// assert!(body.collect().await.unwrap().is_empty());
    /// # }
    /// ```
    #[inline]
    pub const fn empty() -> Self {
        Self(Kind::Full(None))
    }

    /// Wraps any [`http_body::Body`](https://docs.rs/http-body), such as a
    /// server's incoming request body.
    ///
    /// A `Body` passed in is returned as is rather than boxed again. Its
    /// trailers are skipped by [`chunk`](Self::chunk) and
    /// [`collect`](Self::collect).
    ///
    /// ```
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// // `String` is an `http_body::Body`.
    /// let body = ruse::Body::new(String::from("hello"));
    /// assert_eq!(body.collect().await.unwrap(), "hello");
    /// # }
    /// ```
    #[inline]
    pub fn new<B>(body: B) -> Self
    where
        B: http_body::Body<Data = Bytes> + Send + 'static,
        B::Error: Into<BoxError>,
    {
        let mut slot = Some(body);
        if let Some(body) = (&mut slot as &mut dyn Any).downcast_mut::<Option<Self>>() {
            return body.take().expect("the slot was just filled");
        }
        Self(Kind::Body(Box::pin(
            slot.expect("the slot is still filled"),
        )))
    }

    /// A body that sends each chunk of `stream` as it's produced.
    ///
    /// Items are `Result<T, E>` where `T` converts into
    /// [`bytes::Bytes`] (`Vec<u8>`, `String`, `&'static str`, ..) and `E`
    /// into a [`BoxError`]; use [`Infallible`](std::convert::Infallible) for a
    /// stream that can't fail. An `Err` item aborts the response mid-stream,
    /// which the client sees as a truncated body. So does a panic while the
    /// stream is polled: the body ends with a [`Panicked`](crate::Panicked)
    /// error, since the status has already been sent.
    ///
    /// The length is unknown, so the response is sent without
    /// `Content-Length` unless [`with_length`](Self::with_length) declares it.
    ///
    /// ```
    /// use std::convert::Infallible;
    ///
    /// use futures_util::stream;
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let chunks = stream::iter(["hello, ", "world"].map(Ok::<_, Infallible>));
    /// let body = ruse::Body::from_stream(chunks);
    /// assert_eq!(body.size_hint().exact(), None);
    /// assert_eq!(body.collect().await.unwrap(), "hello, world");
    /// # }
    /// ```
    #[inline]
    pub fn from_stream<S, T, E>(stream: S) -> Self
    where
        S: Stream<Item = Result<T, E>> + Send + 'static,
        T: Into<Bytes>,
        E: Into<BoxError>,
    {
        Self(Kind::Stream {
            stream: Box::pin(stream),
            length: None,
        })
    }

    /// Declares the body's exact length, which becomes `Content-Length`.
    ///
    /// Use it for downloads of a known size so clients can show progress. A
    /// stream that then yields a different number of bytes fails the response.
    /// Buffered bodies already know their length, so this only affects
    /// bodies built with [`from_stream`](Self::from_stream).
    ///
    /// ```
    /// use std::convert::Infallible;
    ///
    /// use futures_util::stream;
    ///
    /// let chunks = stream::iter([Ok::<_, Infallible>(vec![0u8; 512]), Ok(vec![0u8; 512])]);
    /// let body = ruse::Body::from_stream(chunks).with_length(1024);
    /// assert_eq!(body.size_hint().exact(), Some(1024));
    /// ```
    #[must_use]
    pub fn with_length(mut self, length: u64) -> Self {
        if let Kind::Stream { length: slot, .. } = &mut self.0 {
            *slot = Some(length);
        }
        self
    }

    /// The body's size, as far as it's known: exact for a buffer or a
    /// stream with a declared length.
    ///
    /// This is [`http_body::Body::size_hint`]; it's inherent so it doesn't
    /// clash with [`Stream::size_hint`].
    pub fn size_hint(&self) -> SizeHint {
        http_body::Body::size_hint(self)
    }

    /// The next chunk of data, skipping trailers. `None` once the body ends.
    ///
    /// # Errors
    ///
    /// Returns an error when the underlying body or stream fails, or when a
    /// streamed payload exceeds its
    /// [`Payload::max_size`](crate::Payload::max_size).
    ///
    /// ```
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let mut body = ruse::Body::from("hello");
    /// assert_eq!(body.chunk().await.unwrap().unwrap(), "hello");
    /// assert!(body.chunk().await.is_none());
    /// # }
    /// ```
    #[inline(always)]
    pub async fn chunk(&mut self) -> Option<Result<Bytes, BoxError>> {
        poll_fn(|cx| Pin::new(&mut *self).poll_data(cx)).await
    }

    /// Reads the whole body into one buffer.
    ///
    /// A body that is already a single buffer is returned without copying.
    /// There is no limit beyond the payload's own
    /// [`max_size`](crate::Payload::max_size), if it set one, so prefer
    /// [`chunk`](Self::chunk) for a body that may be large.
    ///
    /// # Errors
    ///
    /// Returns the first error a chunk fails with; see [`chunk`](Self::chunk).
    ///
    /// ```
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let body = ruse::Body::from(vec![1u8, 2, 3]);
    /// assert_eq!(body.collect().await.unwrap(), [1u8, 2, 3].as_slice());
    /// # }
    /// ```
    #[inline]
    pub fn collect(self) -> impl Future<Output = Result<Bytes, BoxError>> + Send {
        match self.0 {
            Kind::Full(bytes) => CollectFuture::Full(Some(bytes.unwrap_or_default())),
            _ => CollectFuture::Pending(Box::pin(async move {
                self.collect_limited(None)
                    .await
                    .map_err(|error| match error {
                        CollectError::Read(error) => error,
                        CollectError::TooLarge => {
                            unreachable!("an unlimited body cannot be too large")
                        }
                    })
            })),
        }
    }

    /// Reads the whole body, failing once it exceeds `limit` bytes.
    #[inline]
    pub(crate) async fn collect_limited(
        mut self,
        limit: Option<u64>,
    ) -> Result<Bytes, CollectError> {
        if let Kind::Full(bytes) = &mut self.0 {
            let bytes = bytes.take().unwrap_or_default();
            return match limit {
                Some(limit) if bytes.len() as u64 > limit => Err(CollectError::TooLarge),
                _ => Ok(bytes),
            };
        }
        if let Some(limit) = limit
            && self.size_hint().lower() > limit
        {
            return Err(CollectError::TooLarge);
        }

        let mut first: Option<Bytes> = None;
        let mut rest: Option<BytesMut> = None;
        let mut length: u64 = 0;
        while let Some(chunk) = self.chunk().await {
            let chunk = chunk.map_err(CollectError::Read)?;
            let Some(next_length) = length.checked_add(chunk.len() as u64) else {
                return Err(CollectError::TooLarge);
            };
            length = next_length;
            if limit.is_some_and(|limit| length > limit) {
                return Err(CollectError::TooLarge);
            }
            match (&mut first, &mut rest) {
                (None, _) => first = Some(chunk),
                (Some(slot), None) => {
                    let first = std::mem::replace(slot, Bytes::new());
                    let Some(capacity) = first.len().checked_add(chunk.len()) else {
                        return Err(CollectError::TooLarge);
                    };
                    let mut buffer = BytesMut::with_capacity(capacity);
                    buffer.extend_from_slice(&first);
                    buffer.extend_from_slice(&chunk);
                    drop(first);
                    drop(chunk);
                    rest = Some(buffer);
                }
                (Some(_), Some(buffer)) => buffer.extend_from_slice(&chunk),
            }
        }
        Ok(match rest {
            Some(buffer) => buffer.freeze(),
            None => first.unwrap_or_default(),
        })
    }

    /// Whether the body is already a single buffered chunk.
    #[inline(always)]
    pub(crate) fn is_full(&self) -> bool {
        matches!(self.0, Kind::Full(_))
    }

    /// Returns the bytes of a buffered body, or the body back otherwise.
    #[inline(always)]
    pub(crate) fn try_into_full(self) -> Result<Bytes, Self> {
        match self.0 {
            Kind::Full(bytes) => Ok(bytes.unwrap_or_default()),
            other => Err(Self(other)),
        }
    }

    /// Takes the bytes out of a buffered body.
    #[inline(always)]
    pub(crate) fn take_full(&mut self) -> Option<Bytes> {
        match &mut self.0 {
            Kind::Full(bytes) => Some(bytes.take().unwrap_or_default()),
            _ => None,
        }
    }

    /// Limits the body to `limit` bytes; reading past it fails.
    pub(crate) fn limited(self, limit: u64) -> Self {
        if self.size_hint().upper().is_some_and(|upper| upper <= limit) {
            return self;
        }
        Self(Kind::Body(Box::pin(Limited {
            inner: self,
            remaining: limit,
        })))
    }

    #[inline(always)]
    fn poll_data(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Bytes, BoxError>>> {
        let this = self.get_mut();
        loop {
            match std::task::ready!(http_body::Body::poll_frame(Pin::new(&mut *this), cx)) {
                Some(Ok(frame)) => match frame.into_data() {
                    Ok(data) => return Poll::Ready(Some(Ok(data))),
                    Err(_trailers) => {}
                },
                Some(Err(error)) => return Poll::Ready(Some(Err(error))),
                None => return Poll::Ready(None),
            }
        }
    }
}

enum CollectFuture {
    Full(Option<Bytes>),
    Pending(Pin<Box<dyn Future<Output = Result<Bytes, BoxError>> + Send>>),
}

impl Future for CollectFuture {
    type Output = Result<Bytes, BoxError>;

    #[inline]
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match self.get_mut() {
            Self::Full(bytes) => {
                Poll::Ready(Ok(bytes.take().expect("polled a completed collect future")))
            }
            Self::Pending(future) => future.as_mut().poll(cx),
        }
    }
}

/// Why a body could not be collected.
#[derive(Debug)]
pub(crate) enum CollectError {
    /// The body is larger than the limit.
    TooLarge,
    /// The body failed while being read.
    Read(BoxError),
}

/// The error a limited body fails with.
#[derive(Debug)]
pub(crate) struct LengthLimitError;

impl fmt::Display for LengthLimitError {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the body is larger than its limit")
    }
}

impl std::error::Error for LengthLimitError {}

struct Limited {
    inner: Body,
    remaining: u64,
}

impl http_body::Body for Limited {
    type Data = Bytes;
    type Error = BoxError;

    #[inline]
    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let this = self.get_mut();
        let frame = std::task::ready!(Pin::new(&mut this.inner).poll_frame(cx));
        if let Some(Ok(frame)) = &frame
            && let Some(data) = frame.data_ref()
        {
            match this.remaining.checked_sub(data.len() as u64) {
                Some(remaining) => this.remaining = remaining,
                None => return Poll::Ready(Some(Err(Box::new(LengthLimitError)))),
            }
        }
        Poll::Ready(frame)
    }

    #[inline]
    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    #[inline]
    fn size_hint(&self) -> SizeHint {
        http_body::Body::size_hint(&self.inner)
    }
}

impl http_body::Body for Body {
    type Data = Bytes;
    type Error = BoxError;

    #[inline]
    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let this = self.get_mut();
        // A panic in the inner body or stream ends this body with a
        // `Panicked` error. The response head may already be sent, so the
        // status can't change; the server aborts the response instead.
        let result = match &mut this.0 {
            Kind::Full(bytes) => {
                return Poll::Ready(
                    bytes
                        .take()
                        .filter(|bytes| !bytes.is_empty())
                        .map(|bytes| Ok(Frame::data(bytes))),
                );
            }
            Kind::Body(body) => catch_unwind(AssertUnwindSafe(|| body.as_mut().poll_frame_dyn(cx))),
            Kind::Stream { stream, length } => catch_unwind(AssertUnwindSafe(|| {
                let chunk = std::task::ready!(stream.as_mut().poll_chunk(cx));
                if let (Some(Ok(chunk)), Some(length)) = (&chunk, length) {
                    *length = length.saturating_sub(chunk.len() as u64);
                }
                Poll::Ready(chunk.map(|chunk| chunk.map(Frame::data)))
            })),
        };
        result.unwrap_or_else(|payload| {
            this.0 = Kind::Full(None);
            Poll::Ready(Some(Err(Box::new(Panicked::from_payload(&*payload)))))
        })
    }

    #[inline]
    fn is_end_stream(&self) -> bool {
        match &self.0 {
            Kind::Full(bytes) => bytes.as_ref().is_none_or(Bytes::is_empty),
            Kind::Body(body) => body.is_end_stream_dyn(),
            Kind::Stream { length, .. } => *length == Some(0),
        }
    }

    #[inline]
    fn size_hint(&self) -> SizeHint {
        match &self.0 {
            Kind::Full(bytes) => {
                SizeHint::with_exact(bytes.as_ref().map_or(0, |bytes| bytes.len() as u64))
            }
            Kind::Body(body) => body.size_hint_dyn(),
            Kind::Stream {
                length: Some(length),
                ..
            } => SizeHint::with_exact(*length),
            Kind::Stream { length: None, .. } => SizeHint::default(),
        }
    }
}

impl Stream for Body {
    type Item = Result<Bytes, BoxError>;

    #[inline(always)]
    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.poll_data(cx)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (0, None)
    }
}

impl Default for Body {
    fn default() -> Self {
        Self::empty()
    }
}

impl fmt::Debug for Body {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match &self.0 {
            Kind::Full(_) => "Full",
            Kind::Body(_) => "Body",
            Kind::Stream { .. } => "Stream",
        };
        f.debug_tuple("Body").field(&kind).finish()
    }
}

impl From<Bytes> for Body {
    fn from(bytes: Bytes) -> Self {
        Self(Kind::Full(Some(bytes)))
    }
}

impl From<Vec<u8>> for Body {
    fn from(bytes: Vec<u8>) -> Self {
        Self::from(Bytes::from(bytes))
    }
}

impl From<String> for Body {
    fn from(text: String) -> Self {
        Self::from(Bytes::from(text))
    }
}

impl From<&'static str> for Body {
    fn from(text: &'static str) -> Self {
        Self::from(Bytes::from_static(text.as_bytes()))
    }
}

impl From<&'static [u8]> for Body {
    fn from(bytes: &'static [u8]) -> Self {
        Self::from(Bytes::from_static(bytes))
    }
}

impl From<()> for Body {
    fn from((): ()) -> Self {
        Self::empty()
    }
}
