//! Integration tests for static asset serving.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use http::{Method, Request, Response, StatusCode};
use ruse::{Body, Router};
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

fn request(method: Method, uri: &str, headers: &[(&str, &str)]) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    builder.body(Body::empty()).unwrap()
}

async fn call(assets: StaticAssets, request: Request<Body>) -> Response<Body> {
    assets.attach(Router::new()).handle(request).await
}

fn header(response: &Response<Body>, name: &str) -> Option<String> {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

async fn body(response: Response<Body>) -> Vec<u8> {
    response.into_body().collect().await.unwrap().to_vec()
}

#[tokio::test]
async fn serves_files_indexes_and_spa_fallback_with_cache_tiers() {
    let site = TempSite::new(&[
        ("index.html", "<html>root</html>"),
        ("guide/index.html", "<html>guide</html>"),
        ("assets/app-abc123.js", "console.log('app')"),
        ("favicon.ico", "icon"),
        ("robots.txt", "User-agent: *"),
    ]);

    let response = call(site.assets(), request(Method::GET, "/login", &[])).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(
        header(&response, "cache-control").as_deref(),
        Some("no-cache")
    );
    assert_eq!(body(response).await, b"<html>root</html>");

    let response = call(site.assets(), request(Method::GET, "/guide", &[])).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await, b"<html>guide</html>");

    let response = call(
        site.assets(),
        request(Method::GET, "/assets/app-abc123.js", &[]),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("text/javascript; charset=utf-8")
    );
    assert_eq!(
        header(&response, "cache-control").as_deref(),
        Some("public, max-age=31536000, immutable")
    );

    let response = call(site.assets(), request(Method::GET, "/favicon.ico", &[])).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("image/x-icon")
    );
    assert_eq!(
        header(&response, "cache-control").as_deref(),
        Some("public, max-age=3600")
    );

    let response = call(site.assets(), request(Method::GET, "/robots.txt", &[])).await;
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(
        header(&response, "cache-control").as_deref(),
        Some("public, max-age=3600")
    );
}

#[tokio::test]
async fn revalidates_with_strong_etag() {
    let site = TempSite::new(&[("index.html", "<html>root</html>")]);

    let response = call(site.assets(), request(Method::GET, "/", &[])).await;
    assert_eq!(response.status(), StatusCode::OK);
    let etag = header(&response, "etag").expect("ETag header");
    assert!(etag.starts_with('"') && etag.ends_with('"'));

    for value in [
        etag.clone(),
        format!("W/{etag}"),
        format!("\"stale\", W/{etag}"),
        String::from("*"),
    ] {
        let response = call(
            site.assets(),
            request(Method::GET, "/", &[("if-none-match", value.as_str())]),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_MODIFIED, "{value}");
        assert_eq!(header(&response, "etag").as_deref(), Some(etag.as_str()));
        assert_eq!(
            header(&response, "cache-control").as_deref(),
            Some("no-cache")
        );
        assert_eq!(body(response).await.len(), 0);
    }

    let response = call(
        site.assets(),
        request(Method::GET, "/", &[("if-none-match", "\"stale\"")]),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await, b"<html>root</html>");
}

