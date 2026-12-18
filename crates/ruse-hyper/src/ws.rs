//! Upgrading a connection for a Ruse WebSocket endpoint.
//!
//! The core router decides whether a request upgrades and answers it with a
//! `101` carrying [`OnUpgrade`]. This module adds the `Sec-WebSocket-Accept`
//! header and, once Hyper hands over the connection, runs the endpoint's
//! socket handler with a small bounded I/O driver that also owns the close
//! handshake during drain.

use std::{
    collections::VecDeque,
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use crate::serve::Tasks;

use futures_channel::mpsc::{
    Receiver as CommandReceiver, Sender as CommandSender, TryRecvError, channel as command_channel,
};
use futures_core::Stream;
use futures_sink::Sink;
use futures_util::{
    SinkExt as _, StreamExt as _,
    stream::{SplitSink, SplitStream},
};
use hyper::{
    Request, Response,
    header::{HeaderValue, SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_KEY},
    upgrade::{OnUpgrade as HyperUpgrade, Upgraded},
};
use hyper_util::rt::TokioIo;
use ruse::ws::{CloseFrame, Message, OnUpgrade, SocketError};
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::JoinHandle,
    time::sleep,
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{self, handshake::derive_accept_key, protocol::Role},
};

const OUTGOING_BUFFER: usize = 16;
const INCOMING_BUFFER: usize = 1;
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_CLOSE_GRACE: Duration = Duration::from_millis(250);
const MAX_PENDING_BYTES: usize = 4 * 1024 * 1024;
const CONTROL_FLUSH_TIMEOUT: Duration = Duration::from_millis(500);
const MESSAGE_OVERHEAD: usize = 64;
const PEER_CLOSE_DRAIN: Duration = Duration::from_millis(1000);

type Socket = WebSocketStream<TokioIo<Upgraded>>;
type SocketWriter = SplitSink<Socket, tungstenite::Message>;
type SocketReader = SplitStream<Socket>;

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
        let close = tasks.upgraded_close();
        let grace = tasks.close_grace();
        tasks.spawn(async move {
            run_upgrade(upgrade, on_upgrade, Some(close), grace).await;
        });
    } else {
        tokio::spawn(async move {
            run_upgrade(upgrade, on_upgrade, None, DEFAULT_CLOSE_GRACE).await;
        });
    }
}

async fn wait_flag(flag: Option<watch::Receiver<bool>>) {
    let Some(mut flag) = flag else {
        std::future::pending::<()>().await;
        return;
    };
    if *flag.borrow() {
        return;
    }
    loop {
        if flag.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
        if *flag.borrow() {
            return;
        }
    }
}

async fn run_upgrade(
    upgrade: HyperUpgrade,
    on_upgrade: OnUpgrade,
    close: Option<watch::Receiver<bool>>,
    grace: Duration,
) {
    let Ok(upgraded) = upgrade.await else {
        return;
    };
    let socket = WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Server, None).await;
    let (transport, driver, transport_closed) = Transport::new(socket, close.clone(), grace);
    let mut handler = Box::pin(on_upgrade.run(transport));
    let canceled = if let Some(close) = close {
        let close_future = wait_flag(Some(close));
        let transport_future = wait_flag(Some(transport_closed));
        tokio::pin!(close_future);
        tokio::pin!(transport_future);
        tokio::select! {
            () = &mut handler => false,
            () = &mut close_future => {
                tokio::time::timeout(grace, &mut handler).await.is_err()
            }
            () = &mut transport_future => {
                tokio::time::timeout(grace, &mut handler).await.is_err()
            }
        }
    } else {
        handler.as_mut().await;
        false
    };
    drop(handler);
    if canceled {
        driver.cancel().await;
    } else {
        driver.shutdown().await;
    }
}

struct Driver {
    writer: JoinHandle<()>,
    reader: JoinHandle<()>,
    cancel: watch::Sender<bool>,
    grace: Duration,
}

impl Driver {
    async fn cancel(mut self) {
        let _ = self.cancel.send_replace(true);
        self.writer.abort();
        self.reader.abort();
        let _ = (&mut self.writer).await;
        let _ = (&mut self.reader).await;
    }

    async fn shutdown(mut self) {
        let _ = self.cancel.send_replace(true);
        if tokio::time::timeout(self.grace, &mut self.writer)
            .await
            .is_err()
        {
            self.writer.abort();
            let _ = (&mut self.writer).await;
        }
        self.reader.abort();
        let _ = (&mut self.reader).await;
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        self.writer.abort();
        self.reader.abort();
    }
}

