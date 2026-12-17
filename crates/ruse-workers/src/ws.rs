//! Answering a Ruse WebSocket endpoint with a `WebSocketPair`.

use std::{
    pin::Pin,
    task::{Context, Poll},
};

use futures_channel::mpsc::{Receiver, channel};
use futures_core::Stream;
use futures_sink::Sink;
use futures_util::StreamExt;
use ruse::ws::{CloseFrame, Message, OnUpgrade, SocketError};
use worker::{
    WebSocket, WebSocketPair, WebsocketEvent,
    wasm_bindgen_futures::spawn_local,
    web_sys::{self, BinaryType},
};

/// Runs the endpoint's socket handler if the router answered with an upgrade.
///
/// The client end of the pair goes back in the response, which the runtime
/// turns into the `101`; the server end is accepted and driven here.
pub(crate) fn finish(response: &mut http::Response<ruse::Body>) -> worker::Result<()> {
    let Some(on_upgrade) = response.extensions_mut().remove::<OnUpgrade>() else {
        return Ok(());
    };
    let WebSocketPair { client, server } = WebSocketPair::new()?;
    // From compatibility date 2026-03-17 the runtime delivers binary frames as
    // a `Blob` by default, which `MessageEvent::bytes` reads as empty. An
    // `ArrayBuffer` can be copied out synchronously.
    AsRef::<web_sys::WebSocket>::as_ref(&server).set_binary_type(BinaryType::Arraybuffer);
    server.accept()?;

    let (mut sender, incoming) = channel(64);
    let events = server.clone();
    spawn_local(async move {
        let Ok(mut events) = events.events() else {
            return;
        };
        while let Some(event) = events.next().await {
            let message = match event {
                Ok(WebsocketEvent::Message(message)) => match (message.text(), message.bytes()) {
                    (Some(text), _) => Ok(Message::Text(text)),
                    (None, Some(bytes)) => Ok(Message::Binary(bytes.into())),
                    (None, None) => continue,
                },
                Ok(WebsocketEvent::Close(close)) => Ok(Message::Close(Some(CloseFrame {
                    code: close.code(),
                    reason: close.reason(),
                }))),
                Err(error) => Err(SocketError::new(error.to_string())),
            };
            if !send(&mut sender, message).await {
                break;
            }
        }
    });
    spawn_local(on_upgrade.run(Transport {
        socket: server,
        incoming,
    }));

    response.extensions_mut().insert(client);
    Ok(())
}

/// Waits for room in the bounded queue, returning false once it is closed.
async fn send<T>(sender: &mut futures_channel::mpsc::Sender<T>, message: T) -> bool {
    let mut message = Some(message);
    std::future::poll_fn(|cx| match std::task::ready!(sender.poll_ready(cx)) {
        Ok(()) => {
            let message = message.take().expect("polled after completion");
            Poll::Ready(sender.start_send(message).is_ok())
        }
        Err(_) => Poll::Ready(false),
    })
    .await
}

/// The server end of a pair, speaking Ruse's [`Message`]s.
struct Transport {
    socket: WebSocket,
    incoming: Receiver<Result<Message, SocketError>>,
}

impl Stream for Transport {
    type Item = Result<Message, SocketError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.get_mut().incoming).poll_next(cx)
    }
}

/// Sends go straight to the runtime, which buffers them, so the sink is always
/// ready. Pings and pongs are the runtime's job and are dropped.
impl Sink<Message> for Transport {
    type Error = SocketError;

    fn poll_ready(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        Poll::Ready(Ok(()))
    }

    fn start_send(self: Pin<&mut Self>, message: Message) -> Result<(), SocketError> {
        let socket = &self.socket;
        match message {
            Message::Text(text) => socket.send_with_str(text),
            Message::Binary(bytes) => socket.send_with_bytes(bytes),
            Message::Close(frame) => match frame {
                Some(frame) => socket.close(Some(frame.code), Some(frame.reason)),
                None => socket.close(None, None::<&str>),
            },
            Message::Ping(_) | Message::Pong(_) => Ok(()),
        }
        .map_err(|error| SocketError::new(error.to_string()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        Poll::Ready(Ok(()))
    }
}
