//! Graceful shutdown over real TCP connections.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use futures_util::{SinkExt, StreamExt};
use ruse::{Endpoint, Input, Request, Responses, Result, Router, WebSocket, response};
use ruse_hyper::{DrainOptions, UpgradeDrain};
use serde::{Deserialize, Serialize};
use specta::Type;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{oneshot, watch},
};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

#[derive(Serialize, Type)]
struct Value {
    value: String,
}

async fn ok(_request: Request<Input>) -> Result<Responses<(response::Ok<Value>,)>> {
    Ok(Responses::new(Value { value: "ok".into() }))
}

async fn read_until(stream: &mut TcpStream, expected: &str) -> String {
    let mut response = String::new();
    let mut chunk = [0u8; 1024];
    tokio::time::timeout(Duration::from_secs(5), async {
        while !response.contains(expected) {
            let read = stream.read(&mut chunk).await.unwrap();
            if read == 0 {
                break;
            }
            response.push_str(&String::from_utf8_lossy(&chunk[..read]));
        }
    })
    .await
    .unwrap_or_else(|_| panic!("did not receive {expected:?}: {response:?}"));
    response
}

#[tokio::test]
async fn closes_idle_keep_alive_after_the_current_request() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (shutdown, signal) = oneshot::channel::<()>();
    let server = tokio::spawn(
        ruse_hyper::serve(
            listener,
            Router::new()
                .with(Endpoint::<Input, (response::Ok<Value>,)>::get("ok", "/ok").handle(ok)),
        )
        .graceful_shutdown(async {
            let _ = signal.await;
        }),
    );

    let mut stream = TcpStream::connect(address).await.unwrap();
    stream
        .write_all(b"GET /ok HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .unwrap();
    let first = read_until(&mut stream, r#"{"value":"ok"}"#).await;
    assert!(first.starts_with("HTTP/1.1 200 OK"), "{first}");
    assert!(
        !first.to_ascii_lowercase().contains("connection: close"),
        "{first}"
    );

    shutdown.send(()).unwrap();
    let mut next = [0u8; 1];
    let read = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut next))
        .await
        .expect("idle connection closes after drain")
        .unwrap();
    assert_eq!(read, 0);

    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("server finishes draining")
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn serves_in_flight_and_newly_accepted_requests_while_draining() {
    let started = Arc::new(AtomicBool::new(false));
    let (release_tx, release) = watch::channel(false);
    let slow = {
        let (started, release) = (Arc::clone(&started), release.clone());
        move |_request: Request<Input>| {
            let (started, release) = (Arc::clone(&started), release.clone());
            async move {
                started.store(true, Ordering::SeqCst);
                let mut release = release;
                if !*release.borrow() {
                    let _ = release.changed().await;
                }
                Ok(Responses::new(Value {
                    value: "slow".into(),
                }))
            }
        }
    };
    let router = Router::new()
        .with(Endpoint::<Input, (response::Ok<Value>,)>::get("ok", "/ok").handle(ok))
        .with(Endpoint::<Input, (response::Ok<Value>,)>::get("slow", "/slow").handle(slow));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (shutdown, signal) = oneshot::channel::<()>();
    let server = tokio::spawn(
        ruse_hyper::serve(listener, router).graceful_shutdown(async {
            let _ = signal.await;
        }),
    );

    let mut in_flight = TcpStream::connect(address).await.unwrap();
    in_flight
        .write_all(b"GET /slow HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !started.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("slow request started");

    // Accepted before shutdown, but the client has not sent its request yet.
    let mut fresh = TcpStream::connect(address).await.unwrap();
    fresh
        .write_all(b"GET /sl") // hold the rest
        .await
        .unwrap();
    // Let the server accept this connection before shutdown begins.
    tokio::time::sleep(Duration::from_millis(100)).await;

    shutdown.send(()).unwrap();
    fresh
        .write_all(b"ow HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .unwrap();
    release_tx.send_replace(true);
    let fresh_response = read_until(&mut fresh, r#"{"value":"slow"}"#).await;
    let in_flight_response = read_until(&mut in_flight, r#"{"value":"slow"}"#).await;
    assert!(
        in_flight_response.starts_with("HTTP/1.1 200 OK"),
        "{in_flight_response}"
    );
    assert!(
        fresh_response.starts_with("HTTP/1.1 200 OK"),
        "{fresh_response}"
    );
    assert!(
        fresh_response
            .to_ascii_lowercase()
            .contains("connection: close"),
        "{fresh_response}"
    );

    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("server finishes draining")
        .unwrap()
        .unwrap();
}

#[derive(Deserialize, Type)]
struct WsIn {
    text: String,
}

#[derive(Serialize, Type)]
struct WsOut {
    text: String,
}

type Ws = WebSocket<WsIn, WsOut>;
type WsApi = Endpoint<Input, (response::SwitchingProtocols<Ws>,)>;

fn ws_router() -> Router {
    let ws = WsApi::get("ws", "/ws").handle(|_| async {
        Ok(Responses::new(Ws::on_upgrade(|mut socket| async move {
            while let Some(Ok(message)) = socket.recv().await {
                if socket.send(WsOut { text: message.text }).await.is_err() {
                    break;
                }
            }
        })))
    });
    Router::new().with(ws)
}

async fn ws_echo(
    address: std::net::SocketAddr,
) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>> {
    let request = format!("ws://{address}/ws").into_client_request().unwrap();
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    socket
        .send(Message::text(r#"{"text":"one"}"#))
        .await
        .unwrap();
    assert_eq!(
        socket.next().await.unwrap().unwrap(),
        Message::text(r#"{"text":"one"}"#)
    );
    socket
}

#[tokio::test]
async fn upgrade_timeout_fires_while_an_http_connection_is_still_open() {
    let started = Arc::new(AtomicBool::new(false));
    let (release_tx, release) = watch::channel(false);
    let slow = {
        let (started, release) = (Arc::clone(&started), release.clone());
        move |_request: Request<Input>| {
            let (started, release) = (Arc::clone(&started), release.clone());
            async move {
                started.store(true, Ordering::SeqCst);
                let mut release = release;
                if !*release.borrow() {
                    let _ = release.changed().await;
                }
                Ok(Responses::new(Value {
                    value: "slow".into(),
                }))
            }
        }
    };
    let router = ws_router()
        .with(Endpoint::<Input, (response::Ok<Value>,)>::get("slow", "/slow").handle(slow));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (shutdown, signal) = oneshot::channel::<()>();
    let server = tokio::spawn(
        ruse_hyper::serve(listener, router)
            .graceful_shutdown(async {
                let _ = signal.await;
            })
            .drain_options(
                DrainOptions::new().upgrades(UpgradeDrain::Timeout(Duration::from_millis(100))),
            ),
    );

    let mut slow_connection = TcpStream::connect(address).await.unwrap();
    slow_connection
        .write_all(b"GET /slow HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !started.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("slow request started");

    let mut first = ws_echo(address).await;
    shutdown.send(()).unwrap();

    let closed = tokio::time::timeout(Duration::from_secs(2), first.next())
        .await
        .expect("websocket closes at its timeout even while HTTP is open");
    assert!(
        matches!(closed, Some(Ok(Message::Close(_)))),
        "expected a websocket close frame, got {closed:?}"
    );
    assert!(!server.is_finished());

    release_tx.send_replace(true);
    let response = read_until(&mut slow_connection, r#"{"value":"slow"}"#).await;
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("server finishes")
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn connection_timeout_force_closes_a_stuck_http_connection() {
    let started = Arc::new(AtomicBool::new(false));
    let (_release_tx, release) = watch::channel(false);
    let slow = {
        let (started, release) = (Arc::clone(&started), release.clone());
        move |_request: Request<Input>| {
            let (started, release) = (Arc::clone(&started), release.clone());
            async move {
                started.store(true, Ordering::SeqCst);
                let mut release = release;
                if !*release.borrow() {
                    let _ = release.changed().await;
                }
                Ok(Responses::new(Value {
                    value: "slow".into(),
                }))
            }
        }
    };
    let router = Router::new()
        .with(Endpoint::<Input, (response::Ok<Value>,)>::get("slow", "/slow").handle(slow));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (shutdown, signal) = oneshot::channel::<()>();
    let server = tokio::spawn(
        ruse_hyper::serve(listener, router)
            .graceful_shutdown(async {
                let _ = signal.await;
            })
            .drain_options(DrainOptions::new().connection_timeout(Duration::from_millis(100))),
    );

    let mut slow_connection = TcpStream::connect(address).await.unwrap();
    slow_connection
        .write_all(b"GET /slow HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !started.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("slow request started");

    shutdown.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(2), server)
        .await
        .expect("server times out the stuck connection")
        .unwrap()
        .unwrap();

    let mut byte = [0u8; 1];
    let read = tokio::time::timeout(Duration::from_secs(2), slow_connection.read(&mut byte))
        .await
        .expect("stuck client connection closes");
    assert!(matches!(read, Ok(0) | Err(_)), "got {read:?}");
}

#[tokio::test]
async fn cancelling_the_graceful_future_closes_connections() {
    let started = Arc::new(AtomicBool::new(false));
    let (_release_tx, release) = watch::channel(false);
    let slow = {
        let (started, release) = (Arc::clone(&started), release.clone());
        move |_request: Request<Input>| {
            let (started, release) = (Arc::clone(&started), release.clone());
            async move {
                started.store(true, Ordering::SeqCst);
                let mut release = release;
                if !*release.borrow() {
                    let _ = release.changed().await;
                }
                Ok(Responses::new(Value {
                    value: "slow".into(),
                }))
            }
        }
    };
    let router = Router::new()
        .with(Endpoint::<Input, (response::Ok<Value>,)>::get("slow", "/slow").handle(slow));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (shutdown, signal) = oneshot::channel::<()>();
    let server = tokio::spawn(
        ruse_hyper::serve(listener, router).graceful_shutdown(async {
            let _ = signal.await;
        }),
    );

    let mut slow_connection = TcpStream::connect(address).await.unwrap();
    slow_connection
        .write_all(b"GET /slow HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !started.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("slow request started");

    shutdown.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    server.abort();
    let _ = server.await;

    let mut byte = [0u8; 1];
    let read = tokio::time::timeout(Duration::from_secs(2), slow_connection.read(&mut byte))
        .await
        .expect("cancelled graceful server closes its connections");
    assert!(matches!(read, Ok(0) | Err(_)), "got {read:?}");
}

#[tokio::test]
async fn draining_websocket_stops_sink_only_handler_with_close_frame() {
    let push = WsApi::get("push", "/push").handle(|_| async {
        Ok(Responses::new(Ws::on_upgrade(|mut socket| async move {
            loop {
                if socket
                    .send(WsOut {
                        text: "tick".into(),
                    })
                    .await
                    .is_err()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })))
    });
    let router = Router::new().with(push);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (shutdown, signal) = oneshot::channel::<()>();
    let server = tokio::spawn(
        ruse_hyper::serve(listener, router)
            .graceful_shutdown(async {
                let _ = signal.await;
            })
            .drain_options(DrainOptions::new().upgrades(UpgradeDrain::Immediate)),
    );

    let request = format!("ws://{address}/push")
        .into_client_request()
        .unwrap();
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    let first = tokio::time::timeout(Duration::from_secs(2), socket.next())
        .await
        .expect("first frame")
        .unwrap()
        .unwrap();
    assert!(matches!(first, Message::Text(_)));

    shutdown.send(()).unwrap();
    let mut saw_close = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout_at(deadline, socket.next()).await {
            Ok(Some(Ok(Message::Close(_)))) => {
                saw_close = true;
                break;
            }
            Ok(Some(Ok(_))) => {}
            Ok(Some(Err(_)) | None) | Err(_) => break,
        }
    }
    assert!(saw_close, "expected a websocket close frame");
    tokio::time::timeout(Duration::from_secs(2), server)
        .await
        .expect("server finishes")
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn wait_upgrade_drain_keeps_websocket_until_client_closes() {
    let router = ws_router();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (shutdown, signal) = oneshot::channel::<()>();
    let server = tokio::spawn(
        ruse_hyper::serve(listener, router)
            .graceful_shutdown(async {
                let _ = signal.await;
            })
            .drain_options(DrainOptions::new().upgrades(UpgradeDrain::Wait)),
    );

    let mut socket = ws_echo(address).await;
    shutdown.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!server.is_finished());

    socket
        .send(Message::text(r#"{"text":"two"}"#))
        .await
        .unwrap();
    assert_eq!(
        socket.next().await.unwrap().unwrap(),
        Message::text(r#"{"text":"two"}"#)
    );
    socket.close(None).await.unwrap();
    drop(socket);
    tokio::time::timeout(Duration::from_secs(2), server)
        .await
        .expect("server finishes after the client closes")
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn drain_does_not_corrupt_a_delayed_websocket_handshake() {
    let started = Arc::new(AtomicBool::new(false));
    let (release_tx, release) = watch::channel(false);
    let handler = {
        let (started, release) = (Arc::clone(&started), release.clone());
        move |_request: Request<Input>| {
            let (started, release) = (Arc::clone(&started), release.clone());
            async move {
                started.store(true, Ordering::SeqCst);
                let mut release = release;
                if !*release.borrow() {
                    let _ = release.changed().await;
                }
                Ok(Responses::new(Ws::on_upgrade(|mut socket| async move {
                    while let Some(Ok(message)) = socket.recv().await {
                        if socket.send(WsOut { text: message.text }).await.is_err() {
                            break;
                        }
                    }
                })))
            }
        }
    };
    let router = Router::new().with(WsApi::get("ws-delayed", "/ws-delayed").handle(handler));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (shutdown, signal) = oneshot::channel::<()>();
    let server = tokio::spawn(
        ruse_hyper::serve(listener, router)
            .graceful_shutdown(async {
                let _ = signal.await;
            })
            .drain_options(
                DrainOptions::new().upgrades(UpgradeDrain::Timeout(Duration::from_secs(2))),
            ),
    );

    let request = format!("ws://{address}/ws-delayed")
        .into_client_request()
        .unwrap();
    let connecting = tokio::spawn(async move { tokio_tungstenite::connect_async(request).await });
    tokio::time::timeout(Duration::from_secs(5), async {
        while !started.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("websocket handler started");

    shutdown.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    release_tx.send_replace(true);
    let (mut socket, response) = tokio::time::timeout(Duration::from_secs(2), connecting)
        .await
        .expect("handshake completes")
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), hyper::StatusCode::SWITCHING_PROTOCOLS);
    socket
        .send(Message::text(r#"{"text":"hello"}"#))
        .await
        .unwrap();
    assert_eq!(
        socket.next().await.unwrap().unwrap(),
        Message::text(r#"{"text":"hello"}"#)
    );
    socket.close(None).await.unwrap();
    drop(socket);
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("server finishes")
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn cancelling_graceful_server_before_shutdown_closes_connections() {
    let started = Arc::new(AtomicBool::new(false));
    let (_release_tx, release) = watch::channel(false);
    let slow = {
        let (started, release) = (Arc::clone(&started), release.clone());
        move |_request: Request<Input>| {
            let (started, release) = (Arc::clone(&started), release.clone());
            async move {
                started.store(true, Ordering::SeqCst);
                let mut release = release;
                if !*release.borrow() {
                    let _ = release.changed().await;
                }
                Ok(Responses::new(Value {
                    value: "slow".into(),
                }))
            }
        }
    };
    let router = Router::new()
        .with(Endpoint::<Input, (response::Ok<Value>,)>::get("slow", "/slow").handle(slow));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(
        ruse_hyper::serve(listener, router).graceful_shutdown(std::future::pending::<()>()),
    );

    let mut connection = TcpStream::connect(address).await.unwrap();
    connection
        .write_all(b"GET /slow HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !started.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("slow request started");

    server.abort();
    let _ = server.await;
    let mut byte = [0u8; 1];
    let read = tokio::time::timeout(Duration::from_secs(2), connection.read(&mut byte))
        .await
        .expect("cancelled server closes connections before shutdown");
    assert!(matches!(read, Ok(0) | Err(_)), "got {read:?}");
}

#[tokio::test]
async fn sleeping_websocket_handler_still_gets_a_close_frame_on_drain() {
    let sleeping = WsApi::get("sleep", "/sleep").handle(|_| async {
        Ok(Responses::new(Ws::on_upgrade(|socket| async move {
            tokio::time::sleep(Duration::from_secs(60)).await;
            drop(socket);
        })))
    });
    let router = Router::new().with(sleeping);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (shutdown, signal) = oneshot::channel::<()>();
    let server = tokio::spawn(
        ruse_hyper::serve(listener, router)
            .graceful_shutdown(async {
                let _ = signal.await;
            })
            .drain_options(
                DrainOptions::new()
                    .upgrades(UpgradeDrain::Immediate)
                    .upgrade_close_grace(Duration::from_millis(50)),
            ),
    );

    let request = format!("ws://{address}/sleep")
        .into_client_request()
        .unwrap();
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    shutdown.send(()).unwrap();
    let message = tokio::time::timeout(Duration::from_secs(2), socket.next())
        .await
        .expect("close frame arrives even though handler is sleeping")
        .expect("socket still open")
        .expect("valid frame");
    assert!(
        matches!(message, Message::Close(_)),
        "expected close frame, got {message:?}"
    );
    tokio::time::timeout(Duration::from_secs(2), server)
        .await
        .expect("server finishes after grace")
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn draining_split_websocket_closes_both_halves() {
    let split = WsApi::get("split", "/split").handle(|_| async {
        Ok(Responses::new(Ws::on_upgrade(|socket| async move {
            let (mut sender, mut receiver) = socket.split();
            let reader = async move { while let Some(Ok(_message)) = receiver.recv().await {} };
            let writer = async move {
                loop {
                    if sender
                        .send(WsOut {
                            text: "tick".into(),
                        })
                        .await
                        .is_err()
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            futures_util::future::join(reader, writer).await;
        })))
    });
    let router = Router::new().with(split);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (shutdown, signal) = oneshot::channel::<()>();
    let server = tokio::spawn(
        ruse_hyper::serve(listener, router)
            .graceful_shutdown(async {
                let _ = signal.await;
            })
            .drain_options(DrainOptions::new().upgrades(UpgradeDrain::Immediate)),
    );

    let request = format!("ws://{address}/split")
        .into_client_request()
        .unwrap();
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    let first = tokio::time::timeout(Duration::from_secs(2), socket.next())
        .await
        .expect("first frame")
        .unwrap()
        .unwrap();
    assert!(matches!(first, Message::Text(_)));

    shutdown.send(()).unwrap();
    let mut saw_close = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout_at(deadline, socket.next()).await {
            Ok(Some(Ok(Message::Close(_)))) => {
                saw_close = true;
                break;
            }
            Ok(Some(Ok(_))) => {}
            Ok(Some(Err(_)) | None) | Err(_) => break,
        }
    }
    assert!(saw_close, "expected a websocket close frame");
    tokio::time::timeout(Duration::from_secs(2), server)
        .await
        .expect("server finishes")
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn cancelling_graceful_server_with_active_websocket_closes_it() {
    let router = ws_router();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(
        ruse_hyper::serve(listener, router)
            .graceful_shutdown(std::future::pending::<()>())
            .drain_options(
                DrainOptions::new()
                    .upgrades(UpgradeDrain::Wait)
                    .upgrade_close_grace(Duration::from_millis(100)),
            ),
    );

    let mut socket = ws_echo(address).await;
    server.abort();
    let _ = server.await;
    let mut saw_close = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout_at(deadline, socket.next()).await {
            Ok(Some(Ok(Message::Close(_)))) => {
                saw_close = true;
                break;
            }
            Ok(Some(Ok(_))) => {}
            Ok(Some(Err(_)) | None) | Err(_) => break,
        }
    }
    assert!(
        saw_close,
        "expected a websocket close frame on cancellation"
    );
    let mut byte = [0u8; 1];
    let read = tokio::time::timeout(Duration::from_secs(2), socket.get_mut().read(&mut byte))
        .await
        .expect("cancelled server closes the websocket");
    assert!(matches!(read, Ok(0) | Err(_)), "got {read:?}");
}

#[tokio::test]
async fn non_reading_client_does_not_block_drain() {
    let blocked = Arc::new(AtomicBool::new(false));
    let blocked_route = Arc::clone(&blocked);
    let firehose = WsApi::get("firehose", "/firehose").handle(move |_| {
        let blocked = Arc::clone(&blocked_route);
        async move {
            Ok(Responses::new(Ws::on_upgrade(
                move |mut socket| async move {
                    loop {
                        let payload = ruse::ws::Message::Text("x".repeat(128 * 1024));
                        if tokio::time::timeout(
                            Duration::from_millis(200),
                            socket.send_message(payload),
                        )
                        .await
                        .is_err()
                        {
                            blocked.store(true, Ordering::SeqCst);
                            break;
                        }
                    }
                    std::future::pending::<()>().await;
                },
            )))
        }
    });
    let router = Router::new().with(firehose);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (shutdown, signal) = oneshot::channel::<()>();
    let server = tokio::spawn(
        ruse_hyper::serve(listener, router)
            .graceful_shutdown(async {
                let _ = signal.await;
            })
            .drain_options(
                DrainOptions::new()
                    .upgrades(UpgradeDrain::Immediate)
                    .upgrade_close_grace(Duration::from_millis(100)),
            ),
    );

    let request = format!("ws://{address}/firehose")
        .into_client_request()
        .unwrap();
    let socket = tokio_tungstenite::connect_async(request).await.unwrap().0;
    // Wait until the send path is actually blocked on the non-reading client.
    tokio::time::timeout(Duration::from_secs(5), async {
        while !blocked.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("writer should apply backpressure to a non-reading client");
    shutdown.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(2), server)
        .await
        .expect("retired server must not hang on a non-reading websocket client")
        .unwrap()
        .unwrap();
    drop(socket);
}

#[tokio::test]
async fn handler_close_frame_is_flushed_once() {
    let closing = WsApi::get("closing", "/closing").handle(|_| async {
        Ok(Responses::new(Ws::on_upgrade(|mut socket| async move {
            let _ = socket.recv().await;
            let _ = socket
                .close(Some(ruse::ws::CloseFrame {
                    code: 1000,
                    reason: "bye".into(),
                }))
                .await;
        })))
    });
    let router = Router::new().with(closing);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(ruse_hyper::serve(listener, router));

    let request = format!("ws://{address}/closing")
        .into_client_request()
        .unwrap();
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    socket
        .send(Message::text(r#"{"text":"hi"}"#))
        .await
        .unwrap();
    let message = tokio::time::timeout(Duration::from_secs(2), socket.next())
        .await
        .expect("close frame")
        .unwrap()
        .unwrap();
    let Message::Close(Some(frame)) = message else {
        panic!("expected a close frame with a code, got {message:?}");
    };
    assert_eq!(u16::from(frame.code), 1000);
    assert_eq!(frame.reason.as_str(), "bye");
    let next = tokio::time::timeout(Duration::from_secs(2), socket.next())
        .await
        .expect("closed");
    assert!(next.is_none());
    server.abort();
    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
}

#[tokio::test]
async fn handler_return_sends_a_close_frame() {
    let returning = WsApi::get("returning", "/returning").handle(|_| async {
        Ok(Responses::new(Ws::on_upgrade(|mut socket| async move {
            let _ = socket.send(WsOut { text: "bye".into() }).await;
        })))
    });
    let router = Router::new().with(returning);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(ruse_hyper::serve(listener, router));

    let request = format!("ws://{address}/returning")
        .into_client_request()
        .unwrap();
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    let first = tokio::time::timeout(Duration::from_secs(2), socket.next())
        .await
        .expect("text frame")
        .unwrap()
        .unwrap();
    assert!(matches!(first, Message::Text(_)));
    let close = tokio::time::timeout(Duration::from_secs(2), socket.next())
        .await
        .expect("close frame")
        .unwrap()
        .unwrap();
    assert!(
        matches!(close, Message::Close(_)),
        "expected a close frame after handler return, got {close:?}"
    );
    server.abort();
    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
}

#[tokio::test]
async fn dropping_socket_closes_peer_while_handler_keeps_running() {
    let dropped = WsApi::get("dropped", "/dropped").handle(|_| async {
        Ok(Responses::new(Ws::on_upgrade(|mut socket| async move {
            let _ = socket.send(WsOut { text: "bye".into() }).await;
            drop(socket);
            tokio::time::sleep(Duration::from_secs(60)).await;
        })))
    });
    let router = Router::new().with(dropped);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(ruse_hyper::serve(listener, router));

    let request = format!("ws://{address}/dropped")
        .into_client_request()
        .unwrap();
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    let first = tokio::time::timeout(Duration::from_secs(2), socket.next())
        .await
        .expect("text frame")
        .unwrap()
        .unwrap();
    assert!(matches!(first, Message::Text(_)));
    let mut closed = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout_at(deadline, socket.next()).await {
            Ok(Some(Ok(Message::Close(_)) | Err(_)) | None) | Err(_) => {
                closed = true;
                break;
            }
            Ok(Some(Ok(_))) => {}
        }
    }
    assert!(closed, "dropping the socket should close the peer promptly");
    server.abort();
    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
}

#[tokio::test]
async fn client_eof_unblocks_a_sink_only_handler() {
    let finished = Arc::new(AtomicBool::new(false));
    let finished_route = Arc::clone(&finished);
    let sink = WsApi::get("sink-only", "/sink-only").handle(move |_| {
        let finished = Arc::clone(&finished_route);
        async move {
            Ok(Responses::new(Ws::on_upgrade(
                move |mut socket| async move {
                    loop {
                        if socket
                            .send(WsOut {
                                text: "tick".into(),
                            })
                            .await
                            .is_err()
                        {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    finished.store(true, Ordering::SeqCst);
                },
            )))
        }
    });
    let router = Router::new().with(sink);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(ruse_hyper::serve(listener, router));

    let request = format!("ws://{address}/sink-only")
        .into_client_request()
        .unwrap();
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    let first = tokio::time::timeout(Duration::from_secs(2), socket.next())
        .await
        .expect("first frame")
        .unwrap()
        .unwrap();
    assert!(matches!(first, Message::Text(_)));
    drop(socket);
    tokio::time::timeout(Duration::from_secs(2), async {
        while !finished.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("client EOF should close the writer and fail the handler's send");
    server.abort();
    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
}

#[tokio::test]
async fn dropping_socket_interrupts_a_blocked_write() {
    let blocked = Arc::new(AtomicBool::new(false));
    let dropped = Arc::new(AtomicBool::new(false));
    let blocked_route = Arc::clone(&blocked);
    let dropped_route = Arc::clone(&dropped);
    let stalling = WsApi::get("stalling", "/stalling").handle(move |_| {
        let blocked = Arc::clone(&blocked_route);
        let dropped = Arc::clone(&dropped_route);
        async move {
            Ok(Responses::new(Ws::on_upgrade(
                move |mut socket| async move {
                    loop {
                        let payload = ruse::ws::Message::Text("x".repeat(128 * 1024));
                        if tokio::time::timeout(
                            Duration::from_millis(100),
                            socket.send_message(payload),
                        )
                        .await
                        .is_err()
                        {
                            blocked.store(true, Ordering::SeqCst);
                            break;
                        }
                    }
                    drop(socket);
                    dropped.store(true, Ordering::SeqCst);
                    std::future::pending::<()>().await;
                },
            )))
        }
    });
    let router = Router::new().with(stalling);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(ruse_hyper::serve(listener, router));

    let request = format!("ws://{address}/stalling")
        .into_client_request()
        .unwrap();
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !dropped.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("handler should cancel a blocked send and drop the socket");
    assert!(blocked.load(Ordering::SeqCst));
    let started = tokio::time::Instant::now();
    let terminal = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(Ok(_)) = socket.next().await {}
    })
    .await;
    assert!(
        terminal.is_ok(),
        "dropping the socket should close the connection promptly"
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "connection lingered after socket drop"
    );
    server.abort();
    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
}

#[tokio::test]
async fn peer_initiated_close_is_echoed_on_handler_return() {
    let router = ws_router();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(ruse_hyper::serve(listener, router));
    let mut socket = ws_echo(address).await;
    socket.send(Message::Close(None)).await.unwrap();
    let message = tokio::time::timeout(Duration::from_secs(2), socket.next())
        .await
        .expect("server close reply")
        .expect("server should still be open while replying");
    assert!(
        matches!(message, Ok(Message::Close(_))),
        "expected echoed close frame, got {message:?}"
    );
    server.abort();
    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
}

#[tokio::test]
async fn push_only_handler_answers_ping_with_pong() {
    let idle = WsApi::get("idle", "/idle").handle(|_| async {
        Ok(Responses::new(Ws::on_upgrade(|socket| async move {
            tokio::time::sleep(Duration::from_secs(60)).await;
            drop(socket);
        })))
    });
    let router = Router::new().with(idle);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(ruse_hyper::serve(listener, router));
    let request = format!("ws://{address}/idle")
        .into_client_request()
        .unwrap();
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    socket
        .send(Message::Ping(vec![1, 2, 3].into()))
        .await
        .unwrap();
    let message = tokio::time::timeout(Duration::from_secs(2), socket.next())
        .await
        .expect("pong reply")
        .unwrap()
        .unwrap();
    assert!(
        matches!(message, Message::Pong(_)),
        "expected pong, got {message:?}"
    );
    server.abort();
    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn drain_during_continuous_send_still_sends_close_frame() {
    let spam = WsApi::get("spam", "/spam").handle(|_| async {
        Ok(Responses::new(Ws::on_upgrade(|mut socket| async move {
            loop {
                if socket
                    .send(WsOut {
                        text: "tick".into(),
                    })
                    .await
                    .is_err()
                {
                    break;
                }
            }
        })))
    });
    let router = Router::new().with(spam);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (shutdown, signal) = oneshot::channel::<()>();
    let server = tokio::spawn(
        ruse_hyper::serve(listener, router)
            .graceful_shutdown(async {
                let _ = signal.await;
            })
            .drain_options(
                DrainOptions::new()
                    .upgrades(UpgradeDrain::Immediate)
                    .upgrade_close_grace(Duration::from_millis(500)),
            ),
    );
    let request = format!("ws://{address}/spam")
        .into_client_request()
        .unwrap();
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    let first = tokio::time::timeout(Duration::from_secs(2), socket.next())
        .await
        .expect("first frame")
        .unwrap()
        .unwrap();
    assert!(matches!(first, Message::Text(_)));
    shutdown.send(()).unwrap();
    let mut saw_close = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout_at(deadline, socket.next()).await {
            Ok(Some(Ok(Message::Close(_)))) => {
                saw_close = true;
                break;
            }
            Ok(Some(Ok(_))) => {}
            Ok(Some(Err(_)) | None) | Err(_) => break,
        }
    }
    assert!(
        saw_close,
        "expected a close frame while draining a busy sender"
    );
    tokio::time::timeout(Duration::from_secs(2), server)
        .await
        .expect("server finishes")
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn handler_return_with_retained_split_half_sends_close_frame() {
    let split = WsApi::get("split-return", "/split-return").handle(|_| async {
        Ok(Responses::new(Ws::on_upgrade(|socket| async move {
            let (sender, receiver) = socket.split();
            tokio::spawn(async move {
                let _keep = (sender, receiver);
                std::future::pending::<()>().await;
            });
        })))
    });
    let router = Router::new().with(split);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(ruse_hyper::serve(listener, router));
    let request = format!("ws://{address}/split-return")
        .into_client_request()
        .unwrap();
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    let message = tokio::time::timeout(Duration::from_secs(2), socket.next())
        .await
        .expect("close frame after handler return with retained split half")
        .expect("socket still open")
        .expect("valid frame");
    assert!(
        matches!(message, Message::Close(_)),
        "expected close frame, got {message:?}"
    );
    server.abort();
    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
}

#[tokio::test]
async fn sleeping_handler_echoes_peer_close_and_closes_tcp() {
    let idle = WsApi::get("idle-close", "/idle-close").handle(|_| async {
        Ok(Responses::new(Ws::on_upgrade(|socket| async move {
            tokio::time::sleep(Duration::from_secs(60)).await;
            drop(socket);
        })))
    });
    let router = Router::new().with(idle);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(ruse_hyper::serve(listener, router));
    let request = format!("ws://{address}/idle-close")
        .into_client_request()
        .unwrap();
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    socket
        .send(Message::text(r#"{"text":"ignored"}"#))
        .await
        .unwrap();
    socket.send(Message::Close(None)).await.unwrap();
    let reply = tokio::time::timeout(Duration::from_secs(2), socket.next())
        .await
        .expect("close reply")
        .expect("server should echo close")
        .expect("valid frame");
    assert!(
        matches!(reply, Message::Close(_)),
        "expected echoed close frame, got {reply:?}"
    );
    let ended = tokio::time::timeout(Duration::from_secs(2), socket.next())
        .await
        .expect("server should close TCP after the close handshake");
    assert!(
        matches!(ended, None | Some(Err(_))),
        "expected connection end, got {ended:?}"
    );
    server.abort();
    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
}

#[tokio::test]
async fn push_only_handler_answers_repeated_pings_behind_unread_data() {
    let idle = WsApi::get("idle-ping", "/idle-ping").handle(|_| async {
        Ok(Responses::new(Ws::on_upgrade(|socket| async move {
            tokio::time::sleep(Duration::from_secs(60)).await;
            drop(socket);
        })))
    });
    let router = Router::new().with(idle);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(ruse_hyper::serve(listener, router));
    let request = format!("ws://{address}/idle-ping")
        .into_client_request()
        .unwrap();
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    socket
        .send(Message::text(r#"{"text":"unread"}"#))
        .await
        .unwrap();
    socket.send(Message::Ping(vec![1].into())).await.unwrap();
    socket.send(Message::Ping(vec![2].into())).await.unwrap();
    let mut pongs = 0;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while pongs < 2 && tokio::time::Instant::now() < deadline {
        if let Ok(Some(Ok(Message::Pong(_)))) =
            tokio::time::timeout_at(deadline, socket.next()).await
        {
            pongs += 1;
        }
    }
    assert_eq!(pongs, 2, "expected pong replies to repeated pings");
    server.abort();
    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
}

#[tokio::test]
async fn reading_websocket_handler_survives_more_than_pending_byte_budget() {
    let received = Arc::new(AtomicUsize::new(0));
    let received_route = Arc::clone(&received);
    let drain = WsApi::get("drain", "/drain").handle(move |_| {
        let received = Arc::clone(&received_route);
        async move {
            Ok(Responses::new(Ws::on_upgrade(
                move |mut socket| async move {
                    while let Some(Ok(_message)) = socket.recv().await {
                        received.fetch_add(1, Ordering::SeqCst);
                    }
                },
            )))
        }
    });
    let router = Router::new().with(drain);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(ruse_hyper::serve(listener, router));
    let request = format!("ws://{address}/drain")
        .into_client_request()
        .unwrap();
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    let payload = format!(r#"{{"text":"{}"}}"#, "x".repeat(1024 * 1024));
    for index in 1..=5 {
        socket.send(Message::text(payload.clone())).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while received.load(Ordering::SeqCst) < index {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("server should drain each large message");
    }
    socket.send(Message::Ping(vec![9].into())).await.unwrap();
    let mut pong = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(Ok(Message::Pong(_)))) =
            tokio::time::timeout_at(deadline, socket.next()).await
        {
            pong = true;
            break;
        }
    }
    assert!(pong, "handler should remain alive after more than 4 MiB");
    server.abort();
    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn peer_close_is_echoed_while_handler_keeps_sending() {
    let spam = WsApi::get("spam-close", "/spam-close").handle(|_| async {
        Ok(Responses::new(Ws::on_upgrade(|mut socket| async move {
            loop {
                if socket
                    .send(WsOut {
                        text: "tick".into(),
                    })
                    .await
                    .is_err()
                {
                    break;
                }
            }
        })))
    });
    let router = Router::new().with(spam);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(ruse_hyper::serve(listener, router));
    let request = format!("ws://{address}/spam-close")
        .into_client_request()
        .unwrap();
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    let first = tokio::time::timeout(Duration::from_secs(2), socket.next())
        .await
        .expect("first frame")
        .unwrap()
        .unwrap();
    assert!(matches!(first, Message::Text(_)));
    socket.send(Message::Close(None)).await.unwrap();
    let mut saw_close = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout_at(deadline, socket.next()).await {
            Ok(Some(Ok(Message::Close(_)))) => {
                saw_close = true;
                break;
            }
            Ok(Some(Ok(_))) => {}
            Ok(Some(Err(_)) | None) | Err(_) => break,
        }
    }
    assert!(saw_close, "expected close echo while handler keeps sending");
    server.abort();
    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
}

#[tokio::test]
async fn slow_reader_receives_buffered_frames_then_peer_close() {
    let received = Arc::new(AtomicUsize::new(0));
    let finished = Arc::new(AtomicBool::new(false));
    let received_route = Arc::clone(&received);
    let finished_route = Arc::clone(&finished);
    let slow = WsApi::get("slow-read", "/slow-read").handle(move |_| {
        let received = Arc::clone(&received_route);
        let finished = Arc::clone(&finished_route);
        async move {
            Ok(Responses::new(Ws::on_upgrade(
                move |mut socket| async move {
                    while let Some(Ok(_message)) = socket.recv().await {
                        received.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    finished.store(true, Ordering::SeqCst);
                },
            )))
        }
    });
    let router = Router::new().with(slow);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(ruse_hyper::serve(listener, router));
    let request = format!("ws://{address}/slow-read")
        .into_client_request()
        .unwrap();
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    for text in ["one", "two"] {
        socket
            .send(Message::text(format!(r#"{{"text":"{text}"}}"#)))
            .await
            .unwrap();
    }
    tokio::time::timeout(Duration::from_secs(2), async {
        while received.load(Ordering::SeqCst) < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("pending message should be delivered");
    socket
        .send(Message::text(r#"{"text":"three"}"#))
        .await
        .unwrap();
    socket.send(Message::Close(None)).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while !finished.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("slow reader should receive all buffered frames before close");
    assert_eq!(received.load(Ordering::SeqCst), 3);
    server.abort();
    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
}

#[tokio::test]
async fn wait_drain_finishes_after_client_closes_with_sleeping_handler() {
    let idle = WsApi::get("wait-sleep", "/wait-sleep").handle(|_| async {
        Ok(Responses::new(Ws::on_upgrade(|socket| async move {
            tokio::time::sleep(Duration::from_secs(60)).await;
            drop(socket);
        })))
    });
    let router = Router::new().with(idle);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (shutdown, signal) = oneshot::channel::<()>();
    let server = tokio::spawn(
        ruse_hyper::serve(listener, router)
            .graceful_shutdown(async {
                let _ = signal.await;
            })
            .drain_options(
                DrainOptions::new()
                    .upgrades(UpgradeDrain::Wait)
                    .upgrade_close_grace(Duration::from_millis(100)),
            ),
    );
    let request = format!("ws://{address}/wait-sleep")
        .into_client_request()
        .unwrap();
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    shutdown.send(()).unwrap();
    socket.send(Message::Close(None)).await.unwrap();
    drop(socket);
    tokio::time::timeout(Duration::from_secs(2), server)
        .await
        .expect("Wait drain should finish once the client connection closes")
        .unwrap()
        .unwrap();
}