#[tokio::test]
async fn serves_head_without_a_body() {
    let site = TempSite::new(&[("index.html", "<html>root</html>"), ("favicon.ico", "icon")]);

    let response = call(site.assets(), request(Method::HEAD, "/favicon.ico", &[])).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("image/x-icon")
    );
    assert_eq!(
        header(&response, "cache-control").as_deref(),
        Some("public, max-age=3600")
    );
    assert!(header(&response, "etag").is_some());
    assert_eq!(header(&response, "content-length").as_deref(), Some("4"));
    assert_eq!(body(response).await.len(), 0);

    let direct = site
        .assets()
        .serve(&request(Method::HEAD, "/favicon.ico", &[]));
    assert_eq!(direct.status(), StatusCode::OK);
    assert!(header(&direct, "etag").is_some());
    assert_eq!(header(&direct, "content-length").as_deref(), Some("4"));
    assert_eq!(body(direct).await.len(), 0);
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

    let site = TempSite::new(&[
        ("index.html", "<html>root</html>"),
        ("logo.png", "not really a png"),
    ]);
    let capture = Capture(Arc::new(Mutex::new(None)), |_, content_type| {
        content_type.starts_with("text/")
    });
    let router = site.assets().attach(Router::new()).layer(capture.clone());

    let response = router.handle(request(Method::HEAD, "/", &[])).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await.len(), 0);
    assert_eq!(
        capture.0.lock().unwrap().as_deref(),
        Some(b"<html>root</html>".as_slice())
    );

    let capture = Capture(Arc::new(Mutex::new(None)), |_, _| true);
    let assets = site.assets();
    let router = Router::new()
        .fallback(move |request| {
            let assets = assets.clone();
            async move { assets.serve(&request) }
        })
        .layer(capture.clone());

    let response = router.handle(request(Method::HEAD, "/", &[])).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await.len(), 0);
    assert_eq!(
        capture.0.lock().unwrap().as_deref(),
        Some(b"<html>root</html>".as_slice())
    );

    // Layers that don't read HEAD bodies don't make the site build one.
    let capture = Capture(Arc::new(Mutex::new(None)), |_, _| false);
    let router = site.assets().attach(Router::new()).layer(capture.clone());
    let response = router.handle(request(Method::HEAD, "/", &[])).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(capture.0.lock().unwrap().as_deref(), Some(b"".as_slice()));

    // Nor do layers that only read other content types.
    let capture = Capture(Arc::new(Mutex::new(None)), |_, content_type| {
        content_type.starts_with("text/")
    });
    let router = site.assets().attach(Router::new()).layer(capture.clone());
    let response = router.handle(request(Method::HEAD, "/logo.png", &[])).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(capture.0.lock().unwrap().as_deref(), Some(b"".as_slice()));

    // Layers decide per request, against the original request's headers.
    let capture = Capture(Arc::new(Mutex::new(None)), |request, _| {
        request.headers().contains_key("x-read-head")
    });
    let router = site.assets().attach(Router::new()).layer(capture.clone());
    let response = router.handle(request(Method::HEAD, "/", &[])).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(capture.0.lock().unwrap().as_deref(), Some(b"".as_slice()));
    let response = router
        .handle(request(Method::HEAD, "/", &[("x-read-head", "1")]))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        capture.0.lock().unwrap().as_deref(),
        Some(b"<html>root</html>".as_slice())
    );
}

#[tokio::test]
async fn empty_files_match_between_get_and_head_when_identity_is_refused() {
    let site = TempSite::new(&[("index.html", "<html>root</html>"), ("empty.css", "")]);
    let router = site
        .assets()
        .attach(Router::new())
        .layer(ruse::Compression::new());
    let refuse_identity = [("accept-encoding", "br, identity;q=0")];

    for method in [Method::GET, Method::HEAD] {
        let response = router
            .handle(request(method.clone(), "/empty.css", &refuse_identity))
            .await;
        assert_eq!(response.status(), StatusCode::OK, "{method}");
        // `HEAD` states the length; `GET` leaves it to the server.
        let length = (method == Method::HEAD).then(|| "0".to_owned());
        assert_eq!(header(&response, "content-length"), length, "{method}");
        assert_eq!(header(&response, "content-encoding"), None, "{method}");
        assert_eq!(response.body().size_hint().exact(), Some(0), "{method}");
    }
}

#[tokio::test]
async fn get_leaves_content_length_to_the_server_so_layers_can_rewrite_bodies() {
    let site = TempSite::new(&[("index.html", "<html>root</html>")]);

    let response = call(site.assets(), request(Method::GET, "/", &[])).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(header(&response, "content-length"), None);
    assert_eq!(
        response.body().size_hint().exact(),
        Some(b"<html>root</html>".len() as u64)
    );
}

