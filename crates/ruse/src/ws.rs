//! `WebSocket`s.
//!
//! A WebSocket endpoint declares the upgrade as its success response, so the
//! request is decoded and checked like any other and the handler can still
//! answer with a typed error before upgrading:
//!
//! ```
//! use ruse::{Body, Endpoint, Errors, Responses, Router, errors, response, Input};
//! use ruse::ws::{OnUpgrade, WebSocket};
//! # use std::collections::VecDeque;
//! # use std::pin::Pin;
//! # use std::sync::{Arc, Mutex};
//! # use std::task::{Context, Poll};
//! #
//! # use ruse::ws::{Message, SocketError};
//! #
//! # /// Replays `incoming` and records what the server sends.
//! # struct Memory {
//! #     incoming: VecDeque<Message>,
//! #     sent: Arc<Mutex<Vec<Message>>>,
//! # }
//! #
//! # impl futures_core::Stream for Memory {
//! #     type Item = Result<Message, SocketError>;
//! #
//! #     fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
//! #         Poll::Ready(self.get_mut().incoming.pop_front().map(Ok))
//! #     }
//! # }
//! #
//! # impl futures_sink::Sink<Message> for Memory {
//! #     type Error = SocketError;
//! #
//! #     fn poll_ready(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
//! #         Poll::Ready(Ok(()))
//! #     }
//! #
//! #     fn start_send(self: Pin<&mut Self>, message: Message) -> Result<(), SocketError> {
//! #         self.sent.lock().unwrap().push(message);
//! #         Ok(())
//! #     }
//! #
//! #     fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
//! #         Poll::Ready(Ok(()))
//! #     }
//! #
//! #     fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
//! #         Poll::Ready(Ok(()))
//! #     }
//! # }
//!
//! #[derive(serde::Deserialize, specta::Type)]
//! #[serde(tag = "type", rename_all = "camelCase")]
//! enum ClientMessage {
//!     Say { text: String },
//! }
//!
//! #[derive(serde::Serialize, specta::Type)]
//! struct ServerMessage {
//!     room: String,
//!     text: String,
//! }
//!
//! #[derive(serde::Deserialize, specta::Type)]
//! struct RoomPath {
//!     room: String,
//! }
//!
//! #[derive(serde::Deserialize, specta::Type)]
//! struct AuthHeaders {
//!     authorization: Option<String>,
//! }
//!
//! type Chat = WebSocket<ClientMessage, ServerMessage>;
//!
//! const CHAT: Endpoint<
//!     Input<RoomPath, (), AuthHeaders>,
//!     response::SwitchingProtocols<Chat>,
//!     response::Of<errors::Unauthorized>,
//! > = Endpoint::get("chat", "/rooms/:room");
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() {
//! let router = Router::new().with(CHAT.handle(|req| async move {
//!     if req.headers.authorization.is_none() {
//!         return Err(Errors::new(errors::Unauthorized));
//!     }
//!     let room = req.path.room;
//!     Ok(Responses::new(Chat::on_upgrade(move |mut socket| async move {
//!         while let Some(message) = socket.recv().await {
//!             let Ok(ClientMessage::Say { text }) = message else {
//!                 continue;
//!             };
//!             let reply = ServerMessage { room: room.clone(), text };
//!             if socket.send(reply).await.is_err() {
//!                 break;
//!             }
//!         }
//!     })))
//! }));
//!
//! # const HANDSHAKE: [(&str, &str); 4] = [
//! #     ("connection", "Upgrade"),
//! #     ("upgrade", "websocket"),
//! #     ("sec-websocket-version", "13"),
//! #     ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
//! # ];
//! let mut request = http::Request::get("/rooms/lobby");
//! for (name, value) in HANDSHAKE {
//!     request = request.header(name, value);
//! }
//! let request = request.header("authorization", "Bearer abc").body(Body::empty()).unwrap();
//! let mut response = router.handle(request).await;
//! assert_eq!(response.status(), 101);
//!
//! // An adapter such as `ruse-hyper` does this part: it upgrades the
//! // connection and runs the handler on it.
//! let upgrade = response.extensions_mut().remove::<OnUpgrade>().unwrap();
//! let sent = Arc::new(Mutex::new(Vec::new()));
//! let incoming = VecDeque::from([Message::Text(r#"{"type":"say","text":"hi"}"#.into())]);
//! upgrade.run(Memory { incoming, sent: sent.clone() }).await;
//! assert_eq!(
//!     *sent.lock().unwrap(),
//!     [Message::Text(r#"{"room":"lobby","text":"hi"}"#.into())],
//! );
//!
//! // The typed error is sent before any upgrade.
//! let request = http::Request::get("/rooms/lobby").body(Body::empty()).unwrap();
//! assert_eq!(router.handle(request).await.status(), 401);
//! # }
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
//! A request that isn't a WebSocket handshake is answered with
//! `426 Upgrade Required` once the handler returns its `WebSocket`; a typed
//! error the handler returns first is sent as usual. The typed client can't
//! open a socket.
//!
//! The core is platform-agnostic: an adapter upgrades the connection and runs
//! the handler on a [`Transport`] through the [`OnUpgrade`] response
//! extension. [`ruse-hyper`](https://docs.rs/ruse-hyper) and
//! [`ruse-workers`](https://docs.rs/ruse-workers) do this for you.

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
    response::{EncodeCx, EncodeError, Encoding, ResponseBody, Untagged},
};

