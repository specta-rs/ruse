//! `WebSocket`s.
//!
//! A WebSocket endpoint declares the upgrade as its success response, so the
//! request is decoded and checked like any other and the handler can still
//! answer with a typed error before upgrading:
//!
//! ```ignore
//! type Chat = WebSocket<ClientMessage, ServerMessage>;
//!
//! type ChatApi = Endpoint<
//!     (Path<RoomPath>, Headers<AuthHeaders>),
//!     response::SwitchingProtocols<Chat>,
//!     response::Of<Unauthorized>,
//! >;
//!
//! async fn chat(req: RequestOf<ChatApi>) -> ReplyOf<ChatApi> {
//!     let user = authenticate(&req.headers).declared()?;
//!     Ok(Responses::new(Chat::on_upgrade(move |mut socket| async move {
//!         while let Some(Ok(message)) = socket.recv().await {
//!             let _ = socket.send(reply(&user, message)).await;
//!         }
//!     })))
//! }
//! ```
//!
//! Name the socket with an alias, as `Chat` is here, and call `on_upgrade`
//! through it. The closure is type-checked before the response is matched to
//! its declaration, so a bare `WebSocket::on_upgrade` leaves the message
//! types unknown inside the closure.
//!
//! Messages are JSON text frames unless the third parameter names another
//! [`Codec`]; binary codecs use binary frames. [`Socket::recv_message`] and
//! [`Socket::send_message`] reach the raw frames.
//!
//! The core is platform-agnostic: an adapter upgrades the connection and runs
//! the handler on a [`Transport`] through the [`OnUpgrade`] response
//! extension.

use std::{
    fmt,
    future::{Future, poll_fn},
    marker::PhantomData,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::Poll,
};

use bytes::Bytes;
use futures_core::Stream;
use futures_sink::Sink;
use http::{HeaderMap, HeaderValue, StatusCode, header};
use specta::{Type, Types, datatype::DataType};

use crate::{
    body::{Body, BoxError},
    codec::{self, Codec, Decoder, Encoder},
    handler::BoxFuture,
    meta::{BodyKind, BodyMeta, Format, Schema},
    response::{EncodeCx, EncodeError, Encoding, ResponseBody},
};

/// A WebSocket frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    /// A UTF-8 text frame.
    Text(String),
    /// A binary frame.
    Binary(Bytes),
    /// A ping. Adapters answer pings themselves where the platform allows.
    Ping(Bytes),
    /// A pong.
    Pong(Bytes),
    /// The closing handshake.
    Close(Option<CloseFrame>),
}

/// Any message, for a [`WebSocket<Message, Message>`] that reads and writes
/// raw frames.
impl Type for Message {
    fn definition(types: &mut Types) -> DataType {
        <String as Type>::definition(types)
    }
}

/// Why a WebSocket closed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloseFrame {
    /// The close code, such as `1000` for a normal closure.
    pub code: u16,
    /// A human-readable reason.
    pub reason: String,
}

/// A WebSocket failure: a broken connection, or a message that didn't
/// decode or encode.
#[derive(Debug)]
pub struct SocketError(BoxError);

impl SocketError {
    /// Wraps any error.
    pub fn new(error: impl Into<BoxError>) -> Self {
        Self(error.into())
    }

    /// The underlying error.
    pub fn into_inner(self) -> BoxError {
        self.0
    }
}

impl fmt::Display for SocketError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "websocket error: {}", self.0)
    }
}

impl std::error::Error for SocketError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&*self.0)
    }
}

/// An upgraded connection, as an adapter provides it.
///
/// Anything that is a [`Stream`] of incoming [`Message`]s and a [`Sink`] of
/// outgoing ones is a transport.
pub trait Transport:
    Stream<Item = Result<Message, SocketError>> + Sink<Message, Error = SocketError> + Send + 'static
{
}

impl<T> Transport for T where
    T: Stream<Item = Result<Message, SocketError>>
        + Sink<Message, Error = SocketError>
        + Send
        + 'static
{
}

