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

Configure the returned builder before awaiting it. Restart-specific
options are methods on the builder; `ruse_hyper` server options are composed
through `configure` so every current and future `ruse_hyper::Serve` builder
method is available without being duplicated by `ruse-restart`:

```rust
use std::time::Duration;
use ruse_restart::{DrainOptions, UpgradeDrain};

ruse_restart::serve("0.0.0.0:3000", router)
    .state_dir("/run/my-app")
    .handoff_delay(Duration::from_millis(500))
    .configure(|serve| {
        serve.drain_options(
            DrainOptions::new()
                .upgrades(UpgradeDrain::Timeout(Duration::from_secs(30)))
                .connection_timeout(Duration::from_secs(10)),
        )
    })
    .await
    .unwrap();
```

`ruse_restart::serve` returns a `#[must_use]` future: nothing starts until it
is awaited (or spawned/polled).

Restart-specific options:

- `state_dir`: directory shared by old and new builds for discovery files and
  the Unix control socket. Defaults to `ruse-restart` in `XDG_RUNTIME_DIR`,
  `XDG_STATE_HOME`, or `$HOME/.local/state` on Unix, under
  `LOCALAPPDATA` on Windows, or a per-user fallback in the system temporary
  directory. On Unix it is created/verified as owner-only (0700), and discovery
  files are owner-only (0600). On Windows the state directory receives a
  protected owner-only DACL and discovery files are validated before use. Keep
  the path short on Unix because Unix socket paths have a small length limit.
- `handoff_delay`: how long a new process must stay connected after reporting
  ready before the old one commits and starts draining (default 2 seconds).
  During this window both processes serve from the shared listener; if the new
  process crashes, the old one stays active, and if the old process dies, the
  new one takes over ownership. The active old process reports its own delay in
  the listener handshake, so builds may use different values.

By default `ruse-restart` applies a 30-second connection timeout and a
30-second WebSocket timeout through `DrainOptions`. Override those, or any
other server setting, in `configure`.

## WebSocket drain policy

Existing WebSockets are kept through the handoff delay. Configure what happens
when the old process starts draining through the underlying server builder,
for example `.configure(|serve| serve.upgrades(UpgradeDrain::Immediate))`.
The available `UpgradeDrain` policies are:

- `UpgradeDrain::Wait`: wait for existing WebSockets to close on their own.
- `UpgradeDrain::Immediate`: close existing WebSockets as soon as draining
  starts.
- `UpgradeDrain::Timeout(duration)`: keep WebSockets for that duration after
  draining starts, then close them.

Non-WebSocket connections are bounded independently with
`connection_timeout`. The WebSocket timeout is independent of the HTTP
connection timeout: an HTTP connection open past its timeout does not delay
closing WebSockets at their configured timeout. `upgrade_close_grace` controls
how long a draining WebSocket handler may take to flush a close frame after its
drain timeout.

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
configure it on the `ruse_hyper::serve` builder. `ruse-restart` uses the same
builder primitives and attaches its own shutdown signal after the `configure`
closure runs.

```rust
ruse_hyper::serve("0.0.0.0:3000", router)
    .graceful_shutdown(async { /* resolve when shutdown begins */ })
    .upgrades(UpgradeDrain::Immediate)
    .connection_timeout(Duration::from_secs(10))
    .await
    .unwrap();
```

On drain, keep-alive connections close after their current request, in-flight
requests finish, and `connection_timeout` force-closes any non-upgraded
connections still open at the deadline. Upgraded WebSocket handlers follow
`UpgradeDrain` independently.
