use std::{
    collections::HashMap,
    fmt, io,
    net::{Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{mpsc, watch},
    time::sleep,
};

use crate::{
    Config, RestartError,
    protocol::{
        PROTOCOL_VERSION, SupervisorMessage, WorkerHello, control_reader, read_message,
        write_message,
    },
    state::{StateFile, StateGuard, generate_token, write_state},
};

const ACCEPT_BACKOFF: Duration = Duration::from_secs(1);
const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);

/// Holds the public listener and forwards connections to the active worker.
///
/// Create one with [`Supervisor::bind`], then keep it running with
/// [`Supervisor::run`]. The supervisor itself contains no application code, so
/// it can stay running while the Ruse binary is rebuilt and replaced.
pub struct Supervisor {
    public: TcpListener,
    public_addr: SocketAddr,
    control: TcpListener,
    inner: Arc<Inner>,
    _state: StateGuard,
}

impl fmt::Debug for Supervisor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Supervisor")
            .field("public", &self.public_addr)
            .field("control", &self.control.local_addr().ok())
            .finish_non_exhaustive()
    }
}

impl Supervisor {
    /// Binds a supervisor for `address` with the default [`Config`].
    pub async fn bind<A>(address: A) -> Result<Self, RestartError>
    where
        A: tokio::net::ToSocketAddrs,
    {
        Self::bind_with(address, Config::default()).await
    }

    /// Binds a supervisor for `address` with `config`.
    ///
    /// The public listener is bound first, then a loopback control listener
    /// and the discovery file are created. The discovery file is removed when
    /// the supervisor is dropped.
    pub async fn bind_with<A>(address: A, config: Config) -> Result<Self, RestartError>
    where
        A: tokio::net::ToSocketAddrs,
    {
        let public = TcpListener::bind(address).await?;
        let public_addr = public.local_addr()?;
        let control = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let control_addr = control.local_addr()?;
        let token = generate_token()?;
        let state = StateFile {
            protocol: PROTOCOL_VERSION,
            public: public_addr,
            control: control_addr,
            token: token.clone(),
        };
        let state_guard = write_state(&config.state_dir_path(), &state)?;
        let inner = Arc::new(Inner {
            workers: Mutex::new(Workers::default()),
            token,
            drain_timeout: config.drain_timeout,
        });
        Ok(Self {
            public,
            public_addr,
            control,
            inner,
            _state: state_guard,
        })
    }

    /// The public address the supervisor is listening on.
    pub fn local_addr(&self) -> SocketAddr {
        self.public_addr
    }

    /// Accepts public connections and routes them to registered workers.
    ///
    /// This future runs until it is dropped. Dropping it closes the listeners,
    /// asks connected workers to shut down and removes the discovery file.
    pub async fn run(self) -> Result<(), RestartError> {
        let public = &self.public;
        let control = &self.control;
        let inner = &self.inner;
        loop {
            tokio::select! {
                accepted = public.accept() => match accepted {
                    Ok((stream, _)) => route(Arc::clone(inner), stream),
                    Err(error) if is_connection_error(&error) => {}
                    Err(_) => sleep(ACCEPT_BACKOFF).await,
                },
                accepted = control.accept() => match accepted {
                    Ok((stream, _)) => {
                        let inner = Arc::clone(inner);
                        tokio::spawn(async move {
                            handle_control(inner, stream).await;
                        });
                    }
                    Err(error) if is_connection_error(&error) => {}
                    Err(_) => sleep(ACCEPT_BACKOFF).await,
                },
            }
        }
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        let mut workers = self.inner.lock();
        workers.active = None;
        for (_, worker) in workers.by_id.drain() {
            let _ = worker.commands.send(SupervisorMessage::Shutdown);
            let _ = worker.cancel.send_replace(true);
        }
    }
}

