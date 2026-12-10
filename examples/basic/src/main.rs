//! A basic Ruse application.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use ruse::{Endpoint, Router};

#[tokio::main]
async fn main() {
    println!("Hello World!");

    let router = Router::new();

    ruse_hyper::serve("0.0.0.0:3000", router).await.unwrap();
    // All of the following should be valid too:
    // ruse_hyper::serve((Ipv4Addr::LOCALHOST, 3000), router).await.unwrap();
    // ruse_hyper::serve((Ipv6Addr::LOCALHOST, 3000), router).await.unwrap();
    // ruse_hyper::serve((IpAddr::from(Ipv4Addr::LOCALHOST), 3000), router).await.unwrap();
    // ruse_hyper::serve(
    //     tokio::net::TcpListener::bind("0.0.0.0:3000").await.unwrap(),
    //     router,
    // ).await.unwrap();
}
