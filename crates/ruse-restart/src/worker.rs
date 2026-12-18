use std::{
    net::{Ipv4Addr, SocketAddr},
    path::Path,
    time::Duration,
};

use ruse::Router;
use ruse_hyper::UpgradeDrain;
use tokio::{
    net::{TcpListener, TcpStream, ToSocketAddrs, lookup_host},
    sync::oneshot,
    time::timeout,
};

use crate::{
    Config, RestartError, WebSocketDrain,
    protocol::{
        PROTOCOL_VERSION, SupervisorMessage, WorkerHello, WorkerMessage, WorkerWebSocketDrain,
        control_reader, read_message, write_message,
    },
    state::{StateFile, read_state, remove_if_token, state_path},
};

const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);

/// Registers this Ruse app as a worker with the running [`Supervisor`](crate::Supervisor)
/// for `address` and serves the router through it.
///
/// `address` is the public address the supervisor was started with; it is used
/// to find the supervisor's discovery file. The router is validated before
/// anything else, so an invalid router fails without connecting, and no
/// handoff begins until the worker has started serving and reported ready.
///
/// The returned future resolves when the supervisor tells this worker to shut
/// down, which happens when a newer worker takes over and every connection to
/// this worker has drained (or the drain policy has elapsed). The process can
/// then exit normally.
///
/// ```no_run
/// # use ruse::Router;
/// # async fn router() -> Router { Router::new() }
/// # async fn run() {
/// ruse_restart::serve("0.0.0.0:3000", router().await).await.unwrap();
/// # }
/// ```
///
/// # Errors
///
/// Returns [`RestartError::Validation`] if the router is invalid,
/// [`RestartError::Io`] if binding or connecting fails, and
/// [`RestartError::NoSupervisor`] if no supervisor is running for `address`.
/// Start one with `ruse-supervisor --listen <address>` before starting the app.
pub async fn serve<A>(address: A, router: Router) -> Result<(), RestartError>
where
    A: ToSocketAddrs,
{
    serve_with(address, router, Config::default()).await
}

/// Like [`serve`], with a custom [`Config`].
///
/// Workers use [`Config::state_dir`] to find the supervisor and
/// [`Config::websocket_drain`] to control how existing `WebSocket`s drain. The
/// supervisor's drain timeout and handoff delay come from its own
/// configuration.
///
/// # Errors
///
/// Same as [`serve`].
pub async fn serve_with<A>(address: A, router: Router, config: Config) -> Result<(), RestartError>
where
    A: ToSocketAddrs,
{
    router.validate()?;
    let candidates: Vec<SocketAddr> = lookup_host(address).await?.collect();
    let state_dir = config.state_dir_path();
    let (state, mut stream) = find_supervisor(&state_dir, &candidates).await?;

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let worker = listener.local_addr()?;
    let hello = WorkerHello {
        protocol: PROTOCOL_VERSION,
        token: state.token,
        worker,
        pid: std::process::id(),
        websocket_drain: config.websocket_drain.map(WorkerWebSocketDrain::from),
    };
    write_message(&mut stream, &hello).await?;

    let mut reader = control_reader(stream);
    let accepted = match timeout(
        CONTROL_TIMEOUT,
        read_message::<_, SupervisorMessage>(&mut reader),
    )
    .await
    {
        Ok(Ok(Some(message))) => message,
        Ok(Ok(None)) => {
            return Err(RestartError::Protocol(
                "the supervisor closed the control connection".into(),
            ));
        }
        Ok(Err(error)) => return Err(RestartError::Io(error)),
        Err(_) => {
            return Err(RestartError::Protocol(
                "the supervisor did not answer in time".into(),
            ));
        }
    };
    if !matches!(accepted, SupervisorMessage::Accepted) {
        return Err(RestartError::Protocol(
            "the supervisor refused the worker".into(),
        ));
    }

    let upgrade_drain = match config.websocket_drain {
        None | Some(WebSocketDrain::UntilClosed) => UpgradeDrain::Wait,
        Some(WebSocketDrain::Immediate) => UpgradeDrain::Immediate,
        Some(WebSocketDrain::Timeout(timeout)) => UpgradeDrain::Timeout(timeout),
    };
    let (drain_tx, drain_rx) = oneshot::channel();
    let mut drain_tx = Some(drain_tx);
    let server = ruse_hyper::serve_with_graceful_shutdown_options(
        listener,
        router,
        async move {
            let _ = drain_rx.await;
        },
        upgrade_drain,
    );
    tokio::pin!(server);

    write_message(reader.get_mut(), &WorkerMessage::Ready).await?;

    loop {
        tokio::select! {
            result = &mut server => return result.map_err(RestartError::from),
            message = read_message::<_, SupervisorMessage>(&mut reader) => match message {
                Ok(Some(SupervisorMessage::Drain)) => {
                    if let Some(sender) = drain_tx.take() {
                        let _ = sender.send(());
                    }
                }
                Ok(Some(SupervisorMessage::Shutdown) | None) => return Ok(()),
                Ok(Some(SupervisorMessage::Accepted)) => {}
                Err(error) => return Err(RestartError::Io(error)),
            },
        }
    }
}

async fn find_supervisor(
    state_dir: &Path,
    candidates: &[SocketAddr],
) -> Result<(StateFile, TcpStream), RestartError> {
    for address in candidates {
        let path = state_path(state_dir, *address);
        let state = match read_state(&path) {
            Ok(Some(state)) => state,
            Ok(None) => continue,
            Err(_) => {
                let _ = std::fs::remove_file(&path);
                continue;
            }
        };
        if state.protocol != PROTOCOL_VERSION {
            return Err(RestartError::Protocol(format!(
                "the supervisor for {address} speaks protocol {}, expected {PROTOCOL_VERSION}",
                state.protocol
            )));
        }
        match TcpStream::connect(state.control).await {
            Ok(stream) => return Ok((state, stream)),
            Err(_) => remove_if_token(&path, &state.token),
        }
    }
    Err(RestartError::NoSupervisor {
        addresses: candidates.to_vec(),
    })
}