type Callback =
    Box<dyn FnOnce(Pin<Box<dyn Transport>>, Option<&'static str>) -> BoxFuture<()> + Send>;

/// The response extension that asks the adapter to upgrade.
///
/// [`Router::handle`](crate::Router::handle) attaches it to a `101` response
/// whose handler returned a [`WebSocket`]. The adapter adds the platform's
/// handshake headers, upgrades the connection, and passes it to
/// [`OnUpgrade::run`].
#[derive(Clone)]
pub struct OnUpgrade {
    callback: Arc<Mutex<Option<Callback>>>,
    protocol: Option<&'static str>,
}

impl OnUpgrade {
    fn new(callback: Callback, protocol: Option<&'static str>) -> Self {
        Self {
            callback: Arc::new(Mutex::new(Some(callback))),
            protocol,
        }
    }

    /// The subprotocol the server picked, which the response already names
    /// in `Sec-WebSocket-Protocol`.
    pub fn protocol(&self) -> Option<&'static str> {
        self.protocol
    }

    /// Runs the socket handler on the upgraded connection.
    ///
    /// The handler runs once; running a clone again does nothing.
    pub fn run<T: Transport>(self, transport: T) -> impl Future<Output = ()> + Send + 'static {
        let callback = self
            .callback
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let protocol = self.protocol;
        async move {
            if let Some(callback) = callback {
                callback(Box::pin(transport), protocol).await;
            }
        }
    }
}

impl fmt::Debug for OnUpgrade {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OnUpgrade").finish_non_exhaustive()
    }
}

/// A WebSocket response: the handler that runs once the connection upgrades.
///
/// Declare it as a `response::SwitchingProtocols<WebSocket<In, Out>>`. `In`
/// is what the client sends, `Out` what the server sends, and `C` the
/// [`Codec`] both are encoded with.
pub struct WebSocket<In, Out, C = codec::Json> {
    callback: Callback,
    protocols: &'static [&'static str],
    #[allow(clippy::type_complexity)]
    _marker: PhantomData<fn() -> (In, Out, C)>,
}

impl<In, Out, C> WebSocket<In, Out, C>
where
    In: 'static,
    Out: 'static,
    C: 'static,
{
    /// Runs `handler` with the socket once the connection upgrades.
    ///
    /// The response is sent first, so the handler can't change it. If the
    /// request isn't a WebSocket handshake the endpoint answers
    /// `426 Upgrade Required` and `handler` never runs.
    pub fn on_upgrade<F, Fut>(handler: F) -> Self
    where
        F: FnOnce(Socket<In, Out, C>) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        Self {
            callback: Box::new(move |transport, protocol| {
                Box::pin(handler(Socket::new(transport, protocol)))
            }),
            protocols: &[],
            _marker: PhantomData,
        }
    }

    /// The subprotocols the server speaks, most preferred first.
    ///
    /// The first one the client also offers in `Sec-WebSocket-Protocol` is
    /// picked, sent back in the response, and available as
    /// [`Socket::protocol`]. When the client offers none of them the
    /// response names no protocol, and the handler can check
    /// `socket.protocol()` and close.
    #[must_use]
    pub const fn protocols(mut self, protocols: &'static [&'static str]) -> Self {
        self.protocols = protocols;
        self
    }
}

impl<In, Out, C> fmt::Debug for WebSocket<In, Out, C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebSocket").finish_non_exhaustive()
    }
}

impl<In, Out, C> ResponseBody for WebSocket<In, Out, C>
where
    In: Type + 'static,
    Out: Type + 'static,
    C: Codec,
{
    type Value = Self;

    fn meta() -> BodyMeta {
        BodyMeta::new::<Self>(
            Some(Schema::of::<In>()),
            <C as codec::Codecs>::MEDIA,
            BodyKind::WebSocket {
                outgoing: Schema::of::<Out>(),
            },
        )
    }

    fn encode(value: Self, cx: &EncodeCx<'_>) -> Result<Encoding, EncodeError> {
        if !cx.upgrade {
            return Err(EncodeError::UpgradeRequired);
        }
        let protocol = select_protocol(value.protocols, cx.protocols);
        let mut headers = vec![
            (header::CONNECTION, HeaderValue::from_static("upgrade")),
            (header::UPGRADE, HeaderValue::from_static("websocket")),
        ];
        if let Some(protocol) = protocol
            && let Ok(value) = HeaderValue::from_str(protocol)
        {
            headers.push((header::SEC_WEBSOCKET_PROTOCOL, value));
        }
        Ok(Encoding {
            content_type: None,
            headers,
            body: Body::empty(),
            upgrade: Some(OnUpgrade::new(value.callback, protocol)),
        })
    }
}

