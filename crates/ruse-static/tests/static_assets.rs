//! Integration tests for static asset serving.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use http::{Method, Response, StatusCode};
use ruse::{Body, Router, test::TestRequest};
use ruse_static::{EmbeddedFile, StaticAssets};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

struct TempSite {
    root: PathBuf,
}

impl TempSite {
    fn new(files: &[(&str, &str)]) -> Self {
        let root = std::env::temp_dir().join(format!(
            "ruse-static-test-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        for (path, contents) in files {
            let path = root.join(path);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(path, contents).unwrap();
        }
        Self { root }
    }

    fn assets(&self) -> StaticAssets {
        StaticAssets::disk(&self.root)
    }
}

impl Drop for TempSite {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// The site as a router's fallback, the way an app mounts it.
fn site(assets: StaticAssets) -> Router {
    assets.attach(Router::new())
}
#[tokio::test]
async fn serves_files_indexes_and_spa_fallback_with_cache_tiers() {
    let site_dir = TempSite::new(&[
        ("index.html", "<html>root</html>"),
        ("guide/index.html", "<html>guide</html>"),
        ("assets/app-abc123.js", "console.log('app')"),
        ("favicon.ico", "icon"),
        ("robots.txt", "User-agent: *"),
    ]);

    let response = TestRequest::get(&site(site_dir.assets()), "/login")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_header("content-type", "text/html; charset=utf-8")
        .assert_header("cache-control", "no-cache");
    assert_eq!(response.body, b"<html>root</html>"[..]);

    let response = TestRequest::get(&site(site_dir.assets()), "/guide")
        .send()
        .await
        .assert_status(StatusCode::OK);
    assert_eq!(response.body, b"<html>guide</html>"[..]);

    TestRequest::get(&site(site_dir.assets()), "/assets/app-abc123.js")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_header("content-type", "text/javascript; charset=utf-8")
        .assert_header("cache-control", "public, max-age=31536000, immutable");

    TestRequest::get(&site(site_dir.assets()), "/favicon.ico")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_header("content-type", "image/x-icon")
        .assert_header("cache-control", "public, max-age=3600");

    TestRequest::get(&site(site_dir.assets()), "/robots.txt")
        .send()
        .await
        .assert_header("content-type", "text/plain; charset=utf-8")
        .assert_header("cache-control", "public, max-age=3600");
}

#[tokio::test]
async fn revalidates_with_strong_etag() {
    let site_dir = TempSite::new(&[("index.html", "<html>root</html>")]);

    let response = TestRequest::get(&site(site_dir.assets()), "/")
        .send()
        .await
        .assert_status(StatusCode::OK);
    let etag = response.header("etag").expect("ETag header").to_owned();
    assert!(etag.starts_with('"') && etag.ends_with('"'));

    for value in [
        etag.clone(),
        format!("W/{etag}"),
        format!("\"stale\", W/{etag}"),
        String::from("*"),
    ] {
        let response = TestRequest::get(&site(site_dir.assets()), "/")
            .header("if-none-match", &value)
            .send()
            .await;
        assert_eq!(response.status, StatusCode::NOT_MODIFIED, "{value}");
        let response = response
            .assert_header("etag", &etag)
            .assert_header("cache-control", "no-cache");
        assert_eq!(response.body.len(), 0);
    }

    let response = TestRequest::get(&site(site_dir.assets()), "/")
        .header("if-none-match", "\"stale\"")
        .send()
        .await
        .assert_status(StatusCode::OK);
    assert_eq!(response.body, b"<html>root</html>"[..]);
}

#[tokio::test]
async fn serves_head_without_a_body() {
    let site_dir = TempSite::new(&[("index.html", "<html>root</html>"), ("favicon.ico", "icon")]);

    let response = TestRequest::head(&site(site_dir.assets()), "/favicon.ico")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_header("content-type", "image/x-icon")
        .assert_header("cache-control", "public, max-age=3600")
        .assert_header("content-length", "4");
    assert!(response.header("etag").is_some());
    assert_eq!(response.body.len(), 0);

    // `StaticAssets` is a test service itself, so this calls `serve` directly.
    let direct = TestRequest::head(&site_dir.assets(), "/favicon.ico")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_header("content-length", "4");
    assert!(direct.header("etag").is_some());
    assert_eq!(direct.body.len(), 0);
}

#[tokio::test]
async fn head_reaches_layers_with_the_representation_body() {
    use std::sync::{Arc, Mutex};

    use ruse::{ErasedEndpoint, ServerFuture, ServerLayer, ServerRequest};

    #[derive(Clone)]
    struct Capture(
        Arc<Mutex<Option<Vec<u8>>>>,
        fn(&ServerRequest, &str) -> bool,
    );

    impl ServerLayer for Capture {
        fn reads_head_body(&self, request: &ServerRequest, content_type: &str) -> bool {
            (self.1)(request, content_type)
        }

        fn wrap(
            &self,
            _endpoint: Option<&ErasedEndpoint>,
            _request: &ServerRequest,
            next: ServerFuture,
        ) -> ServerFuture {
            let slot = Arc::clone(&self.0);
            Box::pin(async move {
                let response = next.await;
                let (parts, response_body) = response.into_parts();
                let bytes = response_body.collect().await.unwrap();
                slot.lock().unwrap().replace(bytes.to_vec());
                Response::from_parts(parts, Body::from(bytes))
            })
        }
    }

    let site_dir = TempSite::new(&[
        ("index.html", "<html>root</html>"),
        ("logo.png", "not really a png"),
    ]);
    let capture = Capture(Arc::new(Mutex::new(None)), |_, content_type| {
        content_type.starts_with("text/")
    });
    let router = site(site_dir.assets()).layer(capture.clone());

    let response = TestRequest::head(&router, "/")
        .send()
        .await
        .assert_status(StatusCode::OK);
    assert_eq!(response.body.len(), 0);
    assert_eq!(
        capture.0.lock().unwrap().as_deref(),
        Some(b"<html>root</html>".as_slice())
    );

    let capture = Capture(Arc::new(Mutex::new(None)), |_, _| true);
    let assets = site_dir.assets();
    let router = Router::new()
        .fallback(move |request| {
            let assets = assets.clone();
            async move { assets.serve(&request) }
        })
        .layer(capture.clone());

    let response = TestRequest::head(&router, "/")
        .send()
        .await
        .assert_status(StatusCode::OK);
    assert_eq!(response.body.len(), 0);
    assert_eq!(
        capture.0.lock().unwrap().as_deref(),
        Some(b"<html>root</html>".as_slice())
    );

    // Layers that don't read HEAD bodies don't make the site build one.
    let capture = Capture(Arc::new(Mutex::new(None)), |_, _| false);
    let router = site(site_dir.assets()).layer(capture.clone());
    TestRequest::head(&router, "/")
        .send()
        .await
        .assert_status(StatusCode::OK);
    assert_eq!(capture.0.lock().unwrap().as_deref(), Some(b"".as_slice()));

    // Nor do layers that only read other content types.
    let capture = Capture(Arc::new(Mutex::new(None)), |_, content_type| {
        content_type.starts_with("text/")
    });
    let router = site(site_dir.assets()).layer(capture.clone());
    TestRequest::head(&router, "/logo.png")
        .send()
        .await
        .assert_status(StatusCode::OK);
    assert_eq!(capture.0.lock().unwrap().as_deref(), Some(b"".as_slice()));

    // Layers decide per request, against the original request's headers.
    let capture = Capture(Arc::new(Mutex::new(None)), |request, _| {
        request.headers().contains_key("x-read-head")
    });
    let router = site(site_dir.assets()).layer(capture.clone());
    TestRequest::head(&router, "/")
        .send()
        .await
        .assert_status(StatusCode::OK);
    assert_eq!(capture.0.lock().unwrap().as_deref(), Some(b"".as_slice()));
    TestRequest::head(&router, "/")
        .header("x-read-head", "1")
        .send()
        .await
        .assert_status(StatusCode::OK);
    assert_eq!(
        capture.0.lock().unwrap().as_deref(),
        Some(b"<html>root</html>".as_slice())
    );
}

#[tokio::test]
async fn empty_files_match_between_get_and_head_when_identity_is_refused() {
    let site_dir = TempSite::new(&[("index.html", "<html>root</html>"), ("empty.css", "")]);
    let router = site(site_dir.assets()).layer(ruse::Compression::new());

    for method in [Method::GET, Method::HEAD] {
        let response = TestRequest::new(&router, method.clone(), "/empty.css")
            .header("accept-encoding", "br, identity;q=0")
            .send_streaming()
            .await;
        assert_eq!(response.status, StatusCode::OK, "{method}");
        // `HEAD` states the length; `GET` leaves it to the server.
        let length = (method == Method::HEAD).then_some("0");
        assert_eq!(response.header("content-length"), length, "{method}");
        assert_eq!(response.header("content-encoding"), None, "{method}");
        assert_eq!(response.size_hint().exact(), Some(0), "{method}");
    }
}

#[tokio::test]
async fn get_leaves_content_length_to_the_server_so_layers_can_rewrite_bodies() {
    let site_dir = TempSite::new(&[("index.html", "<html>root</html>")]);

    let response = TestRequest::get(&site(site_dir.assets()), "/")
        .send_streaming()
        .await
        .assert_status(StatusCode::OK);
    assert_eq!(response.header("content-length"), None);
    assert_eq!(
        response.size_hint().exact(),
        Some(b"<html>root</html>".len() as u64)
    );
}

#[tokio::test]
async fn not_modified_omits_content_type_but_stays_consistent_under_compression() {
    let html = format!("<html>{}</html>", "a".repeat(4096));
    let site_dir = TempSite::new(&[("index.html", &html), ("logo.png", "not really a png")]);
    let router = site(site_dir.assets()).layer(ruse::Compression::new());

    for path in ["/", "/logo.png"] {
        let ok = TestRequest::get(&router, path)
            .header("accept-encoding", "br")
            .send()
            .await;
        assert_eq!(ok.status, StatusCode::OK, "{path}");
        let etag = ok.header("etag").unwrap();
        let vary = ok.header("vary");

        let not_modified = TestRequest::get(&router, path)
            .header("accept-encoding", "br")
            .header("if-none-match", etag)
            .send()
            .await;
        assert_eq!(not_modified.status, StatusCode::NOT_MODIFIED, "{path}");
        assert_eq!(not_modified.header("content-type"), None, "{path}");
        assert_eq!(not_modified.header("etag"), Some(etag), "{path}");
        assert_eq!(not_modified.header("vary"), vary, "{path}");
    }

    let direct = TestRequest::get(&site_dir.assets(), "/")
        .header("if-none-match", "*")
        .send()
        .await
        .assert_status(StatusCode::NOT_MODIFIED);
    assert_eq!(
        direct
            .extension::<ruse::NotModifiedContentType>()
            .map(|content_type| content_type.0.clone()),
        Some(http::HeaderValue::from_static("text/html; charset=utf-8"))
    );
}

#[tokio::test]
async fn large_files_are_streamed_consistently_under_compression() {
    // Above the streaming threshold but small enough to be hashed in memory
    // on the first request, before its `ETag` is cached.
    let css = "a".repeat(300 * 1024);
    let site_dir = TempSite::new(&[("index.html", "<html>root</html>"), ("big.css", &css)]);
    let router = site(site_dir.assets()).layer(ruse::Compression::new());
    let length = css.len().to_string();

    for attempt in 0..2 {
        let response = TestRequest::get(&router, "/big.css")
            .header("accept-encoding", "br")
            .send_streaming()
            .await;
        assert_eq!(response.status, StatusCode::OK, "GET {attempt}");
        assert_eq!(response.header("content-encoding"), None, "GET {attempt}");
        assert_eq!(response.header("content-length"), None, "GET {attempt}");
        assert_eq!(
            response.size_hint().exact(),
            Some(css.len() as u64),
            "GET {attempt}"
        );
        assert_eq!(
            response.collect().await.body.len(),
            css.len(),
            "GET {attempt}"
        );
    }

    let response = TestRequest::head(&router, "/big.css")
        .header("accept-encoding", "br")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_no_header("content-encoding")
        .assert_header("content-length", &length);
    assert_eq!(response.body.len(), 0);
}

#[tokio::test]
async fn does_not_swallow_protocol_404s() {
    let site_dir = TempSite::new(&[
        ("index.html", "<html>root</html>"),
        ("oauth-client.json", "{}"),
    ]);

    for path in [
        "/api/missing",
        "/api",
        "/.well-known/missing",
        "/.well-known",
    ] {
        let response = TestRequest::get(&site(site_dir.assets()), path)
            .send()
            .await;
        assert_eq!(response.status, StatusCode::NOT_FOUND, "{path}");
        assert!(response.body.is_empty(), "{path}");
    }

    for prefix in ["/oauth", "oauth", "/oauth/"] {
        let response = TestRequest::get(
            &site(site_dir.assets().exclude_prefix(prefix)),
            "/oauth/missing",
        )
        .send()
        .await;
        assert_eq!(response.status, StatusCode::NOT_FOUND, "{prefix}");
    }

    for path in ["/%61pi/missing", "/api%2Fmissing", "//api/missing"] {
        let response = TestRequest::get(&site(site_dir.assets()), path)
            .send()
            .await;
        assert_eq!(response.status, StatusCode::NOT_FOUND, "{path}");
        assert!(response.body.is_empty(), "{path}");
    }

    TestRequest::get(
        &site(site_dir.assets().exclude_prefix("/oauth")),
        "/%6fauth/missing",
    )
    .send()
    .await
    .assert_status(StatusCode::NOT_FOUND);

    let response = TestRequest::post(&site(site_dir.assets()), "/api/missing")
        .send()
        .await
        .assert_status(StatusCode::NOT_FOUND);
    assert_eq!(response.body, b""[..]);

    TestRequest::post(
        &site(site_dir.assets().exclude_prefix("/oauth")),
        "/oauth/missing",
    )
    .send()
    .await
    .assert_status(StatusCode::NOT_FOUND);

    TestRequest::post(&site(site_dir.assets()), "/login")
        .send()
        .await
        .assert_status(StatusCode::METHOD_NOT_ALLOWED)
        .assert_header("allow", "GET, HEAD");
}

#[tokio::test]
async fn other_methods_return_404_when_the_path_is_not_servable() {
    let without_index = TempSite::new(&[("favicon.ico", "icon")]);

    TestRequest::post(&site(without_index.assets()), "/missing")
        .send()
        .await
        .assert_status(StatusCode::NOT_FOUND);

    TestRequest::post(&site(without_index.assets()), "/favicon.ico")
        .send()
        .await
        .assert_status(StatusCode::METHOD_NOT_ALLOWED);

    let site_dir = TempSite::new(&[("index.html", "<html>root</html>"), ("favicon.ico", "icon")]);
    let router = site(site_dir.assets().without_spa_fallback());

    TestRequest::get(&router, "/missing")
        .send()
        .await
        .assert_status(StatusCode::NOT_FOUND);

    TestRequest::post(&router, "/missing")
        .send()
        .await
        .assert_status(StatusCode::NOT_FOUND);

    let long_segment = "a".repeat(300);
    TestRequest::get(
        &site(site_dir.assets().without_spa_fallback()),
        format!("/{long_segment}"),
    )
    .send()
    .await
    .assert_status(StatusCode::NOT_FOUND);

    TestRequest::get(&site(without_index.assets()), "/favicon.ico/")
        .send()
        .await
        .assert_status(StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn rejects_path_traversal() {
    let site_dir = TempSite::new(&[
        ("index.html", "<html>root</html>"),
        ("secret.txt", "secret"),
        ("assets/app.js", "app"),
    ]);

    for path in [
        "/../secret.txt",
        "/%2e%2e/secret.txt",
        "/assets/../../secret.txt",
        "/assets/%2e%2e/%2e%2e/secret.txt",
        "/%2e%2e%2fsecret.txt",
        "/assets\\..\\secret.txt",
        "/C:/secret.txt",
        "/C:..%2Fsecret.txt",
    ] {
        let response = TestRequest::get(&site(site_dir.assets()), path)
            .send()
            .await;
        assert_eq!(response.status, StatusCode::FORBIDDEN, "{path}");
        assert_eq!(response.body.len(), 0, "{path}");
    }
}

#[tokio::test]
async fn streams_large_disk_files_in_bounded_chunks() {
    // Larger than the size hashed in memory, so even the first request
    // streams the file.
    let contents: Vec<u8> = (0..3 * 1024 * 1024)
        .map(|index| u8::try_from(index % 251).unwrap())
        .collect();
    let site_dir = TempSite::new(&[]);
    fs::create_dir_all(&site_dir.root).unwrap();
    fs::write(site_dir.root.join("big.bin"), &contents).unwrap();

    let expected_etag = ruse_static::etag(&contents);
    let mut response = TestRequest::get(&site(site_dir.assets()), "/big.bin")
        .send_streaming()
        .await
        .assert_status(StatusCode::OK);
    assert_eq!(response.header("etag"), Some(expected_etag.as_str()));
    assert_eq!(response.size_hint().exact(), Some(contents.len() as u64));

    let mut collected = Vec::new();
    let mut chunks = 0;
    while let Some(chunk) = response.next_chunk().await {
        assert!(chunk.len() <= 64 * 1024);
        collected.extend_from_slice(&chunk);
        chunks += 1;
    }
    assert!(chunks > 1);
    assert_eq!(collected, contents);
}

/// A disk file's `ETag` is cached once the file has settled, and a rewrite
/// with the same length still changes it.
#[tokio::test]
async fn cached_disk_etags_follow_rewrites() {
    let site_dir = TempSite::new(&[("page.txt", "version one")]);
    let assets = site_dir.assets();
    // Files changed in the last two seconds are never cached.
    std::thread::sleep(std::time::Duration::from_millis(2200));

    let first = TestRequest::get(&site(assets.clone()), "/page.txt")
        .send()
        .await;
    let first_etag = first.header("etag").unwrap().to_owned();
    assert_eq!(first_etag, ruse_static::etag(b"version one"));
    assert_eq!(first.body, b"version one"[..]);

    // Served again from the cached tag; a match is a `304`.
    TestRequest::get(&site(assets.clone()), "/page.txt")
        .header("if-none-match", &first_etag)
        .send()
        .await
        .assert_status(StatusCode::NOT_MODIFIED);

    // Same length, rewritten in place: the change time moves, so the cached
    // tag is not reused.
    fs::write(site_dir.root.join("page.txt"), "version two").unwrap();
    let second = TestRequest::get(&site(assets), "/page.txt").send().await;
    assert_eq!(
        second.header("etag").unwrap(),
        ruse_static::etag(b"version two")
    );
    assert_eq!(second.body, b"version two"[..]);
}

#[tokio::test]
async fn serves_embedded_files() {
    static FILES: &[EmbeddedFile] = &[
        EmbeddedFile {
            path: "index.html",
            bytes: b"<html>embedded</html>",
        },
        EmbeddedFile {
            path: "assets/app-123.css",
            bytes: b"body { color: red; }",
        },
    ];

    let router = site(StaticAssets::embedded(FILES));

    let response = TestRequest::get(&router, "/assets/app-123.css")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_header("content-type", "text/css; charset=utf-8");
    assert_eq!(response.body, b"body { color: red; }"[..]);

    let response = TestRequest::get(&router, "/settings")
        .send()
        .await
        .assert_status(StatusCode::OK);
    let etag = response.header("etag").expect("ETag header");
    assert_eq!(response.body, b"<html>embedded</html>"[..]);

    TestRequest::get(&router, "/settings")
        .header("if-none-match", etag)
        .send()
        .await
        .assert_status(StatusCode::NOT_MODIFIED);

    let response = TestRequest::get(
        &site(StaticAssets::embedded(FILES).spa_index("/index.html")),
        "/settings",
    )
    .send()
    .await
    .assert_status(StatusCode::OK);
    assert_eq!(response.body, b"<html>embedded</html>"[..]);
}

#[tokio::test]
async fn mounts_multiple_asset_sets_under_prefixes() {
    static WEB: &[EmbeddedFile] = &[EmbeddedFile {
        path: "index.html",
        bytes: b"<html>web</html>",
    }];
    static DOCS: &[EmbeddedFile] = &[
        EmbeddedFile {
            path: "index.html",
            bytes: b"<html>docs</html>",
        },
        EmbeddedFile {
            path: "assets/app.js",
            bytes: b"console.log('docs')",
        },
    ];

    let docs = StaticAssets::embedded(DOCS);
    let router =
        StaticAssets::embedded(WEB).attach(Router::new().nest("/docs", docs.into_router()));

    let response = TestRequest::get(&router, "/docs/guide")
        .send()
        .await
        .assert_status(StatusCode::OK);
    assert_eq!(response.body, b"<html>docs</html>"[..]);

    let response = TestRequest::get(&router, "/docs/assets/app.js")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_header("content-type", "text/javascript; charset=utf-8")
        .assert_header("cache-control", "public, max-age=31536000, immutable");
    assert_eq!(response.body, b"console.log('docs')"[..]);

    let response = TestRequest::get(&router, "/docs/api/missing")
        .send()
        .await
        .assert_status(StatusCode::NOT_FOUND);
    assert_eq!(response.body, b""[..]);

    let response = TestRequest::get(&router, "/login")
        .send()
        .await
        .assert_status(StatusCode::OK);
    assert_eq!(response.body, b"<html>web</html>"[..]);
}

#[cfg(unix)]
#[tokio::test]
async fn does_not_follow_symlinks_out_of_the_root() {
    let outside = TempSite::new(&[("secret.txt", "secret")]);
    let site_dir = TempSite::new(&[
        ("index.html", "<html>root</html>"),
        ("assets/app.js", "app"),
    ]);
    std::os::unix::fs::symlink(
        outside.root.join("secret.txt"),
        site_dir.root.join("leak.txt"),
    )
    .unwrap();
    std::os::unix::fs::symlink(&outside.root, site_dir.root.join("outside")).unwrap();
    std::os::unix::fs::symlink(
        site_dir.root.join("assets/app.js"),
        site_dir.root.join("alias.js"),
    )
    .unwrap();

    for path in ["/leak.txt", "/outside/secret.txt"] {
        let router = site(site_dir.assets().without_spa_fallback());
        let response = TestRequest::get(&router, path).send().await;
        assert_eq!(response.status, StatusCode::NOT_FOUND, "{path}");
    }

    // A symlink that stays inside the root is still served.
    let response = TestRequest::get(&site(site_dir.assets()), "/alias.js")
        .send()
        .await
        .assert_status(StatusCode::OK);
    assert_eq!(response.body, b"app"[..]);
}

#[tokio::test]
async fn test_request_calls_static_assets_directly() {
    static FILES: &[EmbeddedFile] = &[EmbeddedFile {
        path: "app.js",
        bytes: b"console.log(1)",
    }];
    let site = StaticAssets::embedded(FILES);

    let response = TestRequest::get(&site, "/app.js")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_header("content-type", "text/javascript; charset=utf-8");
    assert_eq!(response.text(), "console.log(1)");

    let etag = response.header("etag").unwrap().to_owned();
    TestRequest::get(&site, "/app.js")
        .header("if-none-match", &etag)
        .send()
        .await
        .assert_status(StatusCode::NOT_MODIFIED);
    TestRequest::post(&site, "/app.js")
        .send()
        .await
        .assert_status(StatusCode::METHOD_NOT_ALLOWED)
        .assert_header("allow", "GET, HEAD");
}
