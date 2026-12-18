//! Upgrading a connection for a Ruse WebSocket endpoint.
//!
//! The core router decides whether a request upgrades and answers it with a
//! `101` carrying [`OnUpgrade`]. This module adds the `Sec-WebSocket-Accept`
//! header and, once Hyper hands over the connection, runs the endpoint's
//! socket handler with a small I/O driver task that also owns the close
//! handshake during drain.

use std::{
    future::Future,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use crate::serve::Tasks;

use futures_channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use futures_core::Stream;
use futures_sink::Sink;
use futures_util::{SinkExt as _, StreamExt as _};
use hyper::{
    Request, Response,
    header::{HeaderValue, SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_KEY},
    upgrade::{OnUpgrade as HyperUpgrade, Upgraded},
};
use hyper_util::rt::TokioIo;
use ruse::ws::{CloseFrame, Message, OnUpgrade, SocketError};
use tokio::sync::{oneshot, watch};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{self, handshake::derive_accept_key, protocol::Role},
};

/// What a possible upgrade needs from the request before the router takes it.
pub(crate) struct Pending {
    upgrade: HyperUpgrade,
    key: HeaderValue,
}

/// Takes Hyper's upgrade handle from a request that could be a handshake.
pub(crate) fn prepare<B>(request: &mut Request<B>) -> Option<Pending> {
    let key = request.headers().get(SEC_WEBSOCKET_KEY)?.clone();
    Some(Pending {
        upgrade: hyper::upgrade::on(request),
        key,
    })
}

/// Completes the handshake if the router answered with an upgrade.
pub(crate) fn finish(
    response: &mut Response<ruse::Body>,
    pending: Option<Pending>,
    tasks: Option<Arc<Tasks>>,
) {
    let Some(on_upgrade) = response.extensions_mut().remove::<OnUpgrade>() else {
        return;
    };
    let Some(Pending { upgrade, key }) = pending else {
        // The router only upgrades handshakes, which always carry a key.
        *response.status_mut() = hyper::StatusCode::INTERNAL_SERVER_ERROR;
        return;
    };
    let accept = derive_accept_key(key.as_bytes());
    if let Ok(accept) = HeaderValue::from_str(&accept) {
        response.headers_mut().insert(SEC_WEBSOCKET_ACCEPT, accept);
    }
    if let Some(tasks) = tasks {
        let mut close = tasks.upgraded_close();
        let close_signal = tasks.upgraded_close();
        let grace = tasks.close_grace();
        let task_handle = Arc::clone(&tasks);
        let run = async move {
            let Ok(upgraded) = upgrade.await else {
                return;
            };
            let socket =
                WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Server, None).await;
            let (transport, driver) = Transport::new(socket, Some(close_signal));
            task_handle.spawn(driver);
            on_upgrade.run(transport).await;
        };
        tasks.spawn(async move {
            tokio::pin!(run);
            if *close.borrow() {
                let _ = tokio::time::timeout(grace, &mut run).await;
                return;
            }
            tokio::select! {
                () = &mut run => {}
                changed = close.changed() => {
                    if changed.is_ok() && *close.borrow() {
                        let _ = tokio::time::timeout(grace, &mut run).await;
                    } else {
                        run.await;
                    }
                }
            }
        });
    } else {
        tokio::spawn(async move {
            let Ok(upgraded) = upgrade.await else {
                return;
            };
            let socket =
                WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Server, None).await;
            let (transport, driver) = Transport::new(socket, None);
            tokio::spawn(driver);
            on_upgrade.run(transport).await;
        });
    }
}