/// The first of the server's protocols the client offered.
fn select_protocol(
    supported: &'static [&'static str],
    offered: Option<&HeaderValue>,
) -> Option<&'static str> {
    let offered = offered?.to_str().ok()?;
    supported.iter().copied().find(|protocol| {
        offered
            .split(',')
            .any(|offer| offer.trim().eq_ignore_ascii_case(protocol))
    })
}

/// Whether the request is a WebSocket opening handshake.
pub(crate) fn is_handshake(headers: &HeaderMap) -> bool {
    let has_token = |name, token: &str| {
        headers.get_all(name).iter().any(|value| {
            value.to_str().is_ok_and(|value| {
                value
                    .split(',')
                    .any(|part| part.trim().eq_ignore_ascii_case(token))
            })
        })
    };
    has_token(header::CONNECTION, "upgrade")
        && has_token(header::UPGRADE, "websocket")
        && headers
            .get(header::SEC_WEBSOCKET_VERSION)
            .is_some_and(|version| version == "13")
        && headers.contains_key(header::SEC_WEBSOCKET_KEY)
}

/// The response to a plain request for a WebSocket endpoint.
pub(crate) fn upgrade_required() -> http::Response<Body> {
    let mut response = http::Response::new(Body::empty());
    *response.status_mut() = StatusCode::UPGRADE_REQUIRED;
    let headers = response.headers_mut();
    headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
    headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
    headers.insert(
        header::SEC_WEBSOCKET_VERSION,
        HeaderValue::from_static("13"),
    );
    response
}

/// The transport, shared by a socket's halves.
///
/// The lock is only held inside a single poll, never across an `.await`, so
/// the two halves never wait on each other.
#[derive(Clone)]
struct Shared(Arc<Mutex<Pin<Box<dyn Transport>>>>);

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Pin<Box<dyn Transport>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn next(&self) -> Option<Result<Message, SocketError>> {
        poll_fn(|cx| self.lock().as_mut().poll_next(cx)).await
    }

    async fn send(&self, message: Message) -> Result<(), SocketError> {
        let mut message = Some(message);
        poll_fn(|cx| {
            let mut transport = self.lock();
            std::task::ready!(transport.as_mut().poll_ready(cx))?;
            match message.take() {
                Some(message) => Poll::Ready(transport.as_mut().start_send(message)),
                None => Poll::Ready(Ok(())),
            }
        })
        .await?;
        poll_fn(|cx| self.lock().as_mut().poll_flush(cx)).await
    }

    async fn close(&self, frame: Option<CloseFrame>) -> Result<(), SocketError> {
        self.send(Message::Close(frame)).await?;
        poll_fn(|cx| self.lock().as_mut().poll_close(cx)).await
    }

    async fn recv<In, C: Decoder<In>>(&self) -> Option<Result<In, SocketError>> {
        loop {
            let bytes = match self.next().await? {
                Ok(Message::Text(text)) => Bytes::from(text),
                Ok(Message::Binary(bytes)) => bytes,
                Ok(Message::Ping(_) | Message::Pong(_)) => continue,
                Ok(Message::Close(_)) => return None,
                Err(error) => return Some(Err(error)),
            };
            return Some(C::decode(bytes).map_err(SocketError::new));
        }
    }

    async fn send_typed<Out, C: Encoder<Out>>(&self, message: Out) -> Result<(), SocketError> {
        let bytes = C::encode(message).map_err(SocketError::new)?;
        let message = if C::MEDIA_TYPE.format() == Format::Binary {
            Message::Binary(bytes)
        } else {
            Message::Text(String::from_utf8(Vec::from(bytes)).map_err(SocketError::new)?)
        };
        self.send(message).await
    }
}

