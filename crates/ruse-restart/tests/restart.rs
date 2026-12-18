//! Supervisor/worker integration tests over real TCP connections.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use futures_util::{SinkExt, StreamExt};
use ruse::{Endpoint, Input, Request, Responses, Router, WebSocket, response};
use ruse_restart::{Config, RestartError, Supervisor, serve_with};
use serde::{Deserialize, Serialize};
use specta::Type;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpStream, ToSocketAddrs},
    sync::watch,
    time::{sleep, timeout},
};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("ruse-restart-test-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Serialize, Type)]
struct Version {
    version: String,
}

type VersionApi = Endpoint<Input, (response::Ok<Version>,)>;

fn version_router(version: &'static str) -> Router {
    let version = version.to_owned();
    Router::new().with(VersionApi::get("version", "/version").handle(
        move |_request: Request<Input>| {
            let version = version.clone();
            async move { Ok(Responses::new(Version { version })) }
        },
    ))
}

fn slow_router(version: &'static str) -> (Router, Arc<AtomicBool>, watch::Sender<bool>) {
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
                Ok(Responses::new(Version {
                    version: version.to_owned(),
                }))
            }
        }
    };
    let router = version_router(version).with(VersionApi::get("slow", "/slow").handle(handler));
    (router, started, release_tx)
}

async fn connect<A: ToSocketAddrs>(address: A) -> BufReader<TcpStream> {
    BufReader::new(TcpStream::connect(address).await.unwrap())
}

async fn read_response(reader: &mut BufReader<TcpStream>) -> std::io::Result<String> {
    let mut headers = String::new();
    loop {
        let mut line = String::new();
        let read = timeout(Duration::from_secs(5), reader.read_line(&mut line))
            .await
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "headers"))??;
        if read == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                format!("closed before response: {headers:?}"),
            ));
        }
        headers.push_str(&line);
        if line == "\r\n" {
            break;
        }
    }
    let length = headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    let mut body = vec![0u8; length];
    timeout(Duration::from_secs(5), reader.read_exact(&mut body))
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "body"))??;
    Ok(format!("{headers}{}", String::from_utf8_lossy(&body)))
}

async fn get(address: std::net::SocketAddr, path: &str) -> std::io::Result<String> {
    let mut stream = TcpStream::connect(address).await?;
    stream
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").as_bytes(),
        )
        .await?;
    let mut reader = BufReader::new(stream);
    read_response(&mut reader).await
}

