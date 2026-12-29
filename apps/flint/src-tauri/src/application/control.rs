//! Backend lifecycle, observation, and the control request transport.
use super::{Application, Result as ApplicationResult};
use flint_contracts::lock::FileLock;
use flint_contracts::protocol::{envelope::Payload, *};
use futures_util::SinkExt;
use serde::Serialize;
use std::{
    fs::OpenOptions,
    io,
    net::{Ipv4Addr, SocketAddr},
    process::{Command, Stdio},
    time::Duration,
};
use tokio::{net::TcpStream, time::Instant};
use uuid::Uuid;

/// Lifecycle operations handle I/O conditions before they become product failures.
#[derive(Debug, thiserror::Error)]
enum ControlError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Failure(#[from] Failure),
}

impl From<ControlError> for Failure {
    fn from(error: ControlError) -> Self {
        match error {
            ControlError::Failure(failure) => failure,
            ControlError::Io(error) => Failure::caused_by(FailureCode::BackendUnavailable, &error),
        }
    }
}

type Result<T> = std::result::Result<T, ControlError>;

async fn request_until(endpoint: SocketAddr, payload: Payload, deadline: Instant) -> Result<Payload> {
    // The backend bounds its own wait for a host or peer wait request.
    let awaits_host = matches!(&payload, Payload::ExecuteRequest(request) if !request.detach)
        || matches!(
            &payload,
            Payload::AttachRequest(_) | Payload::DetachRequest(_) | Payload::WaitForPeerRequest(_)
        );
    let id = Uuid::new_v4().simple().to_string();
    let send = async {
        let socket = TcpStream::connect(endpoint).await?;
        let mut wire = framed(socket);
        wire.send(envelope(id.clone(), payload)).await?;
        Ok::<_, io::Error>(wire)
    };
    let mut wire = tokio::time::timeout_at(deadline, send)
        .await
        .map_err(|_| Failure::with_message(FailureCode::BackendUnavailable, "backend request timed out"))??;
    let received = if awaits_host {
        read_envelope(&mut wire).await
    } else {
        tokio::time::timeout_at(deadline, read_envelope(&mut wire))
            .await
            .map_err(|_| Failure::with_message(FailureCode::BackendUnavailable, "backend request timed out"))?
    };
    let response = received.map_err(|error| {
        if error.kind() == io::ErrorKind::InvalidData {
            ControlError::Failure(Failure::caused_by(FailureCode::InternalError, &error))
        } else {
            ControlError::Io(error)
        }
    })?;
    if response.request_id != id {
        return Err(Failure::with_message(FailureCode::InternalError, "response request identity mismatch").into());
    }
    match response.payload.unwrap() {
        Payload::Failure(failure) => Err(failure.into()),
        payload => Ok(payload),
    }
}
#[derive(Debug, serde::Serialize, specta::Type)]
pub struct BackendStopped {
    pub stopped_pid: Option<u32>,
}

