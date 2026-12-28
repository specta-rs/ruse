//! The peer address a connection carries into handlers and layers.

use std::{
    future::pending,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
};

use ruse::{
    Endpoint, ErasedEndpoint, Input, PeerAddr, Responses, Router, ServerFuture, ServerLayer,
    ServerRequest, response,
};
use ruse_hyper::serve;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

const PEER: Endpoint<Input, response::Ok<String>> = Endpoint::get("peer", "/peer");

#[derive(Clone, Default)]
struct PeerLayer(Arc<Mutex<Vec<Option<PeerAddr>>>>);

impl ServerLayer for PeerLayer {
    fn wrap(
        &self,
        _endpoint: Option<&ErasedEndpoint>,
        request: &ServerRequest,
        next: ServerFuture,
    ) -> ServerFuture {
        self.0.lock().unwrap().push(request.peer_addr());
        next
    }
}

fn router(layer: PeerLayer) -> Router {
    Router::new()
        .with(PEER.handle(|req| async move {
            let peer = req.peer_addr().map(|PeerAddr(addr)| addr.to_string());
            Ok(Responses::new(peer.unwrap_or_default()))
        }))
        .layer(layer)
}

async fn bind(router: Router, graceful: bool) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    if graceful {
        tokio::spawn(serve(listener, router).graceful_shutdown(pending::<()>()));
    } else {
        tokio::spawn(serve(listener, router));
    }
    address
}

/// Sends `GET /peer` on a new connection. Returns the client's own address
/// and the address the handler reported.
async fn fetch_peer(address: SocketAddr) -> (SocketAddr, SocketAddr) {
    let mut stream = TcpStream::connect(address).await.unwrap();
    let client = stream.local_addr().unwrap();
    stream
        .write_all(b"GET /peer HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    let body = response
        .split_once("\r\n\r\n")
        .expect("a response with a body")
        .1;
    let seen: String = serde_json::from_str(body).unwrap();
    (client, seen.parse().unwrap())
}

#[tokio::test]
async fn handler_and_layer_see_the_tcp_peer() {
    let layer = PeerLayer::default();
    let address = bind(router(layer.clone()), false).await;

    let (client, seen) = fetch_peer(address).await;

    assert_eq!(seen.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
    assert_eq!(seen, client);
    assert_eq!(*layer.0.lock().unwrap(), vec![Some(PeerAddr(client))]);
}

#[tokio::test]
async fn graceful_server_gives_the_same_peer() {
    let layer = PeerLayer::default();
    let address = bind(router(layer.clone()), true).await;

    let (client, seen) = fetch_peer(address).await;

    assert_eq!(seen, client);
    assert_eq!(*layer.0.lock().unwrap(), vec![Some(PeerAddr(client))]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_connections_each_see_their_own_peer() {
    let address = bind(router(PeerLayer::default()), false).await;

    let clients = (0..8)
        .map(|_| tokio::spawn(fetch_peer(address)))
        .collect::<Vec<_>>();
    for client in clients {
        let (client, seen) = client.await.unwrap();
        assert_eq!(seen, client);
    }
}
