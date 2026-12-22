//! Measures the time and allocations the `Compression` layer adds to a
//! request, by running each scenario through a router with and without the
//! layer and reporting the difference.
//!
//! Usage: compression-bench [filter]

use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::{HeaderValue, Request, Response, Uri, header};
use ruse::{Body, Compression, Endpoint, Errors, Input, Responses, Router};

struct Counting;

static ALLOCS: AtomicU64 = AtomicU64::new(0);
static BYTES: AtomicU64 = AtomicU64::new(0);
/// Allocation sizes recorded while `TRACING` is set, for `BENCH_TRACE`.
static TRACING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static TRACE: [AtomicU64; 64] = [const { AtomicU64::new(0) }; 64];
static TRACED: AtomicU64 = AtomicU64::new(0);

fn trace(size: usize) {
    if TRACING.load(Relaxed) {
        let index = TRACED.fetch_add(1, Relaxed) as usize;
        if index < TRACE.len() {
            TRACE[index].store(size as u64, Relaxed);
        }
    }
}

#[allow(unsafe_code)]
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Relaxed);
        BYTES.fetch_add(layout.size() as u64, Relaxed);
        trace(layout.size());
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Relaxed);
        BYTES.fetch_add(layout.size() as u64, Relaxed);
        trace(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCS.fetch_add(1, Relaxed);
        BYTES.fetch_add(new_size as u64, Relaxed);
        trace(new_size | (1 << 40));
        unsafe { System.realloc(ptr, layout, new_size) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// Deterministic JSON resembling an API listing.
fn json(len: usize) -> Bytes {
    let mut out = String::from("[");
    let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut i = 0;
    while out.len() < len {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        if i > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            r#"{{"id":{i},"name":"user-{:x}","email":"u{}@example.com","active":{},"score":{},"tags":["a{}","b{}"]}}"#,
            seed & 0xFFFF_FFFF,
            seed % 100_000,
            seed % 2 == 0,
            seed % 1000,
            seed % 17,
            seed % 23
        ));
        i += 1;
    }
    out.truncate(len - 1);
    out.push(']');
    Bytes::from(out)
}

fn html(len: usize) -> Bytes {
    let mut out = String::from("<!doctype html><html><head><title>Bench</title></head><body>");
    let mut i = 0u64;
    while out.len() < len {
        out.push_str(&format!(
            "<div class=\"row row-{}\"><a href=\"/items/{i}\">Item number {i}</a><p>Lorem ipsum dolor sit amet {}</p></div>\n",
            i % 7,
            i.wrapping_mul(2_654_435_761) % 10_007
        ));
        i += 1;
    }
    out.truncate(len);
    Bytes::from(out)
}

fn router(payloads: &[(&'static str, &'static str, Bytes)], layer: bool) -> Router {
    let mut router = Router::new();
    for (path, content_type, body) in payloads {
        let body = body.clone();
        let content_type = *content_type;
        let name: &'static str = Box::leak(path.trim_start_matches('/').to_owned().into_boxed_str());
        router = router.with(Endpoint::<Input>::get(name, path).handle(move |_| {
            let body = body.clone();
            async move {
                Ok::<_, Errors<()>>(Responses::raw(
                    Response::builder()
                        .header(header::CONTENT_TYPE, content_type)
                        .header(header::ETAG, "\"abcdef\"")
                        .body(Body::from(body))
                        .unwrap(),
                ))
            }
        }));
    }
    if layer {
        router = router.layer(Compression::new());
    }
    router
}

struct Sample {
    nanos: f64,
    allocs: f64,
    bytes: f64,
    out_len: usize,
}

fn measure(
    rt: &tokio::runtime::Runtime,
    router: &Router,
    path: &'static str,
    accept: Option<&'static str>,
    budget: Duration,
) -> Sample {
    let request = || {
        // Static values clone without allocating, like the shared buffers
        // hyper parses the URI and headers into.
        let mut builder = Request::get(Uri::from_static(path))
            .header(header::USER_AGENT, HeaderValue::from_static("bench"))
            .header(header::ACCEPT, HeaderValue::from_static("*/*"));
        if let Some(accept) = accept {
            builder = builder.header(header::ACCEPT_ENCODING, HeaderValue::from_static(accept));
        }
        builder.body(Body::empty()).unwrap()
    };
    rt.block_on(async {
        // Warm up and find the output length.
        let mut out_len = 0;
        for _ in 0..20 {
            let response = router.handle(request()).await;
            out_len = response.into_body().collect().await.unwrap().len();
        }
        if std::env::var_os("BENCH_TRACE").is_some() {
            let request = request();
            TRACED.store(0, Relaxed);
            TRACING.store(true, Relaxed);
            let response = router.handle(request).await;
            let body = response.into_body().collect().await.unwrap();
            TRACING.store(false, Relaxed);
            drop(body);
            let count = (TRACED.load(Relaxed) as usize).min(TRACE.len());
            let sizes: Vec<String> = TRACE[..count]
                .iter()
                .map(|size| {
                    let size = size.load(Relaxed);
                    if size >> 40 == 1 { format!("re{}", size & 0xFF_FFFF_FFFF) } else { size.to_string() }
                })
                .collect();
            eprintln!("  trace {path}: {}", sizes.join(" "));
        }
        let mut iters: u64 = 0;
        let mut elapsed = Duration::ZERO;
        let allocs = ALLOCS.load(Relaxed);
        let bytes = BYTES.load(Relaxed);
        while elapsed < budget {
            let start = Instant::now();
            for _ in 0..16 {
                let response = router.handle(request()).await;
                black_box(response.into_body().collect().await.unwrap());
            }
            elapsed += start.elapsed();
            iters += 16;
        }
        Sample {
            nanos: elapsed.as_nanos() as f64 / iters as f64,
            allocs: (ALLOCS.load(Relaxed) - allocs) as f64 / iters as f64,
            bytes: (BYTES.load(Relaxed) - bytes) as f64 / iters as f64,
            out_len,
        }
    })
}

