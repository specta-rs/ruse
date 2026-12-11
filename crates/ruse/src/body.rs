//! The streaming HTTP body.

use std::{
    any::Any,
    fmt,
    future::poll_fn,
    pin::Pin,
    task::{Context, Poll},
};

use bytes::{Bytes, BytesMut};
use futures_core::Stream;
use http_body::{Frame, SizeHint};

/// A boxed error from a body or a stream.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// An HTTP body: empty, a single buffer, or a stream of chunks.
///
/// [`Router::handle`](crate::Router::handle) reads requests through it and
/// writes responses with it, and it implements [`http_body::Body`], so
/// adapters hand it to their server without copying.
///
/// It is also a payload and a response body in its own right. As a payload,
/// `Input<(), (), (), Body>`, the handler reads the request as it arrives.
/// As a response, `response::Ok<Body>`, the handler returns a stream that is
/// sent as it's produced:
///
/// ```ignore
/// Ok(Responses::new(Body::from_stream(file_chunks).with_length(size)))
/// ```
///
/// A buffered body never allocates beyond its single buffer, and a stream is
/// boxed once.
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
    pub const fn empty() -> Self {
        Self(Kind::Full(None))
    }

    /// Wraps any [`http_body::Body`].
    ///
    /// A `Body` passed in is returned as is rather than boxed again.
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
    /// An `Err` item aborts the response mid-stream, which the client sees
    /// as a truncated body.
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
    /// Buffered bodies already know their length, so this only affects streams.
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
    pub async fn chunk(&mut self) -> Option<Result<Bytes, BoxError>> {
        poll_fn(|cx| Pin::new(&mut *self).poll_data(cx)).await
    }

    /// Reads the whole body into one buffer.
    ///
    /// A body that is already a single buffer is returned without copying.
    pub async fn collect(self) -> Result<Bytes, BoxError> {
        self.collect_limited(None)
            .await
            .map_err(|error| match error {
                CollectError::Read(error) => error,
                CollectError::TooLarge => unreachable!("an unlimited body cannot be too large"),
            })
    }

    /// Reads the whole body, failing once it exceeds `limit` bytes.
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
            length += chunk.len() as u64;
            if limit.is_some_and(|limit| length > limit) {
                return Err(CollectError::TooLarge);
            }
            match (&mut first, &mut rest) {
                (None, _) => first = Some(chunk),
                (Some(first), None) => {
                    let mut buffer = BytesMut::with_capacity(first.len() + chunk.len());
                    buffer.extend_from_slice(first);
                    buffer.extend_from_slice(&chunk);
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

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        http_body::Body::size_hint(&self.inner)
    }
}

impl http_body::Body for Body {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        match &mut self.get_mut().0 {
            Kind::Full(bytes) => Poll::Ready(
                bytes
                    .take()
                    .filter(|bytes| !bytes.is_empty())
                    .map(|bytes| Ok(Frame::data(bytes))),
            ),
            Kind::Body(body) => body.as_mut().poll_frame_dyn(cx),
            Kind::Stream { stream, length } => {
                let chunk = std::task::ready!(stream.as_mut().poll_chunk(cx));
                if let (Some(Ok(chunk)), Some(length)) = (&chunk, length) {
                    *length = length.saturating_sub(chunk.len() as u64);
                }
                Poll::Ready(chunk.map(|chunk| chunk.map(Frame::data)))
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        match &self.0 {
            Kind::Full(bytes) => bytes.as_ref().is_none_or(Bytes::is_empty),
            Kind::Body(body) => body.is_end_stream_dyn(),
            Kind::Stream { length, .. } => *length == Some(0),
        }
    }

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

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.poll_data(cx)
    }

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