enum Outgoing {
    Message(tungstenite::Message),
    Flush(oneshot::Sender<Result<(), SocketError>>),
}

#[allow(clippy::too_many_arguments)]
async fn write_loop(
    mut writer: SocketWriter,
    mut outgoing: CommandReceiver<Outgoing>,
    mut control_rx: mpsc::Receiver<oneshot::Sender<()>>,
    peer_close: watch::Receiver<bool>,
    close: Option<watch::Receiver<bool>>,
    cancel: watch::Receiver<bool>,
    cancel_tx: watch::Sender<bool>,
    grace: Duration,
) {
    let mut close_future = Box::pin(wait_flag(close));
    let mut cancel_future = Box::pin(wait_flag(Some(cancel)));
    let mut peer_close_future = Box::pin(wait_flag(Some(peer_close)));
    let mut handler_closed = false;
    let mut drain_close = false;
    'outer: loop {
        tokio::select! {
            biased;
            () = &mut close_future => {
                drain_close = true;
                break;
            }
            () = &mut peer_close_future => {
                let _ = tokio::time::timeout(WRITE_TIMEOUT, writer.flush()).await;
                return;
            }
            () = &mut cancel_future => break,
            Some(ack) = control_rx.recv() => {
                let result = tokio::time::timeout(CONTROL_FLUSH_TIMEOUT, writer.flush()).await;
                let _ = ack.send(());
                if !matches!(result, Ok(Ok(()))) {
                    let _ = cancel_tx.send_replace(true);
                    return;
                }
            }
            command = outgoing.next() => match command {
                Some(Outgoing::Message(message)) => {
                    if matches!(message, tungstenite::Message::Close(_)) {
                        handler_closed = true;
                    }
                    let result = tokio::select! {
                        biased;
                        () = &mut cancel_future => {
                            let _ = cancel_tx.send_replace(true);
                            break 'outer;
                        }
                        result = tokio::time::timeout(WRITE_TIMEOUT, writer.send(message)) => result,
                    };
                    match result {
                        Ok(Ok(())) => {}
                        Ok(Err(failure)) if is_closed_write_error(&failure) => {
                            let _ = tokio::time::timeout(WRITE_TIMEOUT, writer.flush()).await;
                            let _ = cancel_tx.send_replace(true);
                            return;
                        }
                        _ => {
                            let _ = cancel_tx.send_replace(true);
                            return;
                        }
                    }
                }
                Some(Outgoing::Flush(ack)) => {
                    let result = tokio::select! {
                        biased;
                        () = &mut cancel_future => {
                            let _ = cancel_tx.send_replace(true);
                            break 'outer;
                        }
                        result = tokio::time::timeout(WRITE_TIMEOUT, writer.flush()) => result,
                    };
                    let result = match result {
                        Ok(Ok(())) => Ok(()),
                        Ok(Err(failure)) => Err(error(failure)),
                        Err(_) => Err(SocketError::new("websocket write timed out")),
                    };
                    let failed = result.is_err();
                    let _ = ack.send(result);
                    if failed {
                        let _ = cancel_tx.send_replace(true);
                        return;
                    }
                }
                None => break,
            },
        }
    }
    if drain_close {
        let _ = tokio::time::timeout(grace, close_immediately(writer, outgoing)).await;
    } else {
        let _ =
            tokio::time::timeout(grace, drain_and_close(writer, outgoing, handler_closed)).await;
    }
    let _ = cancel_tx.send_replace(true);
}

async fn close_immediately(
    mut writer: SocketWriter,
    mut outgoing: CommandReceiver<Outgoing>,
) -> Result<(), SocketError> {
    outgoing.close();
    while let Ok(command) = outgoing.try_recv() {
        if let Outgoing::Flush(ack) = command {
            let _ = ack.send(Err(SocketError::new("websocket is draining")));
        }
    }
    match writer.send(tungstenite::Message::Close(None)).await {
        Ok(()) => Ok(()),
        Err(failure) if is_closed_write_error(&failure) => match writer.flush().await {
            Ok(()) => Ok(()),
            Err(failure) if is_closed_write_error(&failure) => Ok(()),
            Err(failure) => Err(error(failure)),
        },
        Err(failure) => Err(error(failure)),
    }
}

