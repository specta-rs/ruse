//! Upgrading a connection for a Ruse WebSocket endpoint.
//!
//! The core router decides whether a request upgrades and answers it with a
//! `101` carrying [`OnUpgrade`]. This module adds the `Sec-WebSocket-Accept`
//! header and, once Hyper hands over the connection, runs the endpoint's
//! socket handler on it through `tokio-tungstenite`.

use std::{
    future::Future,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use crate::serve::{Tasks, UpgradeClose};

use futures_core::Stream;
use futures_sink::Sink;
use hyper::{
    Request, Response,
    header::{HeaderValue, SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_KEY},
    upgrade::{OnUpgrade as HyperUpgrade, Upgraded},
};
use hyper_util::rt::TokioIo;
use ruse::ws::{CloseFrame, Message, OnUpgrade, SocketError};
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
        let close_signal = tasks.upgraded_close_signal();
        let transport_close = Arc::clone(&close_signal);
        let run = async move {
            let Ok(upgraded) = upgrade.await else {
                return;
            };
            let socket =
                WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Server, None).await;
            on_upgrade
                .run(Transport::new(socket, Some(transport_close)))
                .await;
        };
        let mut close = tasks.upgraded_close();
        let grace = tasks.close_grace();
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
            on_upgrade.run(Transport::new(socket, None)).await;
        });
    }
}

/// A `tokio-tungstenite` socket speaking Ruse's [`Message`]s.
struct Transport {
    inner: WebSocketStream<TokioIo<Upgraded>>,
    close: Option<Arc<UpgradeClose>>,
    close_wait: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
    closing: bool,
}

impl Transport {
    fn new(inner: WebSocketStream<TokioIo<Upgraded>>, close: Option<Arc<UpgradeClose>>) -> Self {
        Self {
            inner,
            close,
            close_wait: None,
            closing: false,
        }
    }

    fn register_close_wait(&mut self, close: &Arc<UpgradeClose>, cx: &mut Context<'_>) {
        if self.close_wait.is_none() {
            let mut wait = close.notified();
            let _ = wait.as_mut().poll(cx);
            self.close_wait = Some(wait);
        } else if let Some(wait) = &mut self.close_wait {
            let _ = wait.as_mut().poll(cx);
        }
    }

    fn poll_closing(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Message, SocketError>>> {
        match Pin::new(&mut self.inner).poll_close(cx) {
            Poll::Ready(_) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }

    fn poll_drain_closed(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        self.closing = true;
        match Pin::new(&mut self.inner).poll_close(cx) {
            Poll::Ready(_) => Poll::Ready(Err(SocketError::new("websocket is draining"))),
            Poll::Pending => Poll::Pending,
        }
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
        let this = self.get_mut();
        if let Some(close) = this.close.clone() {
            if this.closing {
                return this.poll_closing(cx);
            }
            if close.is_closed() {
                this.closing = true;
                return this.poll_closing(cx);
            }
            this.register_close_wait(&close, cx);
            if close.is_closed() {
                this.closing = true;
                return this.poll_closing(cx);
            }
        }
        loop {
            return match std::task::ready!(Pin::new(&mut this.inner).poll_next(cx)) {
                Some(Ok(message)) => match into_ruse(message) {
                    Some(message) => Poll::Ready(Some(Ok(message))),
                    None => continue,
                },
                Some(Err(tungstenite::Error::ConnectionClosed)) | None => Poll::Ready(None),
                Some(Err(failure)) => Poll::Ready(Some(Err(error(failure)))),
            };
        }
    }
}

impl Sink<Message> for Transport {
    type Error = SocketError;

    fn poll_ready(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        let this = self.get_mut();
        if let Some(close) = this.close.clone() {
            this.register_close_wait(&close, cx);
            if this.closing || close.is_closed() {
                return this.poll_drain_closed(cx);
            }
        }
        Pin::new(&mut this.inner).poll_ready(cx).map_err(error)
    }

    fn start_send(self: Pin<&mut Self>, message: Message) -> Result<(), SocketError> {
        let this = self.get_mut();
        if this.closing || this.close.as_ref().is_some_and(|close| close.is_closed()) {
            return Err(SocketError::new("websocket is draining"));
        }
        Pin::new(&mut this.inner)
            .start_send(from_ruse(message))
            .map_err(error)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        let this = self.get_mut();
        if let Some(close) = this.close.clone() {
            this.register_close_wait(&close, cx);
            if this.closing || close.is_closed() {
                match Pin::new(&mut this.inner).poll_flush(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(Err(failure)) => return Poll::Ready(Err(error(failure))),
                    Poll::Ready(Ok(())) => {}
                }
                return this.poll_drain_closed(cx);
            }
        }
        Pin::new(&mut this.inner).poll_flush(cx).map_err(error)
    }

    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        Pin::new(&mut self.get_mut().inner)
            .poll_close(cx)
            .map_err(error)
    }
}