impl Application {
    /// Observes the backend without starting it or creating runtime files.
    pub async fn backend_status(&self) -> ApplicationResult<Option<PingResponse>> {
        Ok(self.probe(self.deadline()).await?)
    }
    fn deadline(&self) -> Instant {
        Instant::now() + self.config.timeout
    }
    async fn lifecycle(&self, deadline: Instant) -> Result<FileLock> {
        let runtime = self.config.state.runtime();
        loop {
            if let Some(lock) = runtime.try_lifecycle()? {
                return Ok(lock);
            }
            pause(deadline).await?;
        }
    }
    fn control_endpoint(&self) -> Result<Option<SocketAddr>> {
        let endpoints = self.config.state.runtime().endpoints()?;
        Ok(endpoints.map(|endpoints| (Ipv4Addr::LOCALHOST, endpoints.control).into()))
    }
    async fn probe(&self, deadline: Instant) -> Result<Option<PingResponse>> {
        Ok(self.probe_with_endpoint(deadline).await?.map(|(_, status)| status))
    }
    async fn probe_with_endpoint(&self, deadline: Instant) -> Result<Option<(SocketAddr, PingResponse)>> {
        let Some(endpoint) = self.control_endpoint()? else {
            return Ok(None);
        };
        match request_until(endpoint, Payload::PingRequest(PingRequest {}), deadline).await {
            Ok(Payload::PingResponse(ping)) => Ok(Some((endpoint, ping))),
            Ok(_) => Err(Failure::with_message(FailureCode::InternalError, "unexpected ping response").into()),
            Err(ControlError::Io(error)) if error.kind() == io::ErrorKind::ConnectionRefused => Ok(None),
            Err(e) => Err(e),
        }
    }
    pub async fn start_backend(&self) -> ApplicationResult<PingResponse> {
        let deadline = self.deadline();
        let _lifecycle = self.lifecycle(deadline).await?;
        Ok(self.ensure(deadline).await?)
    }
    async fn ensure(&self, deadline: Instant) -> Result<PingResponse> {
        let runtime = self.config.state.runtime();
        let mut child = None;
        if !runtime.backend_running()? {
            let _ = runtime.clear_endpoints();
            child = Some(self.spawn()?);
        } else if let Some(ping) = self.probe(deadline).await?.filter(|p| p.ready) {
            return Ok(ping);
        }
        loop {
            if let Some(ping) = self.probe(deadline).await?.filter(|p| p.ready) {
                return Ok(ping);
            }
            if let Some(child) = child.as_mut() {
                if child.try_wait()?.is_some() {
                    return Err(Failure::with_message(
                        FailureCode::BackendUnavailable,
                        format!(
                            "backend startup failed; see {}",
                            self.config.state.runtime().log_path().display()
                        ),
                    )
                    .into());
                }
            }
            pause(deadline).await?;
        }
    }
    fn spawn(&self) -> io::Result<std::process::Child> {
        let mut command = Command::new(std::env::current_exe()?);
        command.arg("serve");
        command.stdin(Stdio::null());
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.config.state.runtime().log_path())?;
        command.stdout(log.try_clone()?).stderr(log);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // The detached service must not retain the CLI's redirected pipes.
            // Otherwise a shell waiting for EOF can wait for the backend's lifetime.
            unsafe {
                #[link(name = "kernel32")]
                extern "system" {
                    fn GetStdHandle(kind: u32) -> *mut std::ffi::c_void;
                    fn SetHandleInformation(handle: *mut std::ffi::c_void, mask: u32, flags: u32) -> i32;
                }
                for kind in [-10i32, -11, -12] {
                    SetHandleInformation(GetStdHandle(kind as u32), 1, 0);
                }
            }
            command.creation_flags(0x08000000 | 0x00000200);
        }
        command.spawn()
    }
    pub async fn stop_backend(&self) -> ApplicationResult<BackendStopped> {
        let deadline = self.deadline();
        let _lifecycle = self.lifecycle(deadline).await?;
        Ok(self.stop(deadline).await?)
    }
    async fn stop(&self, deadline: Instant) -> Result<BackendStopped> {
        let runtime = self.config.state.runtime();
        let (endpoint, status) = loop {
            if !runtime.backend_running()? {
                let _ = runtime.clear_endpoints();
                return Ok(BackendStopped { stopped_pid: None });
            }
            if let Some(found) = self.probe_with_endpoint(deadline).await? {
                break found;
            }
            pause(deadline).await?;
        };
        let response = request_until(endpoint, Payload::StopBackendRequest(StopBackendRequest {}), deadline).await?;
        if !matches!(response, Payload::StopBackendResponse(_)) {
            return Err(Failure::with_message(FailureCode::InternalError, "invalid shutdown acknowledgement").into());
        }
        loop {
            if !runtime.backend_running()? {
                let _ = runtime.clear_endpoints();
                return Ok(BackendStopped {
                    stopped_pid: Some(status.pid),
                });
            }
            pause(deadline).await?;
        }
    }
}
async fn pause(deadline: Instant) -> Result<()> {
    if Instant::now() >= deadline {
        return Err(Failure::with_message(FailureCode::BackendUnavailable, "backend lifecycle timed out").into());
    }
    tokio::time::sleep_until((Instant::now() + Duration::from_millis(50)).min(deadline)).await;
    Ok(())
}