async fn drain_and_close(
    mut writer: SocketWriter,
    mut outgoing: CommandReceiver<Outgoing>,
    mut handler_closed: bool,
) -> Result<(), SocketError> {
    outgoing.close();
    let mut peer_closed = false;
    loop {
        match outgoing.try_recv() {
            Ok(Outgoing::Message(message)) => {
                if matches!(message, tungstenite::Message::Close(_)) {
                    handler_closed = true;
                }
                match writer.send(message).await {
                    Ok(()) => {}
                    Err(failure) if is_closed_write_error(&failure) => {
                        peer_closed = true;
                        break;
                    }
                    Err(failure) => return Err(error(failure)),
                }
            }
            Ok(Outgoing::Flush(ack)) => {
                let result = writer.flush().await.map_err(error);
                let failed = result.is_err();
                let _ = ack.send(result);
                if failed {
                    return Err(SocketError::new("websocket flush failed"));
                }
            }
            Err(TryRecvError::Empty | TryRecvError::Closed) => break,
        }
    }
    if peer_closed || handler_closed {
        return writer.flush().await.map_err(error);
    }
    match writer.send(tungstenite::Message::Close(None)).await {
        Ok(()) => Ok(()),
        Err(failure) if is_closed_write_error(&failure) => match writer.flush().await {
            Ok(()) => Ok(()),
            Err(failure) if is_closed_write_error(&failure) => Ok(()),
            Err(failure) => Err(error(failure)),
        },
        Err(failure) => Err(error(failure)),
    }
}

fn is_closed_write_error(failure: &tungstenite::Error) -> bool {
    matches!(
        failure,
        tungstenite::Error::ConnectionClosed
            | tungstenite::Error::AlreadyClosed
            | tungstenite::Error::Protocol(tungstenite::error::ProtocolError::SendAfterClosing)
    )
}