#[tokio::test]
async fn not_modified_omits_content_type_but_stays_consistent_under_compression() {
    let html = format!("<html>{}</html>", "a".repeat(4096));
    let site = TempSite::new(&[("index.html", &html), ("logo.png", "not really a png")]);
    let router = site
        .assets()
        .attach(Router::new())
        .layer(ruse::Compression::new());
    let accept = ("accept-encoding", "br");

    for path in ["/", "/logo.png"] {
        let ok = router.handle(request(Method::GET, path, &[accept])).await;
        assert_eq!(ok.status(), StatusCode::OK, "{path}");
        let etag = header(&ok, "etag").unwrap();
        let vary = header(&ok, "vary");

        let not_modified = router
            .handle(request(
                Method::GET,
                path,
                &[accept, ("if-none-match", &etag)],
            ))
            .await;
        assert_eq!(not_modified.status(), StatusCode::NOT_MODIFIED, "{path}");
        assert_eq!(header(&not_modified, "content-type"), None, "{path}");
        assert_eq!(header(&not_modified, "etag"), Some(etag), "{path}");
        assert_eq!(header(&not_modified, "vary"), vary, "{path}");
    }

    let direct = site
        .assets()
        .serve(&request(Method::GET, "/", &[("if-none-match", "*")]));
    assert_eq!(direct.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(
        direct
            .extensions()
            .get::<ruse::NotModifiedContentType>()
            .map(|content_type| content_type.0.clone()),
        Some(http::HeaderValue::from_static("text/html; charset=utf-8"))
    );
}

#[tokio::test]
async fn large_files_are_streamed_consistently_under_compression() {
    // Above the streaming threshold but small enough to be hashed in memory
    // on the first request, before its `ETag` is cached.
    let css = "a".repeat(300 * 1024);
    let site = TempSite::new(&[("index.html", "<html>root</html>"), ("big.css", &css)]);
    let router = site
        .assets()
        .attach(Router::new())
        .layer(ruse::Compression::new());
    let accept = [("accept-encoding", "br")];
    let length = css.len().to_string();

    for attempt in 0..2 {
        let response = router
            .handle(request(Method::GET, "/big.css", &accept))
            .await;
        assert_eq!(response.status(), StatusCode::OK, "GET {attempt}");
        assert_eq!(header(&response, "content-encoding"), None, "GET {attempt}");
        assert_eq!(header(&response, "content-length"), None, "GET {attempt}");
        assert_eq!(
            response.body().size_hint().exact(),
            Some(css.len() as u64),
            "GET {attempt}"
        );
        assert_eq!(body(response).await.len(), css.len(), "GET {attempt}");
    }

    let response = router
        .handle(request(Method::HEAD, "/big.css", &accept))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(header(&response, "content-encoding"), None);
    assert_eq!(
        header(&response, "content-length").as_deref(),
        Some(length.as_str())
    );
    assert_eq!(body(response).await.len(), 0);
}

#[tokio::test]
async fn does_not_swallow_protocol_404s() {
    let site = TempSite::new(&[
        ("index.html", "<html>root</html>"),
        ("oauth-client.json", "{}"),
    ]);

    for path in [
        "/api/missing",
        "/api",
        "/.well-known/missing",
        "/.well-known",
    ] {
        let response = call(site.assets(), request(Method::GET, path, &[])).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        assert!(body(response).await.is_empty(), "{path}");
    }

    for prefix in ["/oauth", "oauth", "/oauth/"] {
        let response = call(
            site.assets().exclude_prefix(prefix),
            request(Method::GET, "/oauth/missing", &[]),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{prefix}");
    }

    for path in ["/%61pi/missing", "/api%2Fmissing", "//api/missing"] {
        let response = call(site.assets(), request(Method::GET, path, &[])).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        assert!(body(response).await.is_empty(), "{path}");
    }

    let response = call(
        site.assets().exclude_prefix("/oauth"),
        request(Method::GET, "/%6fauth/missing", &[]),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let response = call(site.assets(), request(Method::POST, "/api/missing", &[])).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(body(response).await, b"");

    let response = call(
        site.assets().exclude_prefix("/oauth"),
        request(Method::POST, "/oauth/missing", &[]),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let response = call(site.assets(), request(Method::POST, "/login", &[])).await;
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(header(&response, "allow").as_deref(), Some("GET, HEAD"));
}

#[tokio::test]
async fn other_methods_return_404_when_the_path_is_not_servable() {
    let without_index = TempSite::new(&[("favicon.ico", "icon")]);

    let response = call(
        without_index.assets(),
        request(Method::POST, "/missing", &[]),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let response = call(
        without_index.assets(),
        request(Method::POST, "/favicon.ico", &[]),
    )
    .await;
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);

    let site = TempSite::new(&[("index.html", "<html>root</html>"), ("favicon.ico", "icon")]);
    let assets = site.assets().without_spa_fallback();

    let response = call(assets.clone(), request(Method::GET, "/missing", &[])).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let response = call(assets, request(Method::POST, "/missing", &[])).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let long_segment = "a".repeat(300);
    let response = call(
        site.assets().without_spa_fallback(),
        request(Method::GET, &format!("/{long_segment}"), &[]),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let response = call(
        without_index.assets(),
        request(Method::GET, "/favicon.ico/", &[]),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn rejects_path_traversal() {
    let site = TempSite::new(&[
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
        let response = call(site.assets(), request(Method::GET, path, &[])).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
        let bytes = body(response).await;
        assert_eq!(bytes.len(), 0, "{path}");
    }
}

#[tokio::test]
async fn streams_large_disk_files_in_bounded_chunks() {
    // Larger than the size hashed in memory, so even the first request
    // streams the file.
    let contents: Vec<u8> = (0..3 * 1024 * 1024)
        .map(|index| u8::try_from(index % 251).unwrap())
        .collect();
    let site = TempSite::new(&[]);
    fs::create_dir_all(&site.root).unwrap();
    fs::write(site.root.join("big.bin"), &contents).unwrap();

    let response = call(site.assets(), request(Method::GET, "/big.bin", &[])).await;
    assert_eq!(response.status(), StatusCode::OK);
    let expected_etag = ruse_static::etag(&contents);
    assert_eq!(
        header(&response, "etag").as_deref(),
        Some(expected_etag.as_str())
    );
    let mut body = response.into_body();
    assert_eq!(body.size_hint().exact(), Some(contents.len() as u64));

    let mut collected = Vec::new();
    let mut chunks = 0;
    while let Some(chunk) = body.chunk().await {
        let chunk = chunk.unwrap();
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
    let site = TempSite::new(&[("page.txt", "version one")]);
    let assets = site.assets();
    // Files changed in the last two seconds are never cached.
    std::thread::sleep(std::time::Duration::from_millis(2200));

    let first = call(assets.clone(), request(Method::GET, "/page.txt", &[])).await;
    let first_etag = header(&first, "etag").unwrap();
    assert_eq!(first_etag, ruse_static::etag(b"version one"));
    assert_eq!(body(first).await, b"version one");

    // Served again from the cached tag; a match is a `304`.
    let cached = call(
        assets.clone(),
        request(Method::GET, "/page.txt", &[("if-none-match", &first_etag)]),
    )
    .await;
    assert_eq!(cached.status(), StatusCode::NOT_MODIFIED);

    // Same length, rewritten in place: the change time moves, so the cached
    // tag is not reused.
    fs::write(site.root.join("page.txt"), "version two").unwrap();
    let second = call(assets, request(Method::GET, "/page.txt", &[])).await;
    assert_eq!(
        header(&second, "etag").unwrap(),
        ruse_static::etag(b"version two")
    );
    assert_eq!(body(second).await, b"version two");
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

    let assets = StaticAssets::embedded(FILES);

    let response = call(
        assets.clone(),
        request(Method::GET, "/assets/app-123.css", &[]),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("text/css; charset=utf-8")
    );
    assert_eq!(body(response).await, b"body { color: red; }");

    let response = call(assets.clone(), request(Method::GET, "/settings", &[])).await;
    assert_eq!(response.status(), StatusCode::OK);
    let etag = header(&response, "etag").expect("ETag header");
    assert_eq!(body(response).await, b"<html>embedded</html>");

    let response = call(
        assets,
        request(Method::GET, "/settings", &[("if-none-match", &etag)]),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);

    let response = call(
        StaticAssets::embedded(FILES).spa_index("/index.html"),
        request(Method::GET, "/settings", &[]),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await, b"<html>embedded</html>");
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

    let response = router
        .handle(request(Method::GET, "/docs/guide", &[]))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await, b"<html>docs</html>");

    let response = router
        .handle(request(Method::GET, "/docs/assets/app.js", &[]))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("text/javascript; charset=utf-8")
    );
    assert_eq!(
        header(&response, "cache-control").as_deref(),
        Some("public, max-age=31536000, immutable")
    );
    assert_eq!(body(response).await, b"console.log('docs')");

    let response = router
        .handle(request(Method::GET, "/docs/api/missing", &[]))
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(body(response).await, b"");

    let response = router.handle(request(Method::GET, "/login", &[])).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await, b"<html>web</html>");
}

#[cfg(unix)]
#[tokio::test]
async fn does_not_follow_symlinks_out_of_the_root() {
    let outside = TempSite::new(&[("secret.txt", "secret")]);
    let site = TempSite::new(&[
        ("index.html", "<html>root</html>"),
        ("assets/app.js", "app"),
    ]);
    std::os::unix::fs::symlink(outside.root.join("secret.txt"), site.root.join("leak.txt"))
        .unwrap();
    std::os::unix::fs::symlink(&outside.root, site.root.join("outside")).unwrap();
    std::os::unix::fs::symlink(site.root.join("assets/app.js"), site.root.join("alias.js"))
        .unwrap();

    for path in ["/leak.txt", "/outside/secret.txt"] {
        let assets = site.assets().without_spa_fallback();
        let response = call(assets, request(Method::GET, path, &[])).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }

    // A symlink that stays inside the root is still served.
    let response = call(site.assets(), request(Method::GET, "/alias.js", &[])).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await, b"app");
}

#[tokio::test]
async fn test_request_calls_static_assets_directly() {
    use ruse::test::TestRequest;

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
