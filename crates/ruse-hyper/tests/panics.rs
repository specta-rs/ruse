//! A panicking request doesn't take its shard's other connections down.
//!
//! The server drives up to 32 connections in one task. A panic that escaped
//! the router would unwind out of that task and drop every connection on it.

use std::{convert::Infallible, sync::Arc, time::Duration};

use futures_util::stream;
use ruse::{Body, Endpoint, Input, Request, Responses, Result, Router, response};
use ruse_hyper::serve;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::Notify,
};

type TextApi = Endpoint<Input, (response::Ok<String>,)>;

async fn boom(_request: Request<Input>) -> Result<Responses<(response::Ok<String>,)>> {
    panic!("the handler exploded")
}

fn router(release: Arc<Notify>) -> Router {
    Router::new()
        .with(TextApi::get("boom", "/boom").handle(boom))
        .with(TextApi::get("slow", "/slow").handle(move |_request| {
            let release = Arc::clone(&release);
            async move {
                release.notified().await;
                Ok(Responses::new("slow".to_owned()))
            }
        }))
        .with(TextApi::get("stream", "/stream").handle(|_request| async {
            let mut sent = false;
            let body = Body::from_stream(stream::poll_fn(move |_| {
                assert!(!sent, "the stream exploded");
                sent = true;
                std::task::Poll::Ready(Some(Ok::<_, Infallible>("first chunk")))
            }));
            Ok(Responses::raw(hyper::Response::new(body)))
        }))
}

async fn send(address: std::net::SocketAddr, path: &str) -> TcpStream {
    let mut stream = TcpStream::connect(address).await.unwrap();
    let request = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    stream
}

async fn read(mut stream: TcpStream) -> String {
    let mut response = Vec::new();
    // A connection aborted mid-body may end in a reset rather than EOF.
    let _ = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut response))
        .await
        .expect("the server answered");
    String::from_utf8_lossy(&response).into_owned()
}

// A current-thread runtime has one worker, so every connection shares one
// shard.
#[tokio::test(flavor = "current_thread")]
async fn a_panicking_handler_leaves_the_shards_other_connections_alone() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let release = Arc::new(Notify::new());
    let server = tokio::spawn(serve(listener, router(Arc::clone(&release))));

    // In flight on the shard while the other requests panic.
    let slow = send(address, "/slow").await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let response = read(send(address, "/boom").await).await;
    assert!(
        response.starts_with("HTTP/1.1 500 Internal Server Error"),
        "{response}"
    );
    assert!(
        !response.contains("exploded"),
        "the panic isn't sent: {response}"
    );

    // The status was set before the body panicked. Hyper aborts the
    // connection, so the client sees a truncated 200, or nothing if the head
    // was still buffered.
    let response = read(send(address, "/stream").await).await;
    assert!(
        response.is_empty() || response.starts_with("HTTP/1.1 200 OK"),
        "{response}"
    );
    assert!(!response.contains("exploded"), "{response}");

    release.notify_one();
    let response = read(slow).await;
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    assert!(response.ends_with("\"slow\""), "{response}");

    // The server still accepts new connections.
    let response = read(send(address, "/boom").await).await;
    assert!(response.starts_with("HTTP/1.1 500"), "{response}");

    server.abort();
}