async fn drive(
    socket: WebSocketStream<TokioIo<Upgraded>>,
    mut outgoing: UnboundedReceiver<tungstenite::Message>,
    inbound: UnboundedSender<Result<Message, SocketError>>,
    close: Option<watch::Receiver<bool>>,
    mut cancel: oneshot::Receiver<()>,
) {
    let (mut writer, mut reader) = socket.split();
    let close_future = async move {
        match close {
            Some(mut close) => {
                if *close.borrow() {
                    return;
                }
                let _ = close.wait_for(|&closed| closed).await;
            }
            None => std::future::pending::<()>().await,
        }
    };
    tokio::pin!(close_future);
    loop {
        tokio::select! {
            biased;
            _ = &mut cancel => {
                while let Some(message) = outgoing.next().await {
                    if let Err(failure) = writer.send(message).await {
                        let _ = inbound.unbounded_send(Err(error(failure)));
                        break;
                    }
                }
                let _ = writer.flush().await;
                break;
            }
            () = &mut close_future => {
                while let Ok(message) = outgoing.try_recv() {
                    let _ = writer.send(message).await;
                }
                let _ = writer.send(tungstenite::Message::Close(None)).await;
                let _ = writer.flush().await;
                let _ = inbound.unbounded_send(Ok(Message::Close(None)));
                break;
            }
            message = outgoing.next() => match message {
                Some(message) => {
                    if let Err(failure) = writer.send(message).await {
                        let _ = inbound.unbounded_send(Err(error(failure)));
                        break;
                    }
                }
                None => break,
            },
            incoming = reader.next() => match incoming {
                Some(Ok(message)) => {
                    if let Some(message) = into_ruse(message)
                        && inbound.unbounded_send(Ok(message)).is_err()
                    {
                        break;
                    }
                }
                Some(Err(failure)) => {
                    let _ = inbound.unbounded_send(Err(error(failure)));
                    break;
                }
                None => break,
            }
        }
    }
}

/// A channel-backed socket speaking Ruse's [`Message`]s.
struct Transport {
    incoming: UnboundedReceiver<Result<Message, SocketError>>,
    outgoing: UnboundedSender<tungstenite::Message>,
    cancel: Option<oneshot::Sender<()>>,
    closed: bool,
}

impl Transport {
    fn new(
        socket: WebSocketStream<TokioIo<Upgraded>>,
        close: Option<watch::Receiver<bool>>,
    ) -> (Self, Pin<Box<dyn Future<Output = ()> + Send>>) {
        let (outgoing_tx, outgoing_rx) = unbounded();
        let (incoming_tx, incoming_rx) = unbounded();
        let (cancel_tx, cancel_rx) = oneshot::channel();
        let driver = Box::pin(drive(socket, outgoing_rx, incoming_tx, close, cancel_rx));
        (
            Self {
                incoming: incoming_rx,
                outgoing: outgoing_tx,
                cancel: Some(cancel_tx),
                closed: false,
            },
            driver,
        )
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        self.cancel.take();
    }
}

fn error(error: tungstenite::Error) -> SocketError {
    SocketError::new(error)
}

fn into_ruse(message: tungstenite::Message) -> Option<Message> {
    Some(match message {
        tungstenite::Message::Text(text) => Message::Text(text.as_str().to_owned()),
        tungstenite::Message::Binary(bytes) => Message::Binary(bytes),
        tungstenite::Message::Ping(bytes) => Message::Ping(bytes),
        tungstenite::Message::Pong(bytes) => Message::Pong(bytes),
        tungstenite::Message::Close(frame) => Message::Close(frame.map(|frame| CloseFrame {
            code: frame.code.into(),
            reason: frame.reason.as_str().to_owned(),
        })),
        tungstenite::Message::Frame(_) => return None,
    })
}

fn from_ruse(message: Message) -> tungstenite::Message {
    match message {
        Message::Text(text) => tungstenite::Message::Text(text.into()),
        Message::Binary(bytes) => tungstenite::Message::Binary(bytes),
        Message::Ping(bytes) => tungstenite::Message::Ping(bytes),
        Message::Pong(bytes) => tungstenite::Message::Pong(bytes),
        Message::Close(frame) => {
            tungstenite::Message::Close(frame.map(|frame| tungstenite::protocol::CloseFrame {
                code: frame.code.into(),
                reason: frame.reason.into(),
            }))
        }
    }
}

impl Stream for Transport {
    type Item = Result<Message, SocketError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.get_mut().incoming).poll_next(cx)
    }
}

impl Sink<Message> for Transport {
    type Error = SocketError;

    fn poll_ready(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        Pin::new(&mut self.get_mut().outgoing)
            .poll_ready(cx)
            .map_err(|error| SocketError::new(error.to_string()))
    }

    fn start_send(self: Pin<&mut Self>, message: Message) -> Result<(), SocketError> {
        Pin::new(&mut self.get_mut().outgoing)
            .start_send(from_ruse(message))
            .map_err(|error| SocketError::new(error.to_string()))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        Pin::new(&mut self.get_mut().outgoing)
            .poll_flush(cx)
            .map_err(|error| SocketError::new(error.to_string()))
    }

    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        let this = self.get_mut();
        if !this.closed {
            this.closed = true;
            let _ = this.outgoing.start_send(tungstenite::Message::Close(None));
        }
        Pin::new(&mut this.outgoing)
            .poll_flush(cx)
            .map_err(|error| SocketError::new(error.to_string()))
    }
}
