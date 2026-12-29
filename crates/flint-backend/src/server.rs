use crate::store::Store;
use anyhow::{Context, Result};
use flint_contracts::config::{BridgeListen, Config, Runtime, RuntimeEndpoints, StateDir};
use flint_contracts::lock::FileLock;
use flint_contracts::protocol::timing::HEARTBEAT_IDLE_TIMEOUT;
use flint_contracts::protocol::{envelope::Payload, *};
use futures_util::SinkExt;
use std::{
    io,
    net::{Ipv4Addr, SocketAddr},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{broadcast, mpsc, oneshot},
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

mod apps;
mod bridge;
mod companion;
mod control;
mod executions;
mod network;
mod peer;
mod shell;
mod state;

use companion::CompanionSupervisor;
use peer::PeerManager;
use shell::LocalShell;
use state::State;

const FIRST_MESSAGE_TIMEOUT: Duration = Duration::from_secs(30);

type Wire = flint_contracts::protocol::framing::Wire<TcpStream>;

#[derive(Debug, thiserror::Error)]
pub enum BindError {
    #[error("another backend owns this runtime")]
    Locked,
    #[error(transparent)]
    Startup(#[from] anyhow::Error),
}

impl From<BindError> for Failure {
    fn from(error: BindError) -> Self {
        match error {
            BindError::Locked => Failure::new(FailureCode::BackendLocked),
            BindError::Startup(error) => Failure::caused_by(FailureCode::InternalError, error.as_ref()),
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("executions are still active")]
pub struct BackendBusy;

impl From<BackendBusy> for Failure {
    fn from(_: BackendBusy) -> Self {
        Failure::new(FailureCode::BackendBusy)
    }
}

pub(crate) struct StateNotifier {
    revision: AtomicU64,
    tx: broadcast::Sender<StateChangedEvent>,
}

impl StateNotifier {
    fn new() -> Self {
        let (tx, _) = broadcast::channel(64);
        Self {
            revision: AtomicU64::new(1),
            tx,
        }
    }

    pub(crate) fn current_revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    pub(crate) fn subscribe(&self) -> (u64, broadcast::Receiver<StateChangedEvent>) {
        let rx = self.tx.subscribe();
        (self.current_revision(), rx)
    }

    pub(crate) fn notify(&self, topics: &[StateTopic]) {
        let revision = self.revision.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = self.tx.send(StateChangedEvent {
            revision,
            topics: topics.iter().map(|t| *t as i32).collect(),
        });
    }
}

struct Shared {
    bound_bridge: SocketAddr,
    timeout: Duration,
    state_dir: StateDir,
    hosts: Arc<flint_hosts::HostRegistry>,
    state: Mutex<State>,
    store: Store,
    shell: LocalShell,
    companions: CompanionSupervisor,
    peers: PeerManager,
    events: StateNotifier,
    shutdown: CancellationToken,
}

#[derive(Clone)]
pub struct BackendHandle(Arc<Shared>);
impl BackendHandle {
    pub(crate) fn status(&self) -> PingResponse {
        PingResponse {
            ready: !self.0.state.lock().unwrap().stopping,
            pid: std::process::id(),
            bridge_addresses: network::bridge_addresses(self.0.bound_bridge.ip()),
            bridge_port: self.0.bound_bridge.port().into(),
        }
    }
    pub(crate) fn notify(&self, topics: &[StateTopic]) {
        self.0.events.notify(topics);
    }
    pub fn request_stop(&self) -> Result<(), BackendBusy> {
        self.begin_stop()?;
        self.0.shutdown.cancel();
        Ok(())
    }
    /// Refuses new work; the caller ends the service once it has replied.
    fn begin_stop(&self) -> Result<(), BackendBusy> {
        let mut state = self.0.state.lock().unwrap();
        if !state.jobs.is_empty() || self.0.shell.active_count() > 0 || self.0.peers.active_remote_executions() > 0 {
            return Err(BackendBusy);
        }
        state.stopping = true;
        Ok(())
    }
}

async fn listen(endpoint: SocketAddr) -> Result<TcpListener> {
    TcpListener::bind(endpoint)
        .await
        .with_context(|| format!("cannot listen on {endpoint}"))
}

async fn bind_bridge(listen: BridgeListen) -> Result<TcpListener> {
    match listen {
        BridgeListen::Exact(endpoint) => self::listen(endpoint).await,
        BridgeListen::Preferred(preferred) => match TcpListener::bind(preferred).await {
            Ok(listener) => Ok(listener),
            Err(error)
                if preferred.port() != 0
                    && matches!(error.kind(), io::ErrorKind::AddrInUse | io::ErrorKind::PermissionDenied) =>
            {
                let fallback = SocketAddr::new(preferred.ip(), 0);
                let listener = TcpListener::bind(fallback)
                    .await
                    .with_context(|| format!("cannot listen on {preferred} or fallback {fallback}"))?;
                let bound = listener.local_addr()?;
                eprintln!(
                    "preferred bridge port {} unavailable ({error}); using {}",
                    preferred.port(),
                    bound.port()
                );
                Ok(listener)
            }
            Err(error) => Err(error).with_context(|| format!("cannot listen on {preferred}")),
        },
    }
}

struct PublishedEndpoints(Runtime);

impl Drop for PublishedEndpoints {
    fn drop(&mut self) {
        let _ = self.0.clear_endpoints();
    }
}

pub struct Backend {
    handle: BackendHandle,
    control: TcpListener,
    bridge: TcpListener,
    // Cleared before `_lease` releases so published endpoints never outlive the lease.
    _endpoints: PublishedEndpoints,
    _lease: FileLock,
}
impl Backend {
    pub async fn bind(config: Config) -> Result<Self, BindError> {
        let runtime = config.state.runtime();
        let lease = runtime
            .claim_backend()
            .context("cannot claim the backend runtime")?
            .ok_or(BindError::Locked)?;
        flint_contracts::config::bridge_token::load_or_create().context("cannot prepare the Bridge token")?;
        let control = listen((Ipv4Addr::LOCALHOST, 0).into()).await?;
        let bridge = bind_bridge(config.bridge_listen).await?;
        let bound_control = control.local_addr().context("cannot read bound control address")?;
        let bound_bridge = bridge.local_addr().context("cannot read bound bridge address")?;
        let store = Store::open(config.state.workflows()).context("cannot open the workflow store")?;
        let hosts = Arc::new(flint_hosts::HostRegistry::load(&config.state));
        let shell = LocalShell::new(config.state.root().to_path_buf());
        let peers = PeerManager::new().context("cannot initialize peer TLS identity")?;
        runtime
            .publish_endpoints(RuntimeEndpoints {
                control: bound_control.port(),
                bridge: bound_bridge.port(),
                tool_dir: std::env::current_exe()
                    .ok()
                    .and_then(|exe| exe.parent().map(std::path::Path::to_path_buf)),
            })
            .context("cannot publish backend endpoints")?;
        let endpoints = PublishedEndpoints(runtime);
        let shared = Shared {
            bound_bridge,
            timeout: config.timeout,
            state_dir: config.state,
            hosts,
            state: Mutex::new(State::default()),
            store,
            shell,
            companions: CompanionSupervisor::default(),
            peers,
            events: StateNotifier::new(),
            shutdown: CancellationToken::new(),
        };
        Ok(Self {
            handle: BackendHandle(Arc::new(shared)),
            control,
            bridge,
            _endpoints: endpoints,
            _lease: lease,
        })
    }
    pub fn handle(&self) -> BackendHandle {
        self.handle.clone()
    }
    pub async fn run(self) -> Result<()> {
        let mut tasks = JoinSet::new();
        let mut sweep = tokio::time::interval(Duration::from_secs(2));
        loop {
            tokio::select! {
                _ = self.handle.0.shutdown.cancelled() => break,
                accepted = self.control.accept() => {
                    let (socket, _) = accepted?; let backend = self.handle.clone();
                    tasks.spawn(async move { if let Err(e) = control::connection(backend, socket).await { eprintln!("control connection: {e:#}"); } });
                }
                accepted = self.bridge.accept() => {
                    let (socket, _) = accepted?; let backend = self.handle.clone();
                    tasks.spawn(async move { if let Err(e) = bridge::connection(backend, socket).await { eprintln!("bridge connection: {e:#}"); } });
                }
                _ = sweep.tick() => {
                    let expired: Vec<_> = self.handle.0.state.lock().unwrap().sessions.iter()
                        .filter(|(_,s)| s.heartbeat.elapsed() > HEARTBEAT_IDLE_TIMEOUT).map(|(id,_)| id.clone()).collect();
                    for id in expired { disconnect(&self.handle, &id); }
                    self.handle.0.companions.sweep();
                    self.handle.0.peers.sweep(&self.handle).await;
                }
                _ = tasks.join_next(), if !tasks.is_empty() => {}
            }
        }
        self.handle.0.peers.shutdown_all(&self.handle).await;
        let ids: Vec<_> = self.handle.0.state.lock().unwrap().sessions.keys().cloned().collect();
        for id in ids {
            disconnect(&self.handle, &id);
        }
        self.handle.0.companions.shutdown_all();
        self.handle.0.shell.terminate_all();
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
        Ok(())
    }
}

fn disconnect(backend: &BackendHandle, session_id: &str) {
    let jobs = backend.0.state.lock().unwrap().remove_session(session_id);
    executions::fail_disconnected(jobs);
    backend.notify(&[StateTopic::Apps]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn preferred_bridge_port_falls_back_when_occupied_and_clears_on_drop() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let occupied_port = occupied.local_addr()?.port();
        let state = StateDir::new(directory.path().into());
        let backend = Backend::bind(Config {
            bridge_listen: BridgeListen::Preferred((Ipv4Addr::LOCALHOST, occupied_port).into()),
            timeout: Duration::from_secs(5),
            state: state.clone(),
        })
        .await?;
        let published = state.runtime().endpoints()?.expect("published endpoints");
        assert_ne!(published.bridge, occupied_port);
        assert_eq!(backend.handle().status().bridge_port, u32::from(published.bridge));
        drop(backend);
        assert_eq!(state.runtime().endpoints()?, None);
        drop(occupied);
        Ok(())
    }
}
