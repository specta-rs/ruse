# Zero-downtime restarts

`ruse-restart` adds optional zero-downtime restarts on top of `ruse-hyper`
without platform-specific socket inheritance or `unsafe` code. It is a separate
crate, so apps that do not need restarts are unaffected.

## How it works

A small supervisor process holds the public TCP listener and forwards accepted
connections to the active app worker over loopback. Each app process is a
worker: it binds a loopback listener, registers with the supervisor, and runs
the normal `ruse-hyper` server.

When a new build starts:

1. The new worker binds its internal listener and registers with the
   supervisor.
2. The supervisor atomically switches new connections to the new worker.
3. The old worker is told to drain. Its in-flight requests finish, idle
   keep-alive connections close after their current request, and existing
   WebSockets and SSE streams continue until they close or the drain timeout
   expires.
4. When no connections remain (or the drain timeout calls them), the old
   worker exits normally.

Connections are forwarded as raw TCP and the supervisor does not parse HTTP, so
streaming, SSE, WebSockets and keep-alive work as usual. This works on Linux,
macOS and Windows. If the new build fails before registering, the old worker
keeps serving. If no worker is registered at all, the supervisor answers
`503 Service Unavailable`.

## Try it

Start the supervisor once. Run it as a service (systemd, launchd, Windows
Service, or another process supervisor) so it outlives app deployments:

```sh
cargo install --path crates/ruse-restart --bin ruse-supervisor
ruse-supervisor --listen 0.0.0.0:3000
```

Options:

- `--listen <ADDRESS>`: public address to bind, for example `0.0.0.0:3000`.
- `--drain-timeout <SECONDS>`: how long old workers may drain before their
  connections are closed (default `30`).
- `--state-dir <PATH>`: directory for discovery files shared with workers.
  The supervisor and workers must use the same directory; this defaults to
  `ruse-restart` in `XDG_RUNTIME_DIR` (when set) or the system temp directory.

Replace `ruse_hyper::serve` in the app:

```rust
#[tokio::main]
async fn main() {
    let router = build_router().await;
    ruse_restart::serve("0.0.0.0:3000", router).await.unwrap();
}
```

The app validates its router before contacting the supervisor, then serves only
through the supervisor. Starting a new build while the old one runs hands new
connections to the new build and drains the old one. The new worker exits when
it is later replaced.

If the app needs a custom state directory or drain timeout, use
`ruse_restart::serve_with("0.0.0.0:3000", router, Config::new().state_dir(..))`
matching the supervisor's configuration. The `ruse-restart` library also
exposes `Supervisor::bind` / `Supervisor::run` for embedding.

## SQLite and other databases

The old and new workers overlap during a handoff because the old worker still
needs the database for in-flight requests while the new worker starts up. The
supervisor only handles connections.

SQLite supports this multi-process overlap with WAL mode and a busy timeout:
both processes open the same database file, SQLite serializes writers, and
readers do not block writers. Set `PRAGMA journal_mode=WAL` and a suitable
`PRAGMA busy_timeout` in the app, keep write transactions short, and do not hold
a write transaction across a deployment. If a database library instead acquires
a process-exclusive lock, the new worker cannot initialize until the old process
exits; that lock is outside `ruse-restart` and needs either a database that
supports overlapping processes or a way to release the lock before the new
worker starts.

## Draining details

`ruse_hyper::serve_with_graceful_shutdown` provides the graceful drain used by
workers and is also available directly. `ruse_restart::serve_with` uses it with
the supervisor's drain signal. The supervisor waits for its proxy connections to
the old worker to close; the old worker's server closes keep-alive connections
after their current response and waits for in-flight responses and WebSocket
handlers. The drain timeout bounds long-lived connections such as WebSockets.