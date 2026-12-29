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
4. After the delay the old process sends a commit; the new process atomically
   adopts ownership in the discovery file and confirms it. Once the old process
   verifies the record it stops accepting, drains its existing connections
   according to the drain policy, and exits. Retired processes do not keep
   consuming memory. If the old process dies before commit, the new process
   takes ownership of the listener it already received.

Connections are served directly by `ruse-hyper`, not proxied, so streaming,
SSE, WebSockets and keep-alive behave as usual. This works on Linux, macOS and
Windows, and needs no service manager or extra binary.

## Try it

Pass `ruse_restart::handoff` as the listener to `ruse_hyper::serve`:

```rust
#[tokio::main]
async fn main() {
    let router = build_router().await;
    ruse_hyper::serve(
        ruse_restart::handoff("0.0.0.0:3000"),
        router,
    )
    .await
    .unwrap();
}
```

Run the app normally. To deploy a new build, start the new binary while the old
one is still running. The new process takes the listener and becomes active; the
old process drains and exits. When `serve` resolves, the app's `main` can return
to end the retired process (any cleanup after `.await` runs then).

Pass `ruse_restart::handoff(...)` as the listener to `ruse_hyper::serve`;
server options stay on the `ruse_hyper::Serve` builder, so every current and
future server option works without being duplicated by `ruse-restart`:

```rust
use std::time::Duration;
use ruse_hyper::UpgradeDrain;

ruse_hyper::serve(
    ruse_restart::handoff("0.0.0.0:3000")
        .state_dir("/run/my-app")
        .handoff_delay(Duration::from_millis(500)),
    router,
)
.upgrades(UpgradeDrain::Timeout(Duration::from_secs(30)))
.connection_timeout(Duration::from_secs(10))
.await
.unwrap();
```

Restart-specific options:

- `state_dir`: directory shared by old and new builds for discovery files and
  the Unix control socket. Defaults to `ruse-restart` in `XDG_RUNTIME_DIR`,
  `XDG_STATE_HOME`, or `$HOME/.local/state` on Unix, under
  `LOCALAPPDATA` on Windows, or a per-user fallback in the system temporary
  directory. On Unix, when that default path is too long for the control
  socket, the default becomes a short deterministic directory
  (`ruse-<uid>-<hash>`) under the system temporary directory; an explicit
  `state_dir` that is too long fails at startup with an error naming the path
  and the limit. Unix socket paths are limited to 107 bytes on Linux and 103
  bytes on other Unix targets, including the `s-<16 hex>.sock` control socket
  filename. On Unix the directory is created/verified as owner-only (0700),
  and discovery files are owner-only (0600). On Windows the state directory
  receives a protected owner-only DACL and discovery files are validated
  before use.
- `handoff_delay`: how long a new process must stay connected after reporting
  ready before the old one commits and starts draining (default 2 seconds).
  During this window both processes serve from the shared listener; if the new
  process crashes, the old one stays active, and if the old process dies, the
  new one takes over ownership. The active old process reports its own delay in
  the listener handshake, so builds may use different values.

## WebSocket drain policy

Existing WebSockets are kept through the handoff delay. Configure draining on
the `ruse_hyper::Serve` builder, for example
`.upgrades(UpgradeDrain::Immediate)` or
`.drain_options(DrainOptions::new()...)`. The `UpgradeDrain` policies are:

- `UpgradeDrain::Wait` (default): wait for existing WebSockets to close on their own.
- `UpgradeDrain::Immediate`: close existing WebSockets as soon as draining starts.
- `UpgradeDrain::Timeout(duration)`: keep WebSockets for that duration after
  draining starts, then close them.

Non-WebSocket connections are bounded independently with `connection_timeout`.
The WebSocket timeout is independent of the HTTP connection timeout: an HTTP
connection open past its timeout does not delay closing WebSockets at their
configured timeout. `upgrade_close_grace` controls how long a draining
WebSocket handler may take to flush a close frame after its drain timeout. The
restart lifecycle triggers the server's graceful drain when a handoff commits;
`ruse_hyper` builder defaults apply unless overridden.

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

Graceful shutdown lives in `ruse-hyper` and is usable without restarts:

```rust
ruse_hyper::serve("0.0.0.0:3000", router)
    .graceful_shutdown(async { /* resolve when shutdown begins */ })
    .upgrades(UpgradeDrain::Immediate)
    .connection_timeout(Duration::from_secs(10))
    .await
    .unwrap();
```

`serve` returns a `#[must_use]` builder/future; nothing starts until awaited.
On drain, keep-alive connections close after their current request, in-flight
requests finish, and `connection_timeout` force-closes any non-upgraded
connections still open at the deadline. Upgraded WebSocket handlers follow
`UpgradeDrain` independently.