async fn try_version(address: std::net::SocketAddr, version: &str) -> bool {
    let Ok(Ok(response)) = timeout(Duration::from_millis(500), get(address, "/version")).await
    else {
        return false;
    };
    response.contains(&format!(r#"{{"version":"{version}"}}"#))
}

async fn wait_version(address: std::net::SocketAddr, version: &str) {
    timeout(Duration::from_secs(5), async {
        loop {
            if try_version(address, version).await {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("version {version} did not become active"));
}

async fn wait_flag(flag: &AtomicBool) {
    timeout(Duration::from_secs(5), async {
        while !flag.load(Ordering::SeqCst) {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("flag was set");
}

#[derive(Deserialize, Type)]
struct Shout {
    text: String,
}

#[derive(Serialize, Type)]
struct Echo {
    text: String,
}

type Chat = WebSocket<Shout, Echo>;
type ChatApi = Endpoint<Input, (response::SwitchingProtocols<Chat>,)>;

fn chat_router(version: &'static str, prefix: &'static str) -> Router {
    let prefix = prefix.to_owned();
    version_router(version).with(ChatApi::get("chat", "/chat").handle(move |_| {
        let prefix = prefix.clone();
        async move {
            Ok(Responses::new(Chat::on_upgrade(
                move |mut socket| async move {
                    while let Some(Ok(shout)) = socket.recv().await {
                        let reply = Echo {
                            text: format!("{prefix}{}", shout.text),
                        };
                        if socket.send(reply).await.is_err() {
                            break;
                        }
                    }
                },
            )))
        }
    }))
}

async fn connect_ws(
    address: std::net::SocketAddr,
) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>> {
    let request = format!("ws://{address}/chat")
        .into_client_request()
        .unwrap();
    tokio_tungstenite::connect_async(request).await.unwrap().0
}

async fn start_supervisor(
    config: Config,
) -> (
    std::net::SocketAddr,
    tokio::task::JoinHandle<Result<(), RestartError>>,
) {
    let supervisor = Supervisor::bind_with("127.0.0.1:0", config).await.unwrap();
    let address = supervisor.local_addr();
    let task = tokio::spawn(supervisor.run());
    (address, task)
}

#[tokio::test]
async fn falls_back_to_old_worker_when_new_worker_crashes_during_handoff() {
    let dir = TestDir::new();
    let config = Config::new()
        .state_dir(dir.path())
        .drain_timeout(Duration::from_secs(10))
        .handoff_delay(Duration::from_millis(400));
    let (address, supervisor) = start_supervisor(config.clone()).await;

    let mut old_worker = tokio::spawn(serve_with(address, version_router("old"), config.clone()));
    wait_version(address, "old").await;

    let new_worker = tokio::spawn(serve_with(address, version_router("new"), config.clone()));
    wait_version(address, "new").await;
    let response = get(address, "/version").await.unwrap();
    assert!(response.contains(r#"{"version":"new"}"#), "{response}");

    // Simulate the new process crashing before the handoff commits.
    new_worker.abort();
    let _ = new_worker.await;

    wait_version(address, "old").await;
    assert!(!old_worker.is_finished());
    let response = get(address, "/version").await.unwrap();
    assert!(response.contains(r#"{"version":"old"}"#), "{response}");

    let next_worker = tokio::spawn(serve_with(address, version_router("next"), config.clone()));
    wait_version(address, "next").await;

    // The old worker is retired after the handoff delay without waiting for
    // the 10s drain timeout, and the replacement serves connections.
    timeout(Duration::from_secs(3), &mut old_worker)
        .await
        .expect("old worker is removed after the handoff")
        .unwrap()
        .unwrap();
    let response = get(address, "/version").await.unwrap();
    assert!(response.contains(r#"{"version":"next"}"#), "{response}");

    supervisor.abort();
    let _ = supervisor.await;
    next_worker.abort();
    let _ = next_worker.await;
}

#[tokio::test]
async fn failed_new_worker_before_registration_keeps_old_worker_serving() {
    let dir = TestDir::new();
    let config = Config::new()
        .state_dir(dir.path())
        .handoff_delay(Duration::from_millis(30));
    let (address, supervisor) = start_supervisor(config.clone()).await;

    let old_worker = tokio::spawn(serve_with(address, version_router("old"), config.clone()));
    wait_version(address, "old").await;

    let invalid = Router::new()
        .with(VersionApi::get("one", "/same").handle(|_| async {
            Ok(Responses::new(Version {
                version: "one".into(),
            }))
        }))
        .with(VersionApi::get("two", "/same").handle(|_| async {
            Ok(Responses::new(Version {
                version: "two".into(),
            }))
        }));
    let error = serve_with(address, invalid, config).await.unwrap_err();
    assert!(matches!(error, RestartError::Validation(_)), "{error}");

    let response = get(address, "/version").await.unwrap();
    assert!(response.contains(r#"{"version":"old"}"#), "{response}");
    assert!(!old_worker.is_finished());

    supervisor.abort();
    let _ = supervisor.await;
    old_worker.abort();
    let _ = old_worker.await;
}

#[tokio::test]
async fn websocket_drain_immediate_closes_after_drain_begins() {
    let dir = TestDir::new();
    let config = Config::new()
        .state_dir(dir.path())
        .handoff_delay(Duration::from_millis(200))
        .drain_timeout(Duration::from_secs(5))
        .websocket_drain(ruse_restart::WebSocketDrain::Immediate);
    let (address, supervisor) = start_supervisor(config.clone()).await;

    let mut old_worker = tokio::spawn(serve_with(
        address,
        chat_router("old", "old:"),
        config.clone(),
    ));
    wait_version(address, "old").await;
    let mut old_socket = connect_ws(address).await;
    old_socket
        .send(Message::text(r#"{"text":"one"}"#))
        .await
        .unwrap();
    assert_eq!(
        old_socket.next().await.unwrap().unwrap(),
        Message::text(r#"{"text":"old:one"}"#)
    );

    let new_worker = tokio::spawn(serve_with(
        address,
        chat_router("new", "new:"),
        config.clone(),
    ));
    wait_version(address, "new").await;

    // Still on standby during the handoff delay, so the socket is not dropped
    // immediately when the new worker becomes active.
    old_socket
        .send(Message::text(r#"{"text":"two"}"#))
        .await
        .unwrap();
    assert_eq!(
        old_socket.next().await.unwrap().unwrap(),
        Message::text(r#"{"text":"old:two"}"#)
    );

    timeout(Duration::from_secs(5), &mut old_worker)
        .await
        .expect("old worker exits after immediate websocket drain")
        .unwrap()
        .unwrap();
    drop(old_socket);

    supervisor.abort();
    let _ = supervisor.await;
    new_worker.abort();
    let _ = new_worker.await;
}

#[tokio::test]
async fn websocket_drain_timeout_holds_socket_then_closes_it() {
    let dir = TestDir::new();
    let config = Config::new()
        .state_dir(dir.path())
        .handoff_delay(Duration::from_millis(20))
        .drain_timeout(Duration::from_secs(5))
        .websocket_drain(ruse_restart::WebSocketDrain::Timeout(
            Duration::from_millis(300),
        ));
    let (address, supervisor) = start_supervisor(config.clone()).await;

    let mut old_worker = tokio::spawn(serve_with(
        address,
        chat_router("old", "old:"),
        config.clone(),
    ));
    wait_version(address, "old").await;
    let mut old_socket = connect_ws(address).await;
    old_socket
        .send(Message::text(r#"{"text":"one"}"#))
        .await
        .unwrap();
    assert_eq!(
        old_socket.next().await.unwrap().unwrap(),
        Message::text(r#"{"text":"old:one"}"#)
    );

    let new_worker = tokio::spawn(serve_with(
        address,
        chat_router("new", "new:"),
        config.clone(),
    ));
    wait_version(address, "new").await;

    // The WebSocket is still held after the handoff delay starts draining.
    sleep(Duration::from_millis(80)).await;
    old_socket
        .send(Message::text(r#"{"text":"two"}"#))
        .await
        .unwrap();
    assert_eq!(
        old_socket.next().await.unwrap().unwrap(),
        Message::text(r#"{"text":"old:two"}"#)
    );

    timeout(Duration::from_secs(5), &mut old_worker)
        .await
        .expect("old worker exits after websocket drain timeout")
        .unwrap()
        .unwrap();
    drop(old_socket);

    supervisor.abort();
    let _ = supervisor.await;
    new_worker.abort();
    let _ = new_worker.await;
}

#[tokio::test]
async fn websocket_drain_until_closed_keeps_old_worker_alive() {
    let dir = TestDir::new();
    let config = Config::new()
        .state_dir(dir.path())
        .handoff_delay(Duration::from_millis(20))
        .drain_timeout(Duration::from_millis(100))
        .websocket_drain(ruse_restart::WebSocketDrain::UntilClosed);
    let (address, supervisor) = start_supervisor(config.clone()).await;

    let mut old_worker = tokio::spawn(serve_with(
        address,
        chat_router("old", "old:"),
        config.clone(),
    ));
    wait_version(address, "old").await;
    let mut old_socket = connect_ws(address).await;
    old_socket
        .send(Message::text(r#"{"text":"one"}"#))
        .await
        .unwrap();
    assert_eq!(
        old_socket.next().await.unwrap().unwrap(),
        Message::text(r#"{"text":"old:one"}"#)
    );

    let new_worker = tokio::spawn(serve_with(
        address,
        chat_router("new", "new:"),
        config.clone(),
    ));
    wait_version(address, "new").await;

    // Stay alive well past the supervisor's drain timeout while the client is
    // connected, and keep serving the old socket.
    sleep(Duration::from_millis(400)).await;
    assert!(!old_worker.is_finished());
    old_socket
        .send(Message::text(r#"{"text":"two"}"#))
        .await
        .unwrap();
    assert_eq!(
        old_socket.next().await.unwrap().unwrap(),
        Message::text(r#"{"text":"old:two"}"#)
    );

    old_socket.close(None).await.unwrap();
    drop(old_socket);
    timeout(Duration::from_secs(5), &mut old_worker)
        .await
        .expect("old worker exits after the last websocket disconnects")
        .unwrap()
        .unwrap();

    supervisor.abort();
    let _ = supervisor.await;
    new_worker.abort();
    let _ = new_worker.await;
}

#[tokio::test]
async fn default_websocket_drain_keeps_socket_then_closes_at_drain_timeout() {
    let dir = TestDir::new();
    let config = Config::new()
        .state_dir(dir.path())
        .handoff_delay(Duration::from_millis(20))
        .drain_timeout(Duration::from_millis(400));
    let (address, supervisor) = start_supervisor(config.clone()).await;

    let mut old_worker = tokio::spawn(serve_with(
        address,
        chat_router("old", "old:"),
        config.clone(),
    ));
    wait_version(address, "old").await;
    let mut old_socket = connect_ws(address).await;
    old_socket
        .send(Message::text(r#"{"text":"one"}"#))
        .await
        .unwrap();
    assert_eq!(
        old_socket.next().await.unwrap().unwrap(),
        Message::text(r#"{"text":"old:one"}"#)
    );

    let new_worker = tokio::spawn(serve_with(
        address,
        chat_router("new", "new:"),
        config.clone(),
    ));
    wait_version(address, "new").await;

    // Not dropped immediately when the new worker takes over.
    old_socket
        .send(Message::text(r#"{"text":"two"}"#))
        .await
        .unwrap();
    assert_eq!(
        old_socket.next().await.unwrap().unwrap(),
        Message::text(r#"{"text":"old:two"}"#)
    );

    timeout(Duration::from_secs(5), &mut old_worker)
        .await
        .expect("old worker exits at the drain timeout")
        .unwrap()
        .unwrap();
    let read = timeout(Duration::from_secs(5), old_socket.next())
        .await
        .expect("old websocket closes at the drain timeout");
    match read {
        None | Some(Err(_) | Ok(Message::Close(_))) => {}
        Some(Ok(other)) => panic!("expected close, got {other:?}"),
    }

    supervisor.abort();
    let _ = supervisor.await;
    new_worker.abort();
    let _ = new_worker.await;
}

#[tokio::test]
async fn existing_websocket_stays_on_old_worker_until_it_closes() {
    let dir = TestDir::new();
    let config = Config::new()
        .state_dir(dir.path())
        .drain_timeout(Duration::from_secs(5))
        .handoff_delay(Duration::from_millis(30));
    let (address, supervisor) = start_supervisor(config.clone()).await;

    let mut old_worker = tokio::spawn(serve_with(
        address,
        chat_router("old", "old:"),
        config.clone(),
    ));
    wait_version(address, "old").await;

    let mut old_socket = connect_ws(address).await;
    old_socket
        .send(Message::text(r#"{"text":"one"}"#))
        .await
        .unwrap();
    let reply = old_socket.next().await.unwrap().unwrap();
    assert_eq!(reply, Message::text(r#"{"text":"old:one"}"#));

    let new_worker = tokio::spawn(serve_with(
        address,
        chat_router("new", "new:"),
        config.clone(),
    ));
    wait_version(address, "new").await;

    // The upgraded socket stays on the old worker while it drains.
    old_socket
        .send(Message::text(r#"{"text":"two"}"#))
        .await
        .unwrap();
    let reply = old_socket.next().await.unwrap().unwrap();
    assert_eq!(reply, Message::text(r#"{"text":"old:two"}"#));
    assert!(!old_worker.is_finished());

    let mut new_socket = connect_ws(address).await;
    new_socket
        .send(Message::text(r#"{"text":"three"}"#))
        .await
        .unwrap();
    let reply = new_socket.next().await.unwrap().unwrap();
    assert_eq!(reply, Message::text(r#"{"text":"new:three"}"#));

    old_socket.close(None).await.unwrap();
    drop(old_socket);
    timeout(Duration::from_secs(5), &mut old_worker)
        .await
        .expect("old worker exits after its websocket closes")
        .unwrap()
        .unwrap();

    new_socket.close(None).await.unwrap();
    supervisor.abort();
    let _ = supervisor.await;
    new_worker.abort();
    let _ = new_worker.await;
}

#[tokio::test]
async fn returns_503_without_a_worker_and_routes_once_one_registers() {
    let dir = TestDir::new();
    let config = Config::new()
        .state_dir(dir.path())
        .handoff_delay(Duration::from_millis(30));
    let (address, supervisor) = start_supervisor(config.clone()).await;

    let response = get(address, "/version").await.unwrap();
    assert!(response.starts_with("HTTP/1.1 503"), "{response}");

    let worker = tokio::spawn(serve_with(address, version_router("one"), config));
    wait_version(address, "one").await;
    let response = get(address, "/version").await.unwrap();
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    assert!(response.contains(r#"{"version":"one"}"#), "{response}");

    supervisor.abort();
    let _ = supervisor.await;
    timeout(Duration::from_secs(5), worker)
        .await
        .expect("worker exits when the supervisor stops")
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn handoff_routes_new_connections_and_drains_old_ones() {
    let dir = TestDir::new();
    let config = Config::new()
        .state_dir(dir.path())
        .drain_timeout(Duration::from_secs(2))
        .handoff_delay(Duration::from_millis(30));
    let (address, supervisor) = start_supervisor(config.clone()).await;

    let (old_router, slow_started, release) = slow_router("old");
    let mut old_worker = tokio::spawn(serve_with(address, old_router, config.clone()));
    wait_version(address, "old").await;

    // A request already in progress on the old worker.
    let mut in_flight = connect(address).await;
    in_flight
        .get_mut()
        .write_all(b"GET /slow HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .unwrap();
    wait_flag(&slow_started).await;

    // An idle keep-alive connection on the old worker.
    let mut idle = connect(address).await;
    idle.get_mut()
        .write_all(b"GET /version HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .unwrap();
    let response = read_response(&mut idle).await.unwrap();
    assert!(response.contains(r#"{"version":"old"}"#), "{response}");
    assert!(
        !response.to_ascii_lowercase().contains("connection: close"),
        "{response}"
    );

    // Starting a new worker takes over new connections atomically.
    let mut new_worker = tokio::spawn(serve_with(address, version_router("new"), config.clone()));
    wait_version(address, "new").await;
    let response = get(address, "/version").await.unwrap();
    assert!(response.contains(r#"{"version":"new"}"#), "{response}");

    // Idle keep-alive connections to the old worker close during drain.
    let mut byte = [0u8; 1];
    let read = timeout(Duration::from_secs(5), idle.read(&mut byte))
        .await
        .expect("old idle connection closes")
        .unwrap();
    assert_eq!(read, 0);

    // The in-flight old request finishes completely, then its connection closes.
    release.send_replace(true);
    let response = read_response(&mut in_flight).await.unwrap();
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    assert!(response.contains(r#"{"version":"old"}"#), "{response}");
    let read = timeout(Duration::from_secs(5), in_flight.read(&mut byte))
        .await
        .expect("old in-flight connection closes after response")
        .unwrap();
    assert_eq!(read, 0);

    timeout(Duration::from_secs(5), &mut old_worker)
        .await
        .expect("old worker drains and exits")
        .unwrap()
        .unwrap();

    // Another restart drains the previous new worker too.
    let third_worker = tokio::spawn(serve_with(address, version_router("third"), config.clone()));
    wait_version(address, "third").await;
    timeout(Duration::from_secs(5), &mut new_worker)
        .await
        .expect("second worker drains and exits")
        .unwrap()
        .unwrap();
    let response = get(address, "/version").await.unwrap();
    assert!(response.contains(r#"{"version":"third"}"#), "{response}");

    supervisor.abort();
    let _ = supervisor.await;
    third_worker.abort();
    let _ = third_worker.await;
}

#[tokio::test]
async fn drain_timeout_closes_stuck_connections_and_retires_the_worker() {
    let dir = TestDir::new();
    let config = Config::new()
        .state_dir(dir.path())
        .drain_timeout(Duration::from_millis(100))
        .handoff_delay(Duration::from_millis(30));
    let (address, supervisor) = start_supervisor(config.clone()).await;

    let (old_router, slow_started, _never_released) = slow_router("old");
    let mut old_worker = tokio::spawn(serve_with(address, old_router, config.clone()));
    wait_version(address, "old").await;

    let mut stuck = connect(address).await;
    stuck
        .get_mut()
        .write_all(b"GET /slow HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .unwrap();
    wait_flag(&slow_started).await;

    let new_worker = tokio::spawn(serve_with(address, version_router("new"), config.clone()));
    wait_version(address, "new").await;

    timeout(Duration::from_secs(5), &mut old_worker)
        .await
        .expect("old worker exits after the drain timeout")
        .unwrap()
        .unwrap();

    let mut byte = [0u8; 1];
    let read = timeout(Duration::from_secs(5), stuck.read(&mut byte))
        .await
        .expect("stuck connection is closed at the drain timeout");
    match read {
        Ok(0) | Err(_) => {}
        Ok(_) => panic!("expected the stuck connection to close"),
    }

    let response = get(address, "/version").await.unwrap();
    assert!(response.contains(r#"{"version":"new"}"#), "{response}");

    supervisor.abort();
    let _ = supervisor.await;
    new_worker.abort();
    let _ = new_worker.await;
}

#[tokio::test]
async fn reports_missing_supervisor_and_invalid_routers() {
    let dir = TestDir::new();
    let config = Config::new().state_dir(dir.path());
    let address: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();
    let error = serve_with(address, version_router("unused"), config.clone())
        .await
        .unwrap_err();
    assert!(
        matches!(error, RestartError::NoSupervisor { .. }),
        "{error}"
    );

    let invalid = Router::new()
        .with(VersionApi::get("one", "/same").handle(|_| async {
            Ok(Responses::new(Version {
                version: "one".into(),
            }))
        }))
        .with(VersionApi::get("two", "/same").handle(|_| async {
            Ok(Responses::new(Version {
                version: "two".into(),
            }))
        }));
    let error = serve_with(address, invalid, config).await.unwrap_err();
    assert!(matches!(error, RestartError::Validation(_)), "{error}");
}
