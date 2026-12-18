//! An uninterruptible handler finishes after the client disconnects.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use ruse::{Endpoint, Input, Request, Responses, Router};
use tokio::{io::AsyncWriteExt, net::TcpStream, sync::Barrier};

async fn wait_for(flag: &AtomicBool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !flag.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the flag was set in time");
}

#[tokio::test]
async fn the_handler_finishes_after_the_client_disconnects() {
    let started = Arc::new(AtomicBool::new(false));
    let finished = Arc::new(AtomicBool::new(false));
    let barrier = Arc::new(Barrier::new(2));

    let handler = {
        let (started, finished, barrier) = (
            Arc::clone(&started),
            Arc::clone(&finished),
            Arc::clone(&barrier),
        );
        move |_request: Request<Input>| {
            let (started, finished, barrier) = (
                Arc::clone(&started),
                Arc::clone(&finished),
                Arc::clone(&barrier),
            );
            async move {
                started.store(true, Ordering::SeqCst);
                barrier.wait().await;
                finished.store(true, Ordering::SeqCst);
                Ok(Responses::empty())
            }
        }
    };

    let router = Router::new().with(
        Endpoint::<Input>::get("slow", "/slow")
            .uninterruptible()
            .handle(handler),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a local port");
    let address = listener.local_addr().expect("the bound address");
    let server = tokio::spawn(ruse_hyper::serve(listener, router));

    let mut client = TcpStream::connect(address).await.expect("a connection");
    client
        .write_all(b"GET /slow HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .expect("the request is written");

    // The handler runs even though the client is about to go away.
    wait_for(&started).await;
    drop(client);

    barrier.wait().await;
    wait_for(&finished).await;
    assert!(finished.load(Ordering::SeqCst));

    server.abort();
    let _ = server.await;
}
