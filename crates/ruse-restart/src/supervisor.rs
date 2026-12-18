use std::{
    collections::HashMap,
    fmt, io,
    net::{Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{mpsc, watch},
    task::JoinHandle,
    time::sleep,
};

use crate::{
    Config, RestartError,
    protocol::{
        PROTOCOL_VERSION, SupervisorMessage, WorkerHello, WorkerMessage, WorkerWebSocketDrain,
        control_reader, read_message, write_message,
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
            handoff_delay: config.handoff_delay,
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
        workers.standby = None;
        for (_, worker) in workers.by_id.drain() {
            if let Some(task) = worker.drain_task {
                task.abort();
            }
            if let Some(task) = worker.handoff_task {
                task.abort();
            }
            let _ = worker.commands.send(SupervisorMessage::Shutdown);
            let _ = worker.cancel.send_replace(true);
        }
    }
}

struct Inner {
    workers: Mutex<Workers>,
    token: String,
    drain_timeout: Duration,
    handoff_delay: Duration,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, Workers> {
        self.workers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Promotes a ready worker to active and puts the previous active worker
    /// on standby until the handoff delay elapses.
    fn activate(self: &Arc<Self>, id: u64) {
        let (retire, commit_standby) = {
            let mut workers = self.lock();
            let Some(worker) = workers.by_id.get(&id) else {
                return;
            };
            if worker.role != Role::Pending {
                return;
            }

            let previous_active = workers.active.replace(id);
            let mut retire = Vec::new();
            if let Some(old_standby) = workers.standby.take()
                && Some(old_standby) != previous_active
            {
                retire.push(old_standby);
            }
            if let Some(old_id) = previous_active
                && let Some(old) = workers.by_id.get_mut(&old_id)
                && old.role == Role::Active
            {
                old.role = Role::Standby;
                if let Some(task) = old.handoff_task.take() {
                    task.abort();
                }
                workers.standby = Some(old_id);
            }
            if let Some(worker) = workers.by_id.get_mut(&id) {
                worker.role = Role::Active;
            }
            (retire, workers.standby.is_some())
        };

        for old in retire {
            self.retire_standby(old);
        }
        if commit_standby {
            let inner = Arc::clone(self);
            let delay = self.handoff_delay;
            let handle = tokio::spawn(async move {
                sleep(delay).await;
                inner.commit_handoff(id);
            });
            let mut workers = self.lock();
            if let Some(worker) = workers.by_id.get_mut(&id)
                && worker.role == Role::Active
            {
                if let Some(old) = worker.handoff_task.replace(handle) {
                    old.abort();
                }
                return;
            }
            handle.abort();
        }
    }

    fn commit_handoff(self: &Arc<Self>, active_id: u64) {
        let standby = {
            let workers = self.lock();
            if workers.active != Some(active_id) {
                return;
            }
            workers.standby.filter(|standby| {
                workers
                    .by_id
                    .get(standby)
                    .is_some_and(|worker| worker.role == Role::Standby)
            })
        };
        if let Some(standby) = standby {
            self.retire_standby(standby);
        }
    }

    fn retire_standby(self: &Arc<Self>, id: u64) {
        let (timeout, no_connections) = {
            let mut workers = self.lock();
            if workers.standby == Some(id) {
                workers.standby = None;
            }
            let Some(worker) = workers.by_id.get_mut(&id) else {
                return;
            };
            if worker.role != Role::Standby {
                return;
            }
            worker.role = Role::Draining;
            if let Some(task) = worker.handoff_task.take() {
                task.abort();
            }
            let _ = worker.commands.send(SupervisorMessage::Drain);
            let timeout = match worker.websocket_drain {
                Some(policy) => policy.force_drain_timeout(self.drain_timeout),
                None => Some(self.drain_timeout),
            };
            (timeout, worker.active_connections == 0)
        };

        if no_connections {
            let mut workers = self.lock();
            if let Some(worker) = workers.by_id.get_mut(&id)
                && worker.role == Role::Draining
                && !worker.shutdown_sent
            {
                worker.shutdown_sent = true;
                let _ = worker.commands.send(SupervisorMessage::Shutdown);
            }
        }

        if let Some(timeout) = timeout {
            let inner = Arc::clone(self);
            let handle = tokio::spawn(async move {
                sleep(timeout).await;
                inner.force_drain(id);
            });
            let mut workers = self.lock();
            if let Some(worker) = workers.by_id.get_mut(&id)
                && worker.role == Role::Draining
            {
                if let Some(old) = worker.drain_task.replace(handle) {
                    old.abort();
                }
                return;
            }
            handle.abort();
        }
    }

    fn connection_finished(&self, id: u64) {
        let mut workers = self.lock();
        let Some(worker) = workers.by_id.get_mut(&id) else {
            return;
        };
        worker.active_connections = worker.active_connections.saturating_sub(1);
        if worker.role == Role::Draining && worker.active_connections == 0 && !worker.shutdown_sent
        {
            worker.shutdown_sent = true;
            let _ = worker.commands.send(SupervisorMessage::Shutdown);
            if let Some(task) = worker.drain_task.take() {
                task.abort();
            }
        }
    }

    fn force_drain(&self, id: u64) {
        let mut workers = self.lock();
        let Some(worker) = workers.by_id.get_mut(&id) else {
            return;
        };
        if worker.role != Role::Draining {
            return;
        }
        let _ = worker.cancel.send_replace(true);
        if worker.active_connections == 0 && !worker.shutdown_sent {
            worker.shutdown_sent = true;
            let _ = worker.commands.send(SupervisorMessage::Shutdown);
        }
    }

    fn worker_disconnected(self: &Arc<Self>, id: u64) {
        let mut workers = self.lock();
        let Some(worker) = workers.by_id.remove(&id) else {
            return;
        };
        if let Some(task) = worker.drain_task {
            task.abort();
        }
        if let Some(task) = worker.handoff_task {
            task.abort();
        }
        let _ = worker.cancel.send_replace(true);

        if workers.active == Some(id) {
            if let Some(standby_id) = workers.standby.take()
                && let Some(standby) = workers.by_id.get_mut(&standby_id)
                && standby.role == Role::Standby
            {
                standby.role = Role::Active;
                workers.active = Some(standby_id);
                return;
            }
            workers.active = None;
        } else if workers.standby == Some(id) {
            workers.standby = None;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Pending,
    Active,
    Standby,
    Draining,
}

#[derive(Default)]
struct Workers {
    next_id: u64,
    active: Option<u64>,
    standby: Option<u64>,
    by_id: HashMap<u64, Worker>,
}

struct Worker {
    addr: SocketAddr,
    role: Role,
    active_connections: usize,
    shutdown_sent: bool,
    websocket_drain: Option<WorkerWebSocketDrain>,
    commands: mpsc::UnboundedSender<SupervisorMessage>,
    cancel: watch::Sender<bool>,
    drain_task: Option<JoinHandle<()>>,
    handoff_task: Option<JoinHandle<()>>,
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
    let id = {
        let mut workers = inner.lock();
        let id = workers.next_id;
        workers.next_id = id.wrapping_add(1);
        workers.by_id.insert(
            id,
            Worker {
                addr: hello.worker,
                role: Role::Pending,
                active_connections: 0,
                shutdown_sent: false,
                websocket_drain: hello.websocket_drain,
                commands,
                cancel,
                drain_task: None,
                handoff_task: None,
            },
        );
        id
    };

    let mut ready_timeout = Box::pin(sleep(CONTROL_TIMEOUT));
    let mut ready = false;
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
            read = read_message::<_, WorkerMessage>(&mut reader) => match read {
                Ok(Some(WorkerMessage::Ready)) => {
                    if !ready {
                        ready = true;
                        inner.activate(id);
                    }
                }
                Ok(None) | Err(_) => break,
            },
            () = &mut ready_timeout, if !ready => break,
        }
    }
    inner.worker_disconnected(id);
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
