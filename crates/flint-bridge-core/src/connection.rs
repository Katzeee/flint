use crate::{
    core::StopCallback,
    execution::{ExecutionStop, run_execution},
    execution_coordinator::ExecutionCoordinator,
    settings::{Identity, SettingsSnapshot},
    state::{BridgeState, Obstacle, ObstacleKind, SessionStatus},
};
use anyhow::{Context, Result};
use flint_contracts::{
    config::{bridge_token, local_bridge_port},
    lock::FileLock,
    protocol::{
        envelope::Payload,
        timing::{HEARTBEAT_ACK_TIMEOUT, HEARTBEAT_INTERVAL},
        *,
    },
};
use futures_util::SinkExt;
use std::{
    convert::Infallible,
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};
use tokio::{net::TcpStream, sync::watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

type Wire = flint_contracts::protocol::framing::Wire<TcpStream>;

async fn connect(address: &str, port: u16) -> Result<Wire> {
    let stream = tokio::time::timeout(Duration::from_secs(10), TcpStream::connect((address, port)))
        .await
        .context("connection timed out")??;
    Ok(framed(stream))
}

async fn read_response(wire: &mut Wire, request_id: &str) -> Result<Payload> {
    let response = tokio::time::timeout(Duration::from_secs(10), read_envelope(wire))
        .await
        .context("response timed out")??;
    anyhow::ensure!(response.request_id == request_id, "handshake request ID mismatch");
    match response.payload.unwrap() {
        Payload::Failure(failure) => Err(failure.into()),
        payload => Ok(payload),
    }
}

async fn read_ack(wire: &mut Wire, request_id: &str) -> Result<()> {
    anyhow::ensure!(
        matches!(read_response(wire, request_id).await?, Payload::Ack(_)),
        "expected acknowledgement"
    );
    Ok(())
}

async fn run_heartbeat(mut wire: Wire) -> Result<Infallible> {
    loop {
        let request_id = Uuid::new_v4().simple().to_string();
        wire.send(envelope(request_id.clone(), Payload::Heartbeat(Heartbeat {})))
            .await?;
        tokio::time::timeout(HEARTBEAT_ACK_TIMEOUT, read_ack(&mut wire, &request_id))
            .await
            .context("heartbeat acknowledgement timed out")??;
        tokio::time::sleep(HEARTBEAT_INTERVAL).await;
    }
}

fn obstacle<E: Into<anyhow::Error>>(kind: ObstacleKind) -> impl FnOnce(E) -> Obstacle {
    move |error| Obstacle {
        kind,
        message: format!("{:#}", error.into()),
    }
}

enum SessionExit {
    ClosedByBackend,
    Stopped,
    Failed(Obstacle),
}

/// Runs one connection session until it fails, is stopped locally, or is closed by the backend.
#[allow(clippy::too_many_arguments)]
async fn run_session(
    identity: &Identity,
    settings_snapshot: &SettingsSnapshot,
    instance_id: &str,
    state: Arc<Mutex<BridgeState>>,
    coordinator: Arc<ExecutionCoordinator>,
    schedule: mpsc::Sender<u64>,
    stop: CancellationToken,
) -> SessionExit {
    let port = settings_snapshot.settings.port.unwrap_or_else(local_bridge_port);
    state.lock().unwrap().set_resolved_port(settings_snapshot, port);
    let mut heartbeat_wire = tokio::select! {
        biased;
        _ = stop.cancelled() => return SessionExit::Stopped,
        connected = connect(&settings_snapshot.settings.address, port) => match connected.map_err(obstacle(ObstacleKind::Unreachable)) {
            Ok(wire) => wire,
            Err(obs) => return SessionExit::Failed(obs),
        },
    };
    let (registered_runtime, registered_session) = state.lock().unwrap().registration_snapshot();
    let execution_wire = tokio::select! {
        biased;
        _ = stop.cancelled() => return SessionExit::Stopped,
        registered = register(
            identity,
            settings_snapshot,
            port,
            instance_id,
            &registered_runtime,
            &registered_session,
            &mut heartbeat_wire,
        ) => match registered.map_err(obstacle(ObstacleKind::Registration)) {
            Ok(wire) => wire,
            Err(obs) => return SessionExit::Failed(obs),
        },
    };
    if let Err(obs) = state
        .lock()
        .unwrap()
        .complete_registration(settings_snapshot)
        .map_err(obstacle(ObstacleKind::Registration))
    {
        return SessionExit::Failed(obs);
    }
    let heartbeat = run_heartbeat(heartbeat_wire);
    let execution = run_execution(
        execution_wire,
        state.clone(),
        coordinator,
        schedule,
        registered_runtime,
        registered_session,
        stop,
    );
    tokio::select! {
        Err(message) = heartbeat => SessionExit::Failed(obstacle(ObstacleKind::Lost)(message)),
        result = execution => match result {
            Ok(ExecutionStop::ClosedByBackend) => SessionExit::ClosedByBackend,
            Ok(ExecutionStop::Stopped) => SessionExit::Stopped,
            Err(message) => SessionExit::Failed(obstacle(ObstacleKind::Lost)(message)),
        },
    }
}

/// Registers the instance on the heartbeat connection, then opens its execution channel.
async fn register(
    identity: &Identity,
    settings_snapshot: &SettingsSnapshot,
    port: u16,
    instance_id: &str,
    runtime_version: &str,
    session_status: &SessionStatus,
    heartbeat_wire: &mut Wire,
) -> Result<Wire> {
    let token = match settings_snapshot.settings.token.as_str() {
        "" => bridge_token::read().context("cannot read this machine's Bridge token")?,
        token => token.into(),
    };
    let (wire_session_state, wire_session_reason) = session_status.to_wire();
    let request_id = Uuid::new_v4().simple().to_string();
    heartbeat_wire
        .send(envelope(
            request_id.clone(),
            Payload::RegisterInstance(RegisterInstance {
                pid: identity.pid,
                name: settings_snapshot.settings.name.clone(),
                host: identity.host.clone(),
                instance_id: instance_id.into(),
                runtime_version: runtime_version.into(),
                bridge_version: env!("CARGO_PKG_VERSION").into(),
                token,
                session_state: wire_session_state as i32,
                session_reason: wire_session_reason,
            }),
        ))
        .await?;
    let Payload::SessionRegistered(registered) = read_response(heartbeat_wire, &request_id).await? else {
        anyhow::bail!("expected session registration");
    };
    let mut execution_wire = connect(&settings_snapshot.settings.address, port).await?;
    let request_id = Uuid::new_v4().simple().to_string();
    execution_wire
        .send(envelope(
            request_id.clone(),
            Payload::RegisterExecutionChannel(RegisterExecutionChannel {
                session_id: registered.session_id,
            }),
        ))
        .await?;
    read_ack(&mut execution_wire, &request_id).await?;
    Ok(execution_wire)
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run(
    instance_id: String,
    identity: Identity,
    mut settings: watch::Receiver<Arc<SettingsSnapshot>>,
    state: Arc<Mutex<BridgeState>>,
    coordinator: Arc<ExecutionCoordinator>,
    schedule: mpsc::Sender<u64>,
    stop: CancellationToken,
    reconnect: Arc<tokio::sync::Notify>,
    on_stop: Arc<Mutex<Option<StopCallback>>>,
    claim: Arc<Mutex<Option<FileLock>>>,
) {
    let mut delay = 0;
    while !stop.is_cancelled() {
        let current = settings.borrow_and_update().clone();
        let mut changed = false;
        let mut requested = false;
        let mut closed_by_backend = false;
        let mut stopped_locally = false;
        let obstacle = tokio::select! {
            biased;
            change = settings.changed() => {
                changed = change.is_ok();
                None
            },
            exit = run_session(
                &identity,
                &current,
                &instance_id,
                state.clone(),
                coordinator.clone(),
                schedule.clone(),
                stop.clone(),
            ) => match exit {
                SessionExit::ClosedByBackend => {
                    closed_by_backend = true;
                    None
                }
                SessionExit::Stopped => {
                    stopped_locally = true;
                    None
                }
                SessionExit::Failed(obstacle) => Some(obstacle),
            },
            _ = reconnect.notified() => {
                requested = true;
                None
            },
        };
        if stopped_locally {
            break;
        }
        if closed_by_backend {
            let callback = {
                state.lock().unwrap().stop();
                on_stop.lock().unwrap().take()
            };
            // Release the process claim before exiting so a follow-up attach --force cannot race it.
            claim.lock().unwrap().take();
            stop.cancel();
            if let Some((context, cb)) = callback {
                let _ = std::thread::Builder::new()
                    .name("flint-bridge-remote-stop".into())
                    .spawn(move || unsafe { cb(context) });
            }
            break;
        }
        let failed = obstacle.is_some() && !stop.is_cancelled();
        state
            .lock()
            .unwrap()
            .finish_session(&current, obstacle.filter(|_| failed));
        if stop.is_cancelled() {
            break;
        }
        if changed || requested || settings.has_changed().unwrap_or(false) {
            delay = 0;
            continue;
        }
        delay = if failed { (delay * 2 + 1).min(10) } else { 0 };
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(delay)) => {},
            _ = settings.changed() => {
                delay = 0;
            },
            _ = reconnect.notified() => {
                delay = 0;
            },
            _ = stop.cancelled() => break,
        }
    }
}
