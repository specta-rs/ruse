//! Direct listener handoff tests over real TCP connections.

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use futures_util::{SinkExt, StreamExt};
use ruse::{Endpoint, Input, Request, Responses, Router, WebSocket, response};
use ruse_hyper::ServeError;
use ruse_restart::{DrainOptions, RestartError, UpgradeDrain};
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
        // Keep the path short: Unix socket paths have a small size limit.
        let path = std::env::temp_dir().join(format!("rr-{}-{id}", std::process::id()));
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

#[derive(Clone)]
struct Config {
    state_dir: Option<PathBuf>,
    handoff_delay: Option<Duration>,
    drain_timeout: Option<Duration>,
    websocket_drain: Option<UpgradeDrain>,
    websocket_close_grace: Option<Duration>,
}

impl Config {
    fn new() -> Self {
        Self {
            state_dir: None,
            handoff_delay: None,
            drain_timeout: None,
            websocket_drain: None,
            websocket_close_grace: None,
        }
    }

    fn state_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.state_dir = Some(path.into());
        self
    }

    fn handoff_delay(mut self, delay: Duration) -> Self {
        self.handoff_delay = Some(delay);
        self
    }

    fn drain_timeout(mut self, timeout: Duration) -> Self {
        self.drain_timeout = Some(timeout);
        self
    }

    fn websocket_drain(mut self, drain: UpgradeDrain) -> Self {
        self.websocket_drain = Some(drain);
        self
    }
}

fn server<A>(address: A, router: Router, config: Config) -> ruse_hyper::Serve
where
    A: std::net::ToSocketAddrs + Send + 'static,
{
    let drain_timeout = config.drain_timeout.unwrap_or(Duration::from_secs(30));
    let upgrades = config
        .websocket_drain
        .unwrap_or(UpgradeDrain::Timeout(drain_timeout));
    let mut options = DrainOptions::new()
        .upgrades(upgrades)
        .connection_timeout(drain_timeout);
    if let Some(grace) = config.websocket_close_grace {
        options = options.upgrade_close_grace(grace);
    }
    let mut handoff = ruse_restart::handoff(address);
    if let Some(state_dir) = config.state_dir {
        handoff = handoff.state_dir(state_dir);
    }
    if let Some(delay) = config.handoff_delay {
        handoff = handoff.handoff_delay(delay);
    }
    ruse_hyper::serve(handoff, router).drain_options(options)
}

fn restart_error(error: &ServeError) -> Option<&RestartError> {
    match error {
        ServeError::Io(error) => error.get_ref()?.downcast_ref::<RestartError>(),
        ServeError::Validation(_) => None,
    }
}

fn free_address() -> SocketAddr {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap()
}

#[derive(Serialize, Type)]
struct Version {
    version: String,
}

type VersionApi = Endpoint<Input, (response::Ok<Version>,)>;

fn version_router(version: impl Into<String>) -> Router {
    let version = version.into();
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
    address: SocketAddr,
) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>> {
    let request = format!("ws://{address}/chat")
        .into_client_request()
        .unwrap();
    tokio_tungstenite::connect_async(request).await.unwrap().0
}

async fn assert_ws_close(
    socket: &mut tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>,
) {
    let message = timeout(Duration::from_secs(2), socket.next())
        .await
        .expect("websocket close frame")
        .expect("websocket still open")
        .expect("valid websocket frame");
    assert!(
        matches!(message, Message::Close(_)),
        "expected close frame, got {message:?}"
    );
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

async fn get(address: SocketAddr, path: &str) -> std::io::Result<String> {
    let mut stream = TcpStream::connect(address).await?;
    stream
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").as_bytes(),
        )
        .await?;
    let mut reader = BufReader::new(stream);
    read_response(&mut reader).await
}

