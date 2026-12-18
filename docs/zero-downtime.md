# Zero-downtime restarts

`ruse-restart` adds optional zero-downtime restarts on top of `ruse-hyper`
without a supervisor process, systemd-specific activation, or `unsafe` code on
Unix. It is a separate crate, so apps that do not need restarts are unaffected.

## How it works

The active app process owns the public listener directly and writes a discovery
file describing a local control endpoint and random token. When a new build
starts:

1. The new process validates its router, finds the active process, and asks it
   for a duplicate of the public listening socket. On Unix the descriptor is
   passed with `SCM_RIGHTS` over a Unix domain socket; on Windows the socket is
   duplicated with `WSADuplicateSocket`.
2. Until the new process reports ready, the old process keeps serving all
   connections. If the new build fails to start or validate, the old process is
   unaffected.
3. Once ready, both processes accept from the same listening socket during a
   configurable handoff delay (2 seconds by default). If the new process crashes
   during this window, the old process stays active as the sole owner.
4. After the delay the old process commits the handoff with a fenced discovery
   record and the new process claims it; the old process stops accepting, drains
   its existing connections according to the drain policy, and exits. Retired
   processes do not keep consuming memory. If the old process dies before
   commit, the new process takes ownership of the listener it already received.

Connections are served directly by `ruse-hyper`, not proxied, so streaming,
SSE, WebSockets and keep-alive behave as usual. This works on Linux, macOS and
Windows, and needs no service manager or extra binary.

## Try it

Replace `ruse_hyper::serve` in the app:

```rust
#[tokio::main]
async fn main() {
    let router = build_router().await;
    ruse_restart::serve("0.0.0.0:3000", router).await.unwrap();
}
```

Run the app normally. To deploy a new build, start the new binary while the old
one is still running. The new process takes the listener and becomes active; the
old process drains and exits. When `serve` resolves, the app's `main` can return
to end the retired process (any cleanup after `.await` runs then).

Use `Config` for tuning:

```rust
use std::time::Duration;
use ruse_restart::{Config, WebSocketDrain};

let config = Config::new()
    .state_dir("/run/my-app")
    .handoff_delay(Duration::from_millis(500))
    .drain_timeout(Duration::from_secs(10))
    .websocket_drain(WebSocketDrain::Timeout(Duration::from_secs(30)));
ruse_restart::serve_with("0.0.0.0:3000", router, config).await.unwrap();
```

- `state_dir`: directory shared by old and new builds for discovery files and
  the Unix control socket. Defaults to `ruse-restart` in `XDG_RUNTIME_DIR`,
  `XDG_STATE_HOME`, or `$HOME/.local/state` on Unix, under
  `LOCALAPPDATA` on Windows, or a per-user fallback in the system temporary
  directory. On Unix
  it is created/verified as owner-only (0700), and discovery files are
  owner-only (0600). On Windows the state directory receives a protected
  owner-only DACL and discovery files are validated before use. Keep the path
  short on Unix because Unix socket paths have a small length limit.
- `handoff_delay`: how long a new process must stay connected after reporting
  ready before the old one commits and starts draining (default 2 seconds).
  During this window both processes serve from the shared listener; if the new
  process crashes, the old one stays active, and if the old process dies, the
  new one takes over ownership.
- `drain_timeout`: hard timeout for non-WebSocket connections after drain
  starts (default 30 seconds). Also the default WebSocket timeout when no
  WebSocket policy is configured. The active old process reports its own
  `handoff_delay` in the listener handshake, so old and new builds may use
  different handoff delays; each process's delay governs when it later acts
  as the old process.
- `websocket_drain`: WebSocket behavior when their process is replaced.
- `websocket_close_grace`: how long a draining WebSocket handler may take to
  flush a close frame and finish after its drain timeout before it is
  cancelled (default 250 milliseconds).

## WebSocket drain policy

Existing WebSockets are kept through the handoff delay. Configure what happens
when the old process starts draining with `Config::websocket_drain`:

- Unset (default): keep WebSockets until `drain_timeout`, then close them.
- `WebSocketDrain::Immediate`: close existing WebSockets as soon as draining
  starts.
- `WebSocketDrain::Timeout(duration)`: keep WebSockets for that duration after
  draining starts, then close them.
- `WebSocketDrain::UntilClosed`: keep the old process alive until every
  WebSocket client disconnects. Non-WebSocket connections still respect
  `drain_timeout`, so a stuck HTTP request, SSE stream, or idle connection does
  not keep the old process alive indefinitely.

The WebSocket timeout is independent of `drain_timeout` for HTTP connections:
an HTTP connection open past `drain_timeout` does not delay closing WebSockets
at their configured timeout.

## SQLite and other databases

During the handoff delay and drain the old and new processes are alive at the
same time because the old process still needs its database for in-flight
requests while the new process starts up. `ruse-restart` handles connections,
not database locking.

SQLite supports this multi-process overlap with WAL mode and a busy timeout:
both processes open the same database file, SQLite serializes writers, and
readers do not block writers. Set `PRAGMA journal_mode=WAL` and a suitable
`PRAGMA busy_timeout` in the app, keep write transactions short, and do not hold
a write transaction across a deployment. If a database library instead acquires
a process-exclusive lock, the new process cannot initialize until the old process
exits; that lock is outside `ruse-restart` and needs either a database that
supports overlapping processes or a way to release the lock before the new
process starts.

## Draining details

`ruse_hyper::serve_with_graceful_shutdown` provides the graceful drain used by
restartable apps and is also available directly. Its
`serve_with_graceful_shutdown_options` variant accepts `DrainOptions` with an
`UpgradeDrain` policy (`Wait`, `Immediate`, or `Timeout`) and an optional hard
`connection_timeout` for non-upgraded connections. On drain, keep-alive
connections close after their current request, in-flight requests finish, and
`connection_timeout` force-closes any non-upgraded connections still open at
the deadline. Upgraded WebSocket handlers follow `UpgradeDrain` independently.