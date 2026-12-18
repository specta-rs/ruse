//! Graceful shutdown over real TCP connections.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use ruse::{Endpoint, Input, Request, Responses, Result, Router, response};
use serde::Serialize;
use specta::Type;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{oneshot, watch},
};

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
    let server = tokio::spawn(ruse_hyper::serve_with_graceful_shutdown(
        listener,
        Router::new().with(Endpoint::<Input, (response::Ok<Value>,)>::get("ok", "/ok").handle(ok)),
        async {
            let _ = signal.await;
        },
    ));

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
    let server = tokio::spawn(ruse_hyper::serve_with_graceful_shutdown(
        listener,
        router,
        async {
            let _ = signal.await;
        },
    ));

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
        .write_all(b"ow HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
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

    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("server finishes draining")
        .unwrap()
        .unwrap();
}