async fn try_version(address: SocketAddr, version: &str) -> bool {
    let Ok(Ok(response)) = timeout(Duration::from_millis(500), get(address, "/version")).await
    else {
        return false;
    };
    response.contains(&format!(r#"{{"version":"{version}"}}"#))
}

async fn wait_version(address: SocketAddr, version: &str) {
    timeout(Duration::from_secs(10), async {
        loop {
            if try_version(address, version).await {
                break;
            }
            sleep(Duration::from_millis(10)).await;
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

#[tokio::test]
async fn starts_and_serves_without_any_existing_process() {
    let dir = TestDir::new();
    let config = Config::new().state_dir(dir.path());
    let address = free_address();
    let worker = tokio::spawn(server(address, version_router("one"), config));
    wait_version(address, "one").await;
    let response = get(address, "/version").await.unwrap();
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    assert!(response.contains(r#"{"version":"one"}"#), "{response}\n");
    worker.abort();
    let _ = worker.await;
}

#[tokio::test]
async fn handoff_routes_new_connections_and_drains_old_ones() {
    let dir = TestDir::new();
    let config = Config::new()
        .state_dir(dir.path())
        .handoff_delay(Duration::from_millis(30))
        .drain_timeout(Duration::from_secs(2));
    let address = free_address();

    let (old_router, slow_started, release) = slow_router("old");
    let mut old_worker = tokio::spawn(server(address, old_router, config.clone()));
    wait_version(address, "old").await;

    let mut in_flight = connect(address).await;
    in_flight
        .get_mut()
        .write_all(b"GET /slow HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .unwrap();
    wait_flag(&slow_started).await;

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

    let new_worker = tokio::spawn(server(address, version_router("new"), config.clone()));

    // Once the idle connection closes, the old process has started draining.
    let mut byte = [0u8; 1];
    let read = timeout(Duration::from_secs(5), idle.read(&mut byte))
        .await
        .expect("old idle connection closes")
        .unwrap();
    assert_eq!(read, 0);

    let response = get(address, "/version").await.unwrap();
    assert!(response.contains(r#"{"version":"new"}"#), "{response}");

    release.send_replace(true);
    let response = read_response(&mut in_flight).await.unwrap();
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    assert!(response.contains(r#"{"version":"old"}"#), "{response}");
    let read = timeout(Duration::from_secs(5), in_flight.read(&mut byte))
        .await
        .expect("old in-flight connection closes after its response")
        .unwrap();
    assert_eq!(read, 0);

    timeout(Duration::from_secs(5), &mut old_worker)
        .await
        .expect("old process exits after draining")
        .unwrap()
        .unwrap();

    // Replacing the second process removes it too.
    let third_worker = tokio::spawn(server(address, version_router("third"), config));
    wait_version(address, "third").await;
    timeout(Duration::from_secs(5), new_worker)
        .await
        .expect("second process exits after being replaced")
        .unwrap()
        .unwrap();
    let response = get(address, "/version").await.unwrap();
    assert!(response.contains(r#"{"version":"third"}"#), "{response}");

    third_worker.abort();
    let _ = third_worker.await;
}

#[tokio::test]
async fn falls_back_to_old_process_when_new_process_crashes_during_handoff() {
    let dir = TestDir::new();
    let config = Config::new()
        .state_dir(dir.path())
        .handoff_delay(Duration::from_millis(800))
        .drain_timeout(Duration::from_secs(5));
    let address = free_address();

    let mut old_worker = tokio::spawn(server(address, version_router("old"), config.clone()));
    wait_version(address, "old").await;

    let new_worker = tokio::spawn(server(address, version_router("new"), config.clone()));
    wait_version(address, "new").await;

    // Simulate the new process crashing before the handoff commits.
    new_worker.abort();
    let _ = new_worker.await;

    wait_version(address, "old").await;
    assert!(!old_worker.is_finished());
    let response = get(address, "/version").await.unwrap();
    assert!(response.contains(r#"{"version":"old"}"#), "{response}");

    let next_worker = tokio::spawn(server(address, version_router("next"), config));
    wait_version(address, "next").await;
    timeout(Duration::from_secs(5), &mut old_worker)
        .await
        .expect("old process exits after the next handoff")
        .unwrap()
        .unwrap();
    let response = get(address, "/version").await.unwrap();
    assert!(response.contains(r#"{"version":"next"}"#), "{response}");

    next_worker.abort();
    let _ = next_worker.await;
}

#[tokio::test]
async fn failed_new_process_before_registration_keeps_old_process_serving() {
    let dir = TestDir::new();
    let config = Config::new()
        .state_dir(dir.path())
        .handoff_delay(Duration::from_millis(30));
    let address = free_address();

    let old_worker = tokio::spawn(server(address, version_router("old"), config.clone()));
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
    let error = server(address, invalid, config).await.unwrap_err();
    assert!(matches!(error, ServeError::Validation(_)), "{error}");

    let response = get(address, "/version").await.unwrap();
    assert!(response.contains(r#"{"version":"old"}"#), "{response}");
    assert!(!old_worker.is_finished());

    old_worker.abort();
    let _ = old_worker.await;
}

#[tokio::test]
async fn drain_timeout_force_closes_stuck_and_idle_http_connections() {
    let dir = TestDir::new();
    let config = Config::new()
        .state_dir(dir.path())
        .handoff_delay(Duration::from_millis(30))
        .drain_timeout(Duration::from_millis(150));
    let address = free_address();

    let (old_router, slow_started, _never_released) = slow_router("old");
    let mut old_worker = tokio::spawn(server(address, old_router, config.clone()));
    wait_version(address, "old").await;

    // An idle accepted connection that never sends a request.
    let mut idle = TcpStream::connect(address).await.unwrap();
    tokio::task::yield_now().await;

    let mut stuck = connect(address).await;
    stuck
        .get_mut()
        .write_all(b"GET /slow HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .unwrap();
    wait_flag(&slow_started).await;

    let new_worker = tokio::spawn(server(address, version_router("new"), config));

    timeout(Duration::from_secs(5), &mut old_worker)
        .await
        .expect("old process exits after the drain timeout")
        .unwrap()
        .unwrap();

    let mut byte = [0u8; 1];
    let read = timeout(Duration::from_secs(5), stuck.read(&mut byte))
        .await
        .expect("stuck request closes");
    match read {
        Ok(0) | Err(_) => {}
        Ok(_) => panic!("expected stuck request to close"),
    }
    let read = timeout(Duration::from_secs(5), idle.read(&mut byte))
        .await
        .expect("idle connection closes");
    match read {
        Ok(0) | Err(_) => {}
        Ok(_) => panic!("expected idle connection to close"),
    }

    let response = get(address, "/version").await.unwrap();
    assert!(response.contains(r#"{"version":"new"}"#), "{response}");

    new_worker.abort();
    let _ = new_worker.await;
}

#[tokio::test]
async fn websocket_drain_immediate_holds_through_handoff_then_closes() {
    let dir = TestDir::new();
    let config = Config::new()
        .state_dir(dir.path())
        .handoff_delay(Duration::from_millis(800))
        .drain_timeout(Duration::from_secs(5))
        .websocket_drain(UpgradeDrain::Immediate);
    let address = free_address();

    let mut old_worker = tokio::spawn(server(address, chat_router("old", "old:"), config.clone()));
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

    let new_worker = tokio::spawn(server(address, chat_router("new", "new:"), config));
    wait_version(address, "new").await;

    // Still in the handoff delay, so it is not dropped immediately.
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
        .expect("old process exits after immediate websocket drain")
        .unwrap()
        .unwrap();
    assert_ws_close(&mut old_socket).await;
    drop(old_socket);
    let response = get(address, "/version").await.unwrap();
    assert!(response.contains(r#"{"version":"new"}"#), "{response}");

    new_worker.abort();
    let _ = new_worker.await;
}

#[tokio::test]
async fn websocket_drain_timeout_holds_socket_then_closes_it() {
    let dir = TestDir::new();
    let config = Config::new()
        .state_dir(dir.path())
        .handoff_delay(Duration::from_millis(30))
        .drain_timeout(Duration::from_secs(5))
        .websocket_drain(UpgradeDrain::Timeout(Duration::from_millis(300)));
    let address = free_address();

    let mut old_worker = tokio::spawn(server(address, chat_router("old", "old:"), config.clone()));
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

    let new_worker = tokio::spawn(server(address, chat_router("new", "new:"), config));
    wait_version(address, "new").await;

    sleep(Duration::from_millis(100)).await;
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
        .expect("old process exits after websocket timeout")
        .unwrap()
        .unwrap();
    assert_ws_close(&mut old_socket).await;
    drop(old_socket);

    new_worker.abort();
    let _ = new_worker.await;
}

#[tokio::test]
async fn websocket_drain_until_closed_keeps_process_but_closes_idle_http() {
    let dir = TestDir::new();
    let config = Config::new()
        .state_dir(dir.path())
        .handoff_delay(Duration::from_millis(30))
        .drain_timeout(Duration::from_millis(150))
        .websocket_drain(UpgradeDrain::Wait);
    let address = free_address();

    let mut old_worker = tokio::spawn(server(address, chat_router("old", "old:"), config.clone()));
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

    let mut idle = TcpStream::connect(address).await.unwrap();
    tokio::task::yield_now().await;

    let new_worker = tokio::spawn(server(address, chat_router("new", "new:"), config));
    wait_version(address, "new").await;

    // Past the non-WebSocket drain timeout: the idle HTTP connection is
    // closed, but the old process stays alive for the WebSocket.
    sleep(Duration::from_millis(400)).await;
    assert!(!old_worker.is_finished());
    let mut byte = [0u8; 1];
    let read = timeout(Duration::from_secs(5), idle.read(&mut byte))
        .await
        .expect("idle HTTP connection closes");
    match read {
        Ok(0) | Err(_) => {}
        Ok(_) => panic!("expected idle HTTP connection to close"),
    }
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
        .expect("old process exits after the last websocket disconnects")
        .unwrap()
        .unwrap();

    new_worker.abort();
    let _ = new_worker.await;
}

#[tokio::test]
async fn default_websocket_drain_keeps_socket_then_closes_at_drain_timeout() {
    let dir = TestDir::new();
    let config = Config::new()
        .state_dir(dir.path())
        .handoff_delay(Duration::from_millis(30))
        .drain_timeout(Duration::from_secs(1));
    let address = free_address();

    let mut old_worker = tokio::spawn(server(address, chat_router("old", "old:"), config.clone()));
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

    let new_worker = tokio::spawn(server(address, chat_router("new", "new:"), config));
    wait_version(address, "new").await;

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
        .expect("old process exits at the drain timeout")
        .unwrap()
        .unwrap();
    assert_ws_close(&mut old_socket).await;

    new_worker.abort();
    let _ = new_worker.await;
}

#[tokio::test]
async fn reports_invalid_routers() {
    let dir = TestDir::new();
    let config = Config::new().state_dir(dir.path());
    let address = free_address();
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
    let error = server(address, invalid, config).await.unwrap_err();
    assert!(matches!(error, ServeError::Validation(_)), "{error}");
}

#[tokio::test]
async fn concurrent_replacements_are_rejected_without_duplicating_workers() {
    let dir = TestDir::new();
    let config = Config::new()
        .state_dir(dir.path())
        .handoff_delay(Duration::from_millis(800))
        .drain_timeout(Duration::from_secs(2));
    let address = free_address();

    let mut old_worker = tokio::spawn(server(address, version_router("old"), config.clone()));
    wait_version(address, "old").await;

    let mut first = tokio::spawn(server(address, version_router("first"), config.clone()));
    let mut second = tokio::spawn(server(address, version_router("second"), config));

    let (winner, loser_result, winner_handle) = tokio::select! {
        result = &mut first => ("second", result, &mut second),
        result = &mut second => ("first", result, &mut first),
    };
    let loser_error = loser_result.unwrap().unwrap_err();
    assert!(
        matches!(restart_error(&loser_error), Some(RestartError::Protocol(_))),
        "the losing replacement must be rejected as a protocol error: {loser_error}"
    );
    wait_version(address, winner).await;

    timeout(Duration::from_secs(5), &mut old_worker)
        .await
        .expect("old process exits after committed replacement")
        .unwrap()
        .unwrap();
    let response = get(address, "/version").await.unwrap();
    assert!(response.contains(winner), "{response}");

    winner_handle.abort();
    let _ = winner_handle.await;
}

#[cfg(unix)]
#[test]
fn stale_discovery_and_control_socket_are_recovered() {
    use std::{fs, os::unix::fs::PermissionsExt as _};

    let dir = TestDir::new();
    let address = free_address();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (discovery, bytes, socket_path) = runtime.block_on(async {
        let task = tokio::spawn(server(
            address,
            version_router("old"),
            Config::new().state_dir(dir.path()),
        ));
        wait_version(address, "old").await;
        let discovery = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .find(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
            .expect("discovery file was written")
            .path();
        let bytes = fs::read(&discovery).unwrap();
        let socket_path = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .find(|entry| entry.path().extension().is_some_and(|ext| ext == "sock"))
            .map(|entry| entry.path());
        task.abort();
        let _ = task.await;
        (discovery, bytes, socket_path)
    });
    drop(runtime);

    // Recreate a stale discovery file and control socket left by a crash.
    fs::write(&discovery, &bytes).unwrap();
    fs::set_permissions(&discovery, fs::Permissions::from_mode(0o600)).unwrap();
    if let Some(ref path) = socket_path {
        let listener = std::os::unix::net::UnixListener::bind(path).unwrap();
        drop(listener);
    }

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let task = tokio::spawn(server(
            address,
            version_router("new"),
            Config::new().state_dir(dir.path()),
        ));
        wait_version(address, "new").await;
        let response = get(address, "/version").await.unwrap();
        assert!(response.contains(r#"{"version":"new"}"#), "{response}");
        if let Some(old_socket) = socket_path {
            assert!(
                !old_socket.exists(),
                "stale control socket should be removed on startup"
            );
        }
        task.abort();
        let _ = task.await;
    });
    drop(runtime);
}

#[test]
fn child_process_helper() {
    let Ok(address) = std::env::var("RUSE_RESTART_CHILD_ADDRESS") else {
        return;
    };
    let version = std::env::var("RUSE_RESTART_CHILD_VERSION").unwrap();
    let state_dir = PathBuf::from(std::env::var("RUSE_RESTART_CHILD_STATE_DIR").unwrap());
    let handoff_ms: u64 = std::env::var("RUSE_RESTART_CHILD_HANDOFF_MS")
        .unwrap()
        .parse()
        .unwrap();
    let drain_ms: u64 = std::env::var("RUSE_RESTART_CHILD_DRAIN_MS")
        .unwrap()
        .parse()
        .unwrap();
    let config = Config::new()
        .state_dir(state_dir)
        .handoff_delay(Duration::from_millis(handoff_ms))
        .drain_timeout(Duration::from_millis(drain_ms));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime
        .block_on(server(
            address.parse::<SocketAddr>().unwrap(),
            version_router(version),
            config,
        ))
        .unwrap();
}

#[tokio::test]
async fn handoff_works_across_real_child_processes() {
    let dir = TestDir::new();
    let address = free_address();
    let exe = std::env::current_exe().unwrap();

    let spawn_child = |version: &str, handoff_ms: u64, drain_ms: u64| {
        std::process::Command::new(&exe)
            .args(["--exact", "child_process_helper", "--nocapture"])
            .env("RUSE_RESTART_CHILD_ADDRESS", address.to_string())
            .env("RUSE_RESTART_CHILD_VERSION", version)
            .env("RUSE_RESTART_CHILD_STATE_DIR", dir.path())
            .env("RUSE_RESTART_CHILD_HANDOFF_MS", handoff_ms.to_string())
            .env("RUSE_RESTART_CHILD_DRAIN_MS", drain_ms.to_string())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap()
    };

    let mut old = spawn_child("old", 30, 2000);
    wait_version(address, "old").await;
    let mut new = spawn_child("new", 30, 2000);
    wait_version(address, "new").await;
    let old_status = timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || old.wait()),
    )
    .await
    .expect("old child exits")
    .unwrap()
    .unwrap();
    assert!(old_status.success(), "{old_status:?}");
    let response = get(address, "/version").await.unwrap();
    assert!(response.contains(r#"{"version":"new"}"#), "{response}");

    let _ = new.kill();
    let _ = new.wait();
}

#[tokio::test]
async fn new_child_takes_over_when_old_child_dies_during_handoff() {
    let dir = TestDir::new();
    let address = free_address();
    let exe = std::env::current_exe().unwrap();
    let spawn_child = |version: &str, handoff_ms: u64| {
        std::process::Command::new(&exe)
            .args(["--exact", "child_process_helper", "--nocapture"])
            .env("RUSE_RESTART_CHILD_ADDRESS", address.to_string())
            .env("RUSE_RESTART_CHILD_VERSION", version)
            .env("RUSE_RESTART_CHILD_STATE_DIR", dir.path())
            .env("RUSE_RESTART_CHILD_HANDOFF_MS", handoff_ms.to_string())
            .env("RUSE_RESTART_CHILD_DRAIN_MS", "2000")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap()
    };

    let mut old = spawn_child("old", 1000);
    wait_version(address, "old").await;
    let mut new = spawn_child("new", 1000);
    wait_version(address, "new").await;
    old.kill().unwrap();
    let status = timeout(
        Duration::from_secs(5),
        tokio::task::spawn_blocking(move || old.wait()),
    )
    .await
    .expect("old child exits")
    .unwrap()
    .unwrap();
    assert!(!status.success());

    // The replacement should notice the old owner is gone, take ownership,
    // and remain replaceable afterwards.
    let mut final_child = spawn_child("final", 30);
    wait_version(address, "final").await;
    timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || new.wait()),
    )
    .await
    .expect("new child exits after being replaced")
    .unwrap()
    .unwrap();
    let response = get(address, "/version").await.unwrap();
    assert!(response.contains(r#"{"version":"final"}"#), "{response}");

    let _ = final_child.kill();
    let _ = final_child.wait();
}

#[tokio::test]
async fn malformed_or_insecure_discovery_file_returns_state_error() {
    let dir = TestDir::new();
    let address = free_address();
    let mut name = String::new();
    for byte in address.to_string().as_bytes() {
        use std::fmt::Write as _;
        let _ = write!(&mut name, "{byte:02x}");
    }
    name.push_str(".json");
    let discovery = dir.path().join(name);

    std::fs::write(&discovery, b"{not json").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&discovery, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let error = server(
        address,
        version_router("malformed"),
        Config::new().state_dir(dir.path()),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(restart_error(&error), Some(RestartError::State(_))),
        "expected State, got {error}"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::write(&discovery, b"{}").unwrap();
        std::fs::set_permissions(&discovery, std::fs::Permissions::from_mode(0o644)).unwrap();
        let error = server(
            address,
            version_router("insecure"),
            Config::new().state_dir(dir.path()),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(restart_error(&error), Some(RestartError::State(_))),
            "expected State, got {error}"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn too_long_explicit_state_dir_fails_before_creating_it() {
    let root = TestDir::new();
    let state_dir = root.path().join("a".repeat(200));
    assert!(!state_dir.exists());
    let error = server(
        free_address(),
        version_router("too-long"),
        Config::new().state_dir(&state_dir),
    )
    .await
    .unwrap_err();
    let message = error.to_string();
    assert!(message.contains("too long"), "{message}");
    assert!(message.contains(".state_dir(...)"), "{message}");
    assert!(
        message.contains(&state_dir.display().to_string()),
        "{message}"
    );
    assert!(
        !state_dir.exists(),
        "the rejected state directory must not be created"
    );
}

#[tokio::test]
async fn replacement_waits_for_the_old_processes_handoff_delay() {
    let dir = TestDir::new();
    let address = free_address();
    let old_config = Config::new()
        .state_dir(dir.path())
        .handoff_delay(Duration::from_millis(700))
        .drain_timeout(Duration::from_secs(2));
    let mut old_worker = tokio::spawn(server(address, version_router("old-delay"), old_config));
    wait_version(address, "old-delay").await;

    let new_config = Config::new()
        .state_dir(dir.path())
        .handoff_delay(Duration::ZERO)
        .drain_timeout(Duration::from_secs(2));
    let new_worker = tokio::spawn(server(address, version_router("new-fast"), new_config));
    wait_version(address, "new-fast").await;
    timeout(Duration::from_secs(5), &mut old_worker)
        .await
        .expect("old process exits after its configured delay")
        .unwrap()
        .unwrap();
    new_worker.abort();
    let _ = new_worker.await;
}

#[tokio::test]
async fn graceful_shutdown_releases_restart_listener_before_drain_finishes() {
    let dir = TestDir::new();
    let address = free_address();
    let (router, started, release) = slow_router("old-graceful");
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let mut old_worker = tokio::spawn(
        ruse_hyper::serve(
            ruse_restart::handoff(address)
                .state_dir(dir.path())
                .handoff_delay(Duration::from_millis(30)),
            router,
        )
        .graceful_shutdown(async move {
            let _ = shutdown_rx.wait_for(|&value| value).await;
        })
        .drain_options(
            DrainOptions::new()
                .upgrades(UpgradeDrain::Immediate)
                .connection_timeout(Duration::from_secs(5)),
        ),
    );
    wait_version(address, "old-graceful").await;

    let slow = tokio::spawn(get(address, "/slow"));
    wait_flag(&started).await;
    let _ = shutdown_tx.send(true);

    timeout(Duration::from_secs(3), async {
        while try_version(address, "old-graceful").await {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("graceful shutdown must stop accepting new connections immediately");
    assert!(
        !old_worker.is_finished(),
        "old process should still be draining"
    );

    let new_worker = tokio::spawn(server(
        address,
        version_router("new-while-draining"),
        Config::new()
            .state_dir(dir.path())
            .handoff_delay(Duration::from_millis(30)),
    ));
    wait_version(address, "new-while-draining").await;

    let _ = release.send(true);
    let response = slow.await.unwrap().unwrap();
    assert!(response.contains("old-graceful"), "{response}");
    timeout(Duration::from_secs(5), &mut old_worker)
        .await
        .expect("old process exits after draining")
        .unwrap()
        .unwrap();

    let response = get(address, "/version").await.unwrap();
    assert!(response.contains("new-while-draining"), "{response}");
    new_worker.abort();
    let _ = new_worker.await;
}

#[tokio::test]
async fn cancelling_startup_leaves_the_active_process_serving() {
    use std::{
        future::Future as _,
        task::{Context, Poll},
    };

    let dir = TestDir::new();
    let address = free_address();
    let config = Config::new()
        .state_dir(dir.path())
        .handoff_delay(Duration::from_millis(40))
        .drain_timeout(Duration::from_secs(2));
    let mut old_worker = tokio::spawn(server(address, version_router("old"), config.clone()));
    wait_version(address, "old").await;

    {
        let mut future = std::pin::pin!(ruse_hyper::serve(
            ruse_restart::handoff(address).state_dir(dir.path()),
            version_router("cancelled"),
        ));
        let waker = futures_util::task::noop_waker_ref();
        let mut context = Context::from_waker(waker);
        assert!(matches!(future.as_mut().poll(&mut context), Poll::Pending));
    }
    sleep(Duration::from_millis(250)).await;
    assert!(
        try_version(address, "old").await,
        "cancelling startup must leave the old process serving"
    );
    assert!(!old_worker.is_finished());

    let new_worker = tokio::spawn(server(address, version_router("after"), config));
    wait_version(address, "after").await;
    timeout(Duration::from_secs(5), &mut old_worker)
        .await
        .expect("old exits after a later handoff")
        .unwrap()
        .unwrap();
    new_worker.abort();
    let _ = new_worker.await;
}

#[tokio::test]
async fn cancelling_during_handoff_delay_leaves_the_old_process_serving() {
    let dir = TestDir::new();
    let address = free_address();
    let config = Config::new()
        .state_dir(dir.path())
        .handoff_delay(Duration::from_millis(400))
        .drain_timeout(Duration::from_secs(2));
    let mut old_worker = tokio::spawn(server(address, version_router("old-delay"), config.clone()));
    wait_version(address, "old-delay").await;

    let new_worker = tokio::spawn(server(
        address,
        version_router("cancelled-delay"),
        config.clone(),
    ));
    wait_version(address, "cancelled-delay").await;
    new_worker.abort();
    let _ = new_worker.await;

    sleep(Duration::from_millis(600)).await;
    assert!(
        try_version(address, "old-delay").await,
        "old process must stay active when the replacement is cancelled during the handoff delay"
    );
    assert!(!old_worker.is_finished());

    let final_worker = tokio::spawn(server(address, version_router("final-delay"), config));
    wait_version(address, "final-delay").await;
    timeout(Duration::from_secs(5), &mut old_worker)
        .await
        .expect("old process exits after a later handoff")
        .unwrap()
        .unwrap();
    final_worker.abort();
    let _ = final_worker.await;
}
