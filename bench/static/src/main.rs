//! A server for `run.mjs`: serves files of several sizes with
//! `ruse-static`, either embedded in memory or from a directory on disk.
//!
//! Usage: static-bench <embedded|disk|prepare> <port> <dir>. `prepare` writes
//! the files into `dir` for `disk` and exits.

use ruse_static::{EmbeddedFile, StaticAssets};

/// The benchmark files, by name and size.
pub const SIZES: &[(&str, usize)] = &[
    ("1k", 1024),
    ("16k", 16 * 1024),
    ("256k", 256 * 1024),
    ("4m", 4 * 1024 * 1024),
    ("64m", 64 * 1024 * 1024),
];

const INDEX: &[u8] = b"<!doctype html><title>app</title><div id=app></div>";

fn content(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i.wrapping_mul(31) ^ (i >> 7)) as u8).collect()
}

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    let mode = args.next().expect("mode");
    let port: u16 = args.next().expect("port").parse().expect("port number");
    let dir = std::path::PathBuf::from(args.next().expect("dir"));

    if mode == "ceiling" {
        return ceiling(port).await;
    }
    let site = match mode.as_str() {
        "embedded" => {
            let mut files = vec![EmbeddedFile { path: "index.html", bytes: INDEX }];
            for (name, len) in SIZES {
                let path: &'static str = Box::leak(format!("assets/{name}.bin").into_boxed_str());
                files.push(EmbeddedFile { path, bytes: Box::leak(content(*len).into_boxed_slice()) });
            }
            StaticAssets::embedded(Box::leak(files.into_boxed_slice()))
        }
        "prepare" => {
            std::fs::create_dir_all(dir.join("assets")).unwrap();
            std::fs::write(dir.join("index.html"), INDEX).unwrap();
            for (name, len) in SIZES {
                let path = dir.join(format!("assets/{name}.bin"));
                if std::fs::metadata(&path).ok().map(|m| m.len() as usize) != Some(*len) {
                    std::fs::write(&path, content(*len)).unwrap();
                }
            }
            return;
        }
        "disk" => StaticAssets::disk(&dir),
        other => panic!("unknown mode {other}"),
    };

    let router = site.attach(ruse::Router::new());
    let address = format!("127.0.0.1:{port}");
    ruse_hyper::serve(address.as_str(), router).await.unwrap();
}

/// The fastest a fallback can answer: fixed headers and an in-memory body,
/// with no path handling. An upper bound for small embedded files.
async fn ceiling(port: u16) {
    let body: &'static [u8] = Box::leak(content(1024).into_boxed_slice());
    let router = ruse::Router::new().fallback(move |_request| async move {
        http::Response::builder()
            .header("content-type", "application/octet-stream")
            .header("cache-control", "public, max-age=31536000, immutable")
            .header("etag", "\"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\"")
            .body(ruse::Body::from(body))
            .unwrap()
    });
    let address = format!("127.0.0.1:{port}");
    ruse_hyper::serve(address.as_str(), router).await.unwrap();
}