/// An open WebSocket, as the handler passed to [`WebSocket::on_upgrade`]
/// receives it.
///
/// Read and write from one task with [`recv`](Self::recv) and
/// [`send`](Self::send), or [`split`](Self::split) it to do both at once.
pub struct Socket<In, Out, C = codec::Json> {
    shared: Shared,
    protocol: Option<&'static str>,
    #[allow(clippy::type_complexity)]
    _marker: PhantomData<fn() -> (In, Out, C)>,
}

impl<In, Out, C> Socket<In, Out, C> {
    fn new(transport: Pin<Box<dyn Transport>>, protocol: Option<&'static str>) -> Self {
        Self {
            shared: Shared(Arc::new(Mutex::new(transport))),
            protocol,
            _marker: PhantomData,
        }
    }

    /// The subprotocol picked from [`WebSocket::protocols`], if any.
    pub fn protocol(&self) -> Option<&'static str> {
        self.protocol
    }

    /// The next message, decoded. `None` once the client closes.
    ///
    /// Pings and pongs are skipped. A message that doesn't decode is an
    /// `Err`, and the socket stays open.
    pub async fn recv(&mut self) -> Option<Result<In, SocketError>>
    where
        C: Decoder<In>,
    {
        self.shared.recv::<In, C>().await
    }

    /// Encodes and sends a message.
    pub async fn send(&mut self, message: Out) -> Result<(), SocketError>
    where
        C: Encoder<Out>,
    {
        self.shared.send_typed::<Out, C>(message).await
    }

    /// The next raw frame, including pings, pongs and the close frame.
    pub async fn recv_message(&mut self) -> Option<Result<Message, SocketError>> {
        self.shared.next().await
    }

    /// Sends a raw frame.
    pub async fn send_message(&mut self, message: Message) -> Result<(), SocketError> {
        self.shared.send(message).await
    }

    /// Starts the closing handshake.
    pub async fn close(self, frame: Option<CloseFrame>) -> Result<(), SocketError> {
        self.shared.close(frame).await
    }

    /// Splits the socket so one task can send while another receives.
    pub fn split(self) -> (Sender<Out, C>, Receiver<In, C>) {
        (
            Sender {
                shared: self.shared.clone(),
                _marker: PhantomData,
            },
            Receiver {
                shared: self.shared,
                _marker: PhantomData,
            },
        )
    }
}

impl<In, Out, C> fmt::Debug for Socket<In, Out, C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Socket").finish_non_exhaustive()
    }
}

/// The sending half of a [`Socket`].
pub struct Sender<Out, C = codec::Json> {
    shared: Shared,
    _marker: PhantomData<fn() -> (Out, C)>,
}

impl<Out, C> Sender<Out, C> {
    /// Encodes and sends a message.
    pub async fn send(&mut self, message: Out) -> Result<(), SocketError>
    where
        C: Encoder<Out>,
    {
        self.shared.send_typed::<Out, C>(message).await
    }

    /// Sends a raw frame.
    pub async fn send_message(&mut self, message: Message) -> Result<(), SocketError> {
        self.shared.send(message).await
    }

    /// Starts the closing handshake.
    pub async fn close(self, frame: Option<CloseFrame>) -> Result<(), SocketError> {
        self.shared.close(frame).await
    }
}

impl<Out, C> fmt::Debug for Sender<Out, C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sender").finish_non_exhaustive()
    }
}

/// The receiving half of a [`Socket`].
pub struct Receiver<In, C = codec::Json> {
    shared: Shared,
    _marker: PhantomData<fn() -> (In, C)>,
}

impl<In, C> Receiver<In, C> {
    /// The next message, decoded. `None` once the client closes.
    pub async fn recv(&mut self) -> Option<Result<In, SocketError>>
    where
        C: Decoder<In>,
    {
        self.shared.recv::<In, C>().await
    }

    /// The next raw frame.
    pub async fn recv_message(&mut self) -> Option<Result<Message, SocketError>> {
        self.shared.next().await
    }
}

impl<In, C> fmt::Debug for Receiver<In, C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Receiver").finish_non_exhaustive()
    }
}