struct Inner {
    workers: Mutex<Workers>,
    token: String,
    drain_timeout: Duration,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, Workers> {
        self.workers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn connection_finished(&self, id: u64) {
        let mut workers = self.lock();
        let Some(worker) = workers.by_id.get_mut(&id) else {
            return;
        };
        worker.active_connections = worker.active_connections.saturating_sub(1);
        if worker.draining && worker.active_connections == 0 && !worker.shutdown_sent {
            worker.shutdown_sent = true;
            let _ = worker.commands.send(SupervisorMessage::Shutdown);
        }
    }

    fn force_drain(&self, id: u64) {
        let mut workers = self.lock();
        let Some(worker) = workers.by_id.get_mut(&id) else {
            return;
        };
        if !worker.draining {
            return;
        }
        let _ = worker.cancel.send_replace(true);
        if worker.active_connections == 0 && !worker.shutdown_sent {
            worker.shutdown_sent = true;
            let _ = worker.commands.send(SupervisorMessage::Shutdown);
        }
    }

    fn worker_disconnected(&self, id: u64) {
        let mut workers = self.lock();
        if let Some(worker) = workers.by_id.remove(&id) {
            if workers.active == Some(id) {
                workers.active = None;
            }
            let _ = worker.cancel.send_replace(true);
        }
    }
}

#[derive(Default)]
struct Workers {
    next_id: u64,
    active: Option<u64>,
    by_id: HashMap<u64, Worker>,
}

struct Worker {
    addr: SocketAddr,
    active_connections: usize,
    draining: bool,
    shutdown_sent: bool,
    commands: mpsc::UnboundedSender<SupervisorMessage>,
    cancel: watch::Sender<bool>,
}

fn route(inner: Arc<Inner>, mut stream: TcpStream) {
    let selected = {
        let mut workers = inner.lock();
        let Some(active) = workers.active else {
            drop(workers);
            reject_unavailable(stream);
            return;
        };
        let Some(worker) = workers.by_id.get_mut(&active) else {
            drop(workers);
            reject_unavailable(stream);
            return;
        };
        worker.active_connections += 1;
        (active, worker.addr, worker.cancel.subscribe())
    };
    let (id, address, mut cancel) = selected;
    tokio::spawn(async move {
        let _ = stream.set_nodelay(true);
        tokio::select! {
            () = async {
                let Ok(mut worker) = TcpStream::connect(address).await else {
                    return;
                };
                let _ = worker.set_nodelay(true);
                let _ = tokio::io::copy_bidirectional(&mut stream, &mut worker).await;
            } => {}
            () = async {
                if *cancel.borrow() {
                    return;
                }
                let _ = cancel.changed().await;
            } => {}
        }
        inner.connection_finished(id);
    });
}

fn reject_unavailable(mut stream: TcpStream) {
    tokio::spawn(async move {
        // Drain the request line first so closing the socket does not send a
        // reset before the client can read the response.
        let mut buffer = [0u8; 1024];
        let _ = tokio::time::timeout(Duration::from_millis(100), stream.read(&mut buffer)).await;
        let _ = stream
            .write_all(
                b"HTTP/1.1 503 Service Unavailable\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
            )
            .await;
    });
}

async fn handle_control(inner: Arc<Inner>, stream: TcpStream) {
    let mut reader = control_reader(stream);
    let Ok(Ok(Some(hello))) =
        tokio::time::timeout(CONTROL_TIMEOUT, read_message::<_, WorkerHello>(&mut reader)).await
    else {
        return;
    };
    if hello.protocol != PROTOCOL_VERSION
        || hello.token != inner.token
        || !hello.worker.ip().is_loopback()
        || hello.worker.port() == 0
    {
        return;
    }

    if write_message(reader.get_mut(), &SupervisorMessage::Accepted)
        .await
        .is_err()
    {
        return;
    }

    let (commands, mut receiver) = mpsc::unbounded_channel();
    let (cancel, _) = watch::channel(false);
    let (id, replaced) = {
        let mut workers = inner.lock();
        let id = workers.next_id;
        workers.next_id = id.wrapping_add(1);
        let replaced = workers.active.replace(id);
        if let Some(old) = replaced
            && let Some(worker) = workers.by_id.get_mut(&old)
        {
            worker.draining = true;
            let _ = worker.commands.send(SupervisorMessage::Drain);
        }
        workers.by_id.insert(
            id,
            Worker {
                addr: hello.worker,
                active_connections: 0,
                draining: false,
                shutdown_sent: false,
                commands,
                cancel,
            },
        );
        (id, replaced)
    };
    if let Some(old) = replaced {
        spawn_drain_timeout(Arc::clone(&inner), old, inner.drain_timeout);
    }

    let mut line = String::new();
    loop {
        tokio::select! {
            command = receiver.recv() => match command {
                Some(message) => {
                    let shutdown = matches!(message, SupervisorMessage::Shutdown);
                    if write_message(reader.get_mut(), &message).await.is_err() {
                        break;
                    }
                    if shutdown {
                        break;
                    }
                }
                None => break,
            },
            read = reader.read_line(&mut line) => match read {
                Ok(0) | Err(_) => break,
                Ok(_) => line.clear(),
            },
        }
    }
    inner.worker_disconnected(id);
}

fn spawn_drain_timeout(inner: Arc<Inner>, id: u64, timeout: Duration) {
    tokio::spawn(async move {
        sleep(timeout).await;
        inner.force_drain(id);
    });
}

fn is_connection_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::Interrupted
    )
}