/// A WebSocket frame.
///
/// [`Socket::recv_message`] and [`Socket::send_message`] read and write
/// them directly, and a [`Transport`] carries them. Declare
/// `WebSocket<Message, Message>` for a socket that only handles raw frames;
/// it is documented as strings.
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

/// Why a WebSocket closed, sent in a [`Message::Close`] frame.
///
/// ```
/// # async fn example(socket: ruse::ws::Socket<String, String>) {
/// use ruse::ws::CloseFrame;
///
/// let frame = CloseFrame { code: 1000, reason: "bye".into() };
/// let _ = socket.close(Some(frame)).await;
/// # }
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloseFrame {
    /// The close code, such as `1000` for a normal closure.
    pub code: u16,
    /// A human-readable reason.
    pub reason: String,
}

/// A WebSocket failure: a broken connection, or a message that didn't
/// decode or encode.
///
/// [`Socket::recv`] returns one for a message that doesn't decode and
/// keeps the socket open; a failed send usually means the connection is gone.
/// Adapters build one with [`SocketError::new`] from their platform's error.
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
/// outgoing ones is a transport; it is implemented automatically. Only
/// adapter authors, and tests, build one, and pass it to [`OnUpgrade::run`].
///
/// # Examples
///
/// An in-memory transport for tests:
///
/// ```
/// use std::collections::VecDeque;
/// use std::pin::Pin;
/// use std::sync::{Arc, Mutex};
/// use std::task::{Context, Poll};
///
/// use ruse::ws::{Message, SocketError};
///
/// /// Replays `incoming` and records what the server sends.
/// struct Memory {
///     incoming: VecDeque<Message>,
///     sent: Arc<Mutex<Vec<Message>>>,
/// }
///
/// impl futures_core::Stream for Memory {
///     type Item = Result<Message, SocketError>;
///
///     fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
///         Poll::Ready(self.get_mut().incoming.pop_front().map(Ok))
///     }
/// }
///
/// impl futures_sink::Sink<Message> for Memory {
///     type Error = SocketError;
///
///     fn poll_ready(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
///         Poll::Ready(Ok(()))
///     }
///
///     fn start_send(self: Pin<&mut Self>, message: Message) -> Result<(), SocketError> {
///         self.sent.lock().unwrap().push(message);
///         Ok(())
///     }
///
///     fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
///         Poll::Ready(Ok(()))
///     }
///
///     fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
///         Poll::Ready(Ok(()))
///     }
/// }
///
/// fn assert_transport<T: ruse::ws::Transport>() {}
/// assert_transport::<Memory>();
/// ```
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
/// handshake headers (such as `Sec-WebSocket-Accept`), upgrades the
/// connection, and passes it to [`OnUpgrade::run`]. The
/// [module](self) shows the whole sequence.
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
    /// The returned future completes when the handler does. The handler runs
    /// once; running a clone again does nothing.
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
/// [`Codec`] both are encoded with, JSON by default. Exporters document `In`
/// and `Out` from the declaration.
///
/// Build it with [`on_upgrade`](Self::on_upgrade) through an alias of the
/// declared type; see the [module](self) for a complete example.
///
/// # Examples
///
/// A binary codec sends binary frames:
///
/// ```
/// use ruse::{Endpoint, Responses, codec, response, ws::WebSocket, Input};
///
/// type Echo = WebSocket<ruse::bytes::Bytes, ruse::bytes::Bytes, codec::Binary>;
///
/// const ECHO: Endpoint<Input, response::SwitchingProtocols<Echo>> = Endpoint::get("echo", "/echo");
///
/// let _endpoint = ECHO.handle(|_req| async {
///     Ok(Responses::new(Echo::on_upgrade(|mut socket| async move {
///         while let Some(Ok(bytes)) = socket.recv().await {
///             if socket.send(bytes).await.is_err() {
///                 break;
///             }
///         }
///     })))
/// });
/// ```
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
    ///
    /// Call it through an alias of the declared type, `Chat::on_upgrade`,
    /// rather than `WebSocket::on_upgrade`: the closure is checked before the
    /// response is matched to its declaration, so without the alias the
    /// socket's message types are unknown inside it.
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
    ///
    /// ```
    /// use ruse::ws::WebSocket;
    ///
    /// type Chat = WebSocket<String, String>;
    ///
    /// let chat = Chat::on_upgrade(|socket| async move {
    ///     if socket.protocol() != Some("chat.v2") {
    ///         let _ = socket.close(None).await;
    ///     }
    /// })
    /// .protocols(&["chat.v2", "chat.v1"]);
    /// # let _ = chat;
    /// ```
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
    type StatusTag = Untagged;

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
            headers: Some(Box::new(headers)),
            body: Body::empty(),
            upgrade: Some(Box::new(OnUpgrade::new(value.callback, protocol))),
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
    if !headers.contains_key(header::CONNECTION)
        || !headers.contains_key(header::UPGRADE)
        || !headers.contains_key(header::SEC_WEBSOCKET_VERSION)
        || !headers.contains_key(header::SEC_WEBSOCKET_KEY)
    {
        return false;
    }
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
/// Dropping it, or returning from the handler, ends the connection.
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
    ///
    /// A text codec sends a text frame and a binary one a binary frame.
    ///
    /// # Errors
    ///
    /// Returns an error when the message doesn't encode or the connection
    /// fails.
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
    ///
    /// ```
    /// use ruse::ws::WebSocket;
    ///
    /// type Feed = WebSocket<String, String>;
    ///
    /// let feed = Feed::on_upgrade(|socket| async move {
    ///     let (mut sender, mut receiver) = socket.split();
    ///     let reader = async move { while let Some(Ok(_message)) = receiver.recv().await {} };
    ///     let writer = async move {
    ///         for n in 0..3 {
    ///             if sender.send(format!("update {n}")).await.is_err() {
    ///                 break;
    ///             }
    ///         }
    ///     };
    ///     futures_util::future::join(reader, writer).await;
    /// });
    /// # let _ = feed;
    /// ```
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

/// The sending half of a [`Socket`], from [`Socket::split`].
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

/// The receiving half of a [`Socket`], from [`Socket::split`].
pub struct Receiver<In, C = codec::Json> {
    shared: Shared,
    _marker: PhantomData<fn() -> (In, C)>,
}

impl<In, C> Receiver<In, C> {
    /// The next message, decoded. `None` once the client closes.
    ///
    /// As [`Socket::recv`]: pings and pongs are skipped, and a message that
    /// doesn't decode is an `Err`.
    pub async fn recv(&mut self) -> Option<Result<In, SocketError>>
    where
        C: Decoder<In>,
    {
        self.shared.recv::<In, C>().await
    }

    /// The next raw frame, including pings, pongs and the close frame.
    pub async fn recv_message(&mut self) -> Option<Result<Message, SocketError>> {
        self.shared.next().await
    }
}

impl<In, C> fmt::Debug for Receiver<In, C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Receiver").finish_non_exhaustive()
    }
}