fn message_len(message: &Message) -> usize {
    match message {
        Message::Text(text) => text.len(),
        Message::Binary(bytes) | Message::Ping(bytes) | Message::Pong(bytes) => bytes.len(),
        Message::Close(frame) => frame
            .as_ref()
            .map_or(0, |frame| frame.reason.len().saturating_add(2)),
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn read_loop(
    mut reader: SocketReader,
    incoming: mpsc::Sender<Result<Message, SocketError>>,
    control_tx: mpsc::Sender<oneshot::Sender<()>>,
    peer_close_tx: watch::Sender<bool>,
    queued_bytes: Arc<AtomicUsize>,
    closed_tx: watch::Sender<bool>,
    close: Option<watch::Receiver<bool>>,
    cancel: watch::Receiver<bool>,
    cancel_tx: watch::Sender<bool>,
) {
    let mut close_future = Box::pin(wait_flag(close));
    let mut cancel_future = Box::pin(wait_flag(Some(cancel)));
    let mut pending: VecDeque<Result<Message, SocketError>> = VecDeque::new();
    let mut peer_closed = false;
    let mut notified_peer_close = false;
    let mut drain_deadline = Box::pin(sleep(Duration::from_hours(24)));
    loop {
        tokio::select! {
            biased;
            () = &mut close_future => break,
            () = &mut cancel_future => break,
            () = &mut drain_deadline, if peer_closed => break,
            result = incoming.clone().reserve_owned(), if !pending.is_empty() => match result {
                Ok(owned) => {
                    if let Some(item) = pending.pop_front() {
                        if let Ok(message) = &item {
                            match message {
                                Message::Text(_) | Message::Binary(_) => {
                                    queued_bytes.fetch_sub(
                                        message_len(message).saturating_add(MESSAGE_OVERHEAD),
                                        Ordering::SeqCst,
                                    );
                                }
                                _ => {}
                            }
                        }
                        owned.send(item);
                    }
                    if peer_closed && pending.is_empty() {
                        break;
                    }
                }
                Err(_) => break,
            },
            message = reader.next(), if !peer_closed => match message {
                Some(Ok(message)) => {
                    match message {
                        tungstenite::Message::Ping(_) | tungstenite::Message::Pong(_) => {
                            if matches!(message, tungstenite::Message::Ping(_)) {
                                let (ack_tx, ack_rx) = oneshot::channel();
                                if control_tx.try_send(ack_tx).is_ok() {
                                    let received = tokio::select! {
                                        biased;
                                        () = &mut close_future => break,
                                        () = &mut cancel_future => break,
                                        result = ack_rx => result.is_ok(),
                                    };
                                    if !received {
                                        break;
                                    }
                                }
                            }
                            if let Some(message) = into_ruse(message) {
                                let _ = incoming.try_send(Ok(message));
                            }
                        }
                        tungstenite::Message::Close(_) => {
                            notified_peer_close = true;
                            let _ = peer_close_tx.send_replace(true);
                            if let Some(message) = into_ruse(message) {
                                pending.push_back(Ok(message));
                            }
                            peer_closed = true;
                            drain_deadline.as_mut().reset(
                                tokio::time::Instant::now() + PEER_CLOSE_DRAIN,
                            );
                        }
                        message => {
                            if let Some(message) = into_ruse(message) {
                                let cost = message_len(&message).saturating_add(MESSAGE_OVERHEAD);
                                if queued_bytes.load(Ordering::SeqCst).saturating_add(cost)
                                    > MAX_PENDING_BYTES
                                {
                                    pending.push_back(Err(SocketError::new(
                                        "incoming websocket buffer overflow",
                                    )));
                                    peer_closed = true;
                                    drain_deadline.as_mut().reset(
                                        tokio::time::Instant::now() + PEER_CLOSE_DRAIN,
                                    );
                                } else {
                                    queued_bytes.fetch_add(cost, Ordering::SeqCst);
                                    match incoming.try_send(Ok(message)) {
                                        Ok(()) => {}
                                        Err(mpsc::error::TrySendError::Full(item)) => {
                                            pending.push_back(item);
                                        }
                                        Err(mpsc::error::TrySendError::Closed(_)) => {
                                            queued_bytes.fetch_sub(cost, Ordering::SeqCst);
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                Some(Err(failure)) => {
                    pending.push_back(Err(error(failure)));
                    peer_closed = true;
                    if pending.is_empty() {
                        break;
                    }
                    drain_deadline.as_mut().reset(
                        tokio::time::Instant::now() + PEER_CLOSE_DRAIN,
                    );
                }
                None => {
                    peer_closed = true;
                    if pending.is_empty() {
                        break;
                    }
                    drain_deadline.as_mut().reset(
                        tokio::time::Instant::now() + PEER_CLOSE_DRAIN,
                    );
                }
            },
        }
    }
    let _ = closed_tx.send_replace(true);
    if !notified_peer_close {
        let _ = cancel_tx.send_replace(true);
    }
}

/// A bounded channel-backed socket speaking Ruse's [`Message`]s.
struct Transport {
    incoming: mpsc::Receiver<Result<Message, SocketError>>,
    outgoing: CommandSender<Outgoing>,
    flush_ack: Option<oneshot::Receiver<Result<(), SocketError>>>,
    close_queued: bool,
    close_flushed: bool,
    queued_bytes: Arc<AtomicUsize>,
    cancel: Option<watch::Sender<bool>>,
}

impl Transport {
    fn new(
        socket: Socket,
        close: Option<watch::Receiver<bool>>,
        grace: Duration,
    ) -> (Self, Driver, watch::Receiver<bool>) {
        let (outgoing_tx, outgoing_rx) = command_channel(OUTGOING_BUFFER);
        let (incoming_tx, incoming_rx) = mpsc::channel(INCOMING_BUFFER);
        let queued_bytes = Arc::new(AtomicUsize::new(0));
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let (peer_close_tx, peer_close_rx) = watch::channel(false);
        let (closed_tx, closed_rx) = watch::channel(false);
        let (control_tx, control_rx) = mpsc::channel(1);
        let (writer, reader) = socket.split();
        let writer_task = tokio::spawn(write_loop(
            writer,
            outgoing_rx,
            control_rx,
            peer_close_rx,
            close.clone(),
            cancel_rx.clone(),
            cancel_tx.clone(),
            grace,
        ));
        let reader_task = tokio::spawn(read_loop(
            reader,
            incoming_tx,
            control_tx,
            peer_close_tx,
            Arc::clone(&queued_bytes),
            closed_tx,
            close,
            cancel_rx,
            cancel_tx.clone(),
        ));
        (
            Self {
                incoming: incoming_rx,
                outgoing: outgoing_tx,
                flush_ack: None,
                close_queued: false,
                close_flushed: false,
                queued_bytes,
                cancel: Some(cancel_tx.clone()),
            },
            Driver {
                writer: writer_task,
                reader: reader_task,
                cancel: cancel_tx,
                grace,
            },
            closed_rx,
        )
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send_replace(true);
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

fn closed_error() -> SocketError {
    SocketError::new("websocket connection is closed")
}

fn poll_flush_ack(
    ack: &mut Option<oneshot::Receiver<Result<(), SocketError>>>,
    cx: &mut Context<'_>,
) -> Poll<Result<(), SocketError>> {
    let Some(receiver) = ack else {
        return Poll::Ready(Ok(()));
    };
    match Pin::new(receiver).poll(cx) {
        Poll::Pending => Poll::Pending,
        Poll::Ready(Ok(result)) => {
            *ack = None;
            Poll::Ready(result)
        }
        Poll::Ready(Err(_)) => {
            *ack = None;
            Poll::Ready(Err(closed_error()))
        }
    }
}

impl Stream for Transport {
    type Item = Result<Message, SocketError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        let result = this.incoming.poll_recv(cx);
        if let Poll::Ready(Some(Ok(message))) = &result {
            match message {
                Message::Text(_) | Message::Binary(_) => {
                    this.queued_bytes.fetch_sub(
                        message_len(message).saturating_add(MESSAGE_OVERHEAD),
                        Ordering::SeqCst,
                    );
                }
                _ => {}
            }
        }
        result
    }
}

impl Sink<Message> for Transport {
    type Error = SocketError;

    fn poll_ready(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        Pin::new(&mut self.get_mut().outgoing)
            .poll_ready(cx)
            .map_err(|_| closed_error())
    }

    fn start_send(self: Pin<&mut Self>, message: Message) -> Result<(), SocketError> {
        let this = self.get_mut();
        if matches!(message, Message::Close(_)) {
            if this.close_queued {
                return Err(SocketError::new("websocket is already closing"));
            }
            this.close_queued = true;
            this.close_flushed = false;
        }
        this.flush_ack = None;
        Pin::new(&mut this.outgoing)
            .start_send(Outgoing::Message(from_ruse(message)))
            .map_err(|_| closed_error())
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        let this = self.get_mut();
        if this.flush_ack.is_none() {
            match Pin::new(&mut this.outgoing).poll_ready(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(_)) => return Poll::Ready(Err(closed_error())),
                Poll::Ready(Ok(())) => {}
            }
            let (ack, receiver) = oneshot::channel();
            if Pin::new(&mut this.outgoing)
                .start_send(Outgoing::Flush(ack))
                .is_err()
            {
                return Poll::Ready(Err(closed_error()));
            }
            this.flush_ack = Some(receiver);
        }
        let result = poll_flush_ack(&mut this.flush_ack, cx);
        if matches!(&result, Poll::Ready(Ok(()))) && this.close_queued {
            this.close_flushed = true;
        }
        result
    }

    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        let this = self.get_mut();
        if this.close_flushed {
            return Poll::Ready(Ok(()));
        }
        if this.flush_ack.is_some() {
            match std::task::ready!(poll_flush_ack(&mut this.flush_ack, cx)) {
                Ok(()) if this.close_queued => {
                    this.close_flushed = true;
                    return Poll::Ready(Ok(()));
                }
                Ok(()) => {}
                Err(failure) => return Poll::Ready(Err(failure)),
            }
        }
        if !this.close_queued {
            match Pin::new(&mut this.outgoing).poll_ready(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(_)) => return Poll::Ready(Err(closed_error())),
                Poll::Ready(Ok(())) => {}
            }
            if Pin::new(&mut this.outgoing)
                .start_send(Outgoing::Message(tungstenite::Message::Close(None)))
                .is_err()
            {
                return Poll::Ready(Err(closed_error()));
            }
            this.close_queued = true;
            this.close_flushed = false;
            this.flush_ack = None;
        }
        match Pin::new(&mut this.outgoing).poll_ready(cx) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Err(_)) => return Poll::Ready(Err(closed_error())),
            Poll::Ready(Ok(())) => {}
        }
        let (ack, receiver) = oneshot::channel();
        if Pin::new(&mut this.outgoing)
            .start_send(Outgoing::Flush(ack))
            .is_err()
        {
            return Poll::Ready(Err(closed_error()));
        }
        this.flush_ack = Some(receiver);
        let result = poll_flush_ack(&mut this.flush_ack, cx);
        if matches!(&result, Poll::Ready(Ok(()))) {
            this.close_flushed = true;
        }
        result
    }
}