fn main() {
    let filter = std::env::args().nth(1).unwrap_or_default();
    let budget = Duration::from_millis(
        std::env::var("BENCH_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(1500),
    );
    let mut payloads = vec![
        ("/json-2k", "application/json", json(2 * 1024)),
        ("/json-16k", "application/json", json(16 * 1024)),
        ("/json-128k", "application/json", json(128 * 1024)),
        ("/html-64k", "text/html; charset=utf-8", html(64 * 1024)),
        ("/small", "application/json", json(200)),
        ("/png", "image/png", json(16 * 1024)),
    ];
    // Extra real-world files to compress, as `BENCH_FILES=a.html,b.js`.
    let mut scenarios: Vec<(&str, &str, Option<&'static str>)> = Vec::new();
    for file in std::env::var("BENCH_FILES").unwrap_or_default().split(',').filter(|f| !f.is_empty()) {
        let bytes = Bytes::from(std::fs::read(file).expect("read BENCH_FILES entry"));
        let name = std::path::Path::new(file).file_name().unwrap().to_string_lossy();
        let path: &'static str = Box::leak(format!("/file-{name}").into_boxed_str());
        let content_type = match name.rsplit('.').next() {
            Some("js") => "application/javascript",
            Some("css") => "text/css",
            Some("json") => "application/json",
            _ => "text/html",
        };
        payloads.push((path, content_type, bytes));
        let br: &'static str = Box::leak(format!("br {name}").into_boxed_str());
        let gz: &'static str = Box::leak(format!("gzip {name}").into_boxed_str());
        scenarios.push((br, path, Some("gzip, deflate, br, zstd")));
        scenarios.push((gz, path, Some("gzip, deflate")));
    }
    scenarios.extend_from_slice(&[
        ("br json-2k", "/json-2k", Some("gzip, deflate, br, zstd")),
        ("br json-16k", "/json-16k", Some("gzip, deflate, br, zstd")),
        ("br json-128k", "/json-128k", Some("gzip, deflate, br, zstd")),
        ("br html-64k", "/html-64k", Some("gzip, deflate, br, zstd")),
        ("gzip json-2k", "/json-2k", Some("gzip, deflate")),
        ("gzip json-16k", "/json-16k", Some("gzip, deflate")),
        ("gzip json-128k", "/json-128k", Some("gzip, deflate")),
        ("gzip html-64k", "/html-64k", Some("gzip, deflate")),
        ("skip small", "/small", Some("gzip, deflate, br, zstd")),
        ("skip png", "/png", Some("gzip, deflate, br, zstd")),
        ("skip identity", "/json-16k", None),
    ]);
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let plain = router(&payloads, false);
    let layered = router(&payloads, true);
    println!(
        "{:<16} {:>12} {:>10} {:>12} {:>9}",
        "scenario", "added ns", "allocs", "alloc bytes", "out len"
    );
    let (mut total_ns, mut total_allocs) = (0.0, 0.0);
    for (name, path, accept) in &scenarios {
        if !name.contains(&filter) {
            continue;
        }
        let base = measure(&rt, &plain, path, *accept, budget / 3);
        let with = measure(&rt, &layered, path, *accept, budget);
        let ns = with.nanos - base.nanos;
        let allocs = with.allocs - base.allocs;
        total_ns += ns;
        total_allocs += allocs;
        println!(
            "{:<16} {:>12.0} {:>10.1} {:>12.0} {:>9}",
            name,
            ns,
            allocs,
            with.bytes - base.bytes,
            with.out_len
        );
    }
    println!("{:<16} {:>12.0} {:>10.1}", "total", total_ns, total_allocs);
}