#[derive(Serialize, specta::Type)]
pub struct Snapshot {
    /// No backend is listening. This is distinct from a running backend with no applications.
    pub backend: Option<PingResponse>,
    pub apps: Vec<App>,
}

impl Application {
    /// Runs the backend service in this process, independently of a desktop window.
    pub async fn serve(&self) -> ApplicationResult<()> {
        let backend = flint_backend::Backend::bind(self.config.clone())
            .await
            .map_err(Failure::from)?;
        let stop = backend.handle();
        let interrupt = tokio::spawn(async move {
            let _ = tokio::signal::ctrl_c().await;
            let _ = stop.request_stop();
        });
        let result = backend
            .run()
            .await
            .map_err(|error| Failure::caused_by(FailureCode::CommandFailed, error.as_ref()));
        interrupt.abort();
        result
    }

    /// Observes the backend without starting it.
    pub async fn snapshot(&self) -> ApplicationResult<Snapshot> {
        let stopped = Snapshot {
            backend: None,
            apps: vec![],
        };
        let Some(backend) = self.backend_status().await? else {
            return Ok(stopped);
        };
        match self.apps(None, None).await {
            Ok(apps) => Ok(Snapshot {
                backend: Some(backend),
                apps,
            }),
            // The backend can stop between the two requests.
            Err(failure) if failure.is(FailureCode::BackendUnavailable) && self.backend_status().await?.is_none() => {
                Ok(stopped)
            }
            Err(failure) => Err(failure),
        }
    }

    pub(super) async fn query<T>(&self, payload: Payload, response: fn(Payload) -> Option<T>) -> ApplicationResult<T> {
        let Some(endpoint) = self.control_endpoint().map_err(Failure::from)? else {
            return Err(Failure::with_message(
                FailureCode::BackendUnavailable,
                "backend is not running",
            ));
        };
        let payload = request_until(endpoint, payload, self.deadline()).await?;
        response(payload).ok_or_else(|| Failure::with_message(FailureCode::InternalError, "invalid backend response"))
    }

    /// Opens a long-lived control stream that pushes `StateChangedEvent` updates whenever backend state changes.
    pub async fn subscribe_state(&self) -> ApplicationResult<StateSubscription> {
        let Some(endpoint) = self.control_endpoint().map_err(Failure::from)? else {
            return Err(Failure::with_message(
                FailureCode::BackendUnavailable,
                "backend is not running",
            ));
        };
        let id = Uuid::new_v4().simple().to_string();
        let connect = async {
            let socket = TcpStream::connect(endpoint).await?;
            let mut wire = framed(socket);
            wire.send(envelope(
                id.clone(),
                Payload::SubscribeStateRequest(SubscribeStateRequest {}),
            ))
            .await?;
            Ok::<_, io::Error>(wire)
        };
        let wire = tokio::time::timeout_at(self.deadline(), connect)
            .await
            .map_err(|_| Failure::with_message(FailureCode::BackendUnavailable, "backend subscribe timed out"))?
            .map_err(|err| Failure::caused_by(FailureCode::BackendUnavailable, &err))?;
        Ok(StateSubscription { wire })
    }
}

pub struct StateSubscription {
    wire: flint_contracts::protocol::framing::Wire<TcpStream>,
}

impl StateSubscription {
    pub async fn next(&mut self) -> Option<StateChangedEvent> {
        loop {
            let env = read_envelope(&mut self.wire).await.ok()?;
            match env.payload {
                Some(Payload::StateChangedEvent(event)) => return Some(event),
                Some(Payload::Failure(_)) | None => return None,
                _ => continue,
            }
        }
    }
}
