//! Single owner of Companion Bridge subprocesses, loopback control protocol, and per-instance attach locks.

use anyhow::{Context, Result, bail, ensure};
use flint_contracts::{
    config::StateDir,
    host_settings::HostSettings,
    instance::TargetProcess,
    protocol::{Failure, FailureCode},
};
use flint_hosts::{
    CompanionAttach, CompanionCommand, CompanionPrepareError, CompanionTarget, os::job::ProcessJobHandle,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;

/// Outcome of a control-channel RPC to a running Companion subprocess.
#[derive(Debug, thiserror::Error)]
enum ControlError {
    /// The Companion answered cleanly on a synchronized channel and refused the request
    /// (for example, while executing host code). The Companion remains reusable.
    #[error("{0}")]
    Rejected(String),
    /// A transport, timeout, EOF, JSON decode, or response-ID error left the control stream
    /// out of sync. The Companion has been terminated and must not be reused.
    #[error(transparent)]
    Broken(#[from] anyhow::Error),
}

#[derive(Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum ControlRequest {
    Start {
        id: String,
        target: CompanionTarget,
        context: Map<String, Value>,
        settings: HostSettings,
    },
    #[allow(dead_code)]
    StartSession {
        id: String,
    },
    RestartSession {
        id: String,
    },
    ApplySettings {
        id: String,
        settings: HostSettings,
    },
    Detach {
        id: String,
    },
    Shutdown {
        id: String,
    },
}

#[derive(Deserialize)]
struct ControlResponse {
    id: String,
    ok: bool,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Deserialize)]
struct HandshakeMessage {
    auth: String,
}

/// A live Companion Bridge subprocess supervised by the backend through an isolated
/// loopback control socket (separate from user code's stdin/stdout) and an OS job handle.
pub(super) struct CompanionProcess {
    child: Child,
    job: ProcessJobHandle,
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    stderr_path: PathBuf,
}

impl CompanionProcess {
    fn launch(command_spec: &CompanionCommand, timeout: Duration) -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).context("cannot bind companion control socket")?;
        let control_port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;
        let token = Uuid::new_v4().simple().to_string();

        let stderr_dir = std::env::temp_dir().join("flint-companion");
        std::fs::create_dir_all(&stderr_dir)?;
        let stderr_path = stderr_dir.join(format!("companion-{}.stderr.log", Uuid::new_v4().simple()));
        let stderr_file = std::fs::File::create(&stderr_path)?;

        let mut command = Command::new(&command_spec.executable);
        command
            .args(&command_spec.args)
            .env("FLINT_COMPANION_PORT", control_port.to_string())
            .env("FLINT_COMPANION_TOKEN", &token)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr_file);

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            command.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = command
            .spawn()
            .with_context(|| format!("cannot spawn companion {}", command_spec.executable.display()))?;
        let job = ProcessJobHandle::attach_child(&child)?;

        let deadline = Instant::now() + timeout;
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if let Some(status) = child.try_wait()? {
                        let stderr = read_stderr(&stderr_path);
                        let _ = std::fs::remove_file(&stderr_path);
                        bail!(
                            "companion process exited before connecting (status {status}){}",
                            format_stderr(&stderr)
                        );
                    }
                    if Instant::now() >= deadline {
                        let _ = job.terminate();
                        let _ = child.wait();
                        let stderr = read_stderr(&stderr_path);
                        let _ = std::fs::remove_file(&stderr_path);
                        bail!("companion control handshake timed out{}", format_stderr(&stderr));
                    }
                    std::thread::sleep(Duration::from_millis(15));
                }
                Err(error) => {
                    let _ = job.terminate();
                    let _ = child.wait();
                    let _ = std::fs::remove_file(&stderr_path);
                    return Err(error).context("companion control accept failed");
                }
            }
        };
        drop(listener);

        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        let writer = stream.try_clone()?;
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        let read = reader.read_line(&mut line).context("companion handshake closed")?;
        ensure!(read > 0, "companion closed control socket before authenticating");
        let handshake: HandshakeMessage = serde_json::from_str(line.trim()).context("invalid companion handshake")?;
        if handshake.auth != token {
            let _ = job.terminate();
            let _ = child.wait();
            let _ = std::fs::remove_file(&stderr_path);
            bail!("companion control token mismatch");
        }

        Ok(Self {
            child,
            job,
            reader,
            writer,
            stderr_path,
        })
    }

    pub(super) fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub(super) fn stderr_summary(&self) -> String {
        format_stderr(&read_stderr(&self.stderr_path))
    }

    fn apply_settings(
        &mut self,
        request_id: &str,
        settings: HostSettings,
        timeout: Duration,
    ) -> std::result::Result<(), ControlError> {
        self.send_request(
            &ControlRequest::ApplySettings {
                id: request_id.to_owned(),
                settings,
            },
            timeout,
        )
    }

    fn restart_session(&mut self, request_id: &str, timeout: Duration) -> std::result::Result<(), ControlError> {
        self.send_request(
            &ControlRequest::RestartSession {
                id: request_id.to_owned(),
            },
            timeout,
        )
    }

    fn detach_and_reclaim(&mut self, timeout: Duration) {
        let id = Uuid::new_v4().simple().to_string();
        let _ = self.send_request(&ControlRequest::Detach { id }, timeout);
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            if !self.is_alive() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        self.terminate();
    }

    fn shutdown(&mut self, timeout: Duration) {
        let id = Uuid::new_v4().simple().to_string();
        let _ = self.send_request(&ControlRequest::Shutdown { id }, timeout);
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if !self.is_alive() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        self.terminate();
    }

    pub(super) fn terminate(&mut self) {
        let _ = self.job.terminate();
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.job.release();
        let _ = std::fs::remove_file(&self.stderr_path);
    }

    fn send_request(&mut self, request: &ControlRequest, timeout: Duration) -> std::result::Result<(), ControlError> {
        let expected_id = match request {
            ControlRequest::Start { id, .. }
            | ControlRequest::StartSession { id }
            | ControlRequest::RestartSession { id }
            | ControlRequest::ApplySettings { id, .. }
            | ControlRequest::Detach { id }
            | ControlRequest::Shutdown { id } => id.as_str(),
        };
        match self.exchange(request, expected_id, timeout) {
            Ok(response) => {
                if !response.ok {
                    return Err(ControlError::Rejected(
                        response
                            .error
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| "companion rejected request".into()),
                    ));
                }
                Ok(())
            }
            Err(error) => {
                // Any transport, timeout, decode, or ID-mismatch failure leaves the line stream
                // unsynchronized; terminate immediately so callers never reuse a poisoned channel.
                self.terminate();
                Err(ControlError::Broken(error))
            }
        }
    }

    fn exchange(&mut self, request: &ControlRequest, expected_id: &str, timeout: Duration) -> Result<ControlResponse> {
        let encoded = serde_json::to_string(request)?;
        self.writer.set_write_timeout(Some(timeout))?;
        self.reader.get_mut().set_read_timeout(Some(timeout))?;
        writeln!(self.writer, "{encoded}").context("cannot send command to companion")?;
        self.writer.flush().context("cannot flush command to companion")?;
        let mut line = String::new();
        let read = self.reader.read_line(&mut line).with_context(|| {
            let stderr = read_stderr(&self.stderr_path);
            format!("companion did not answer command{}", format_stderr(&stderr))
        })?;
        if read == 0 {
            let stderr = read_stderr(&self.stderr_path);
            bail!("companion exited unexpectedly{}", format_stderr(&stderr));
        }
        let response: ControlResponse = serde_json::from_str(line.trim()).context("invalid companion response")?;
        ensure!(
            response.id == expected_id,
            "companion response id mismatch: expected {expected_id}, got {}",
            response.id
        );
        Ok(response)
    }
}

impl Drop for CompanionProcess {
    fn drop(&mut self) {
        self.terminate();
    }
}

#[derive(Default)]
pub(super) struct CompanionSupervisor {
    companions: Mutex<HashMap<String, Arc<Mutex<CompanionProcess>>>>,
    attach_locks: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
}

impl CompanionSupervisor {
    /// Returns a per-instance lock so concurrent attaches to the same target serialize cleanly.
    pub(super) fn lock_for(&self, instance_id: &str) -> Arc<AsyncMutex<()>> {
        let mut locks = self.attach_locks.lock().unwrap();
        locks
            .entry(instance_id.to_owned())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    /// Starts a new Companion Bridge or applies settings to the existing live one for `target`.
    pub(super) async fn start_or_configure(
        &self,
        companion: CompanionAttach,
        target: &TargetProcess,
        request_id: &str,
        state: &StateDir,
        settings: HostSettings,
        timeout: Duration,
    ) -> std::result::Result<Arc<Mutex<CompanionProcess>>, Failure> {
        let existing = self.companions.lock().unwrap().get(&target.instance_id).cloned();
        if let Some(handle) = existing {
            let req_id = request_id.to_owned();
            let retry_settings = settings.clone();
            let handle_for_call = handle.clone();
            let alive_result = tokio::task::spawn_blocking(move || {
                let mut proc = handle_for_call.lock().unwrap();
                if !proc.is_alive() {
                    return None;
                }
                Some(proc.apply_settings(&req_id, retry_settings, timeout))
            })
            .await
            .map_err(|error| Failure::caused_by(FailureCode::InternalError, &error))?;

            if let Some(result) = alive_result {
                return match result {
                    Ok(()) => Ok(handle),
                    Err(ControlError::Rejected(reason)) => {
                        // Clean refusal on a healthy channel (e.g. busy executing host code): keep process alive.
                        Err(Failure::with_message(FailureCode::AttachFailed, reason))
                    }
                    Err(ControlError::Broken(error)) => {
                        // Stream is unsynchronized and the process was already terminated: evict so next attach respawns.
                        self.companions.lock().unwrap().remove(&target.instance_id);
                        Err(Failure::caused_by(FailureCode::AttachFailed, error.as_ref()))
                    }
                };
            }
            // The previous companion exited (e.g. target or bridge stopped); remove the stale entry.
            self.companions.lock().unwrap().remove(&target.instance_id);
        }

        let target_owned = target.clone();
        let req_id = request_id.to_owned();
        let state = state.clone();
        let spawned = tokio::task::spawn_blocking(move || -> std::result::Result<CompanionProcess, Failure> {
            let launch = companion
                .prepare_launch(&target_owned, &state)
                .map_err(|error| match error {
                    CompanionPrepareError::EnvNotPrepared(env_err) => {
                        Failure::with_message(FailureCode::AttachFailed, env_err.to_string())
                    }
                    CompanionPrepareError::Other(err) => Failure::caused_by(FailureCode::AttachFailed, err.as_ref()),
                })?;
            let mut process = CompanionProcess::launch(&launch.command, timeout)
                .map_err(|err| Failure::caused_by(FailureCode::AttachFailed, err.as_ref()))?;
            let start_result = process.send_request(
                &ControlRequest::Start {
                    id: req_id,
                    target: launch.target,
                    context: launch.context,
                    settings,
                },
                timeout,
            );
            match start_result {
                Ok(()) => Ok(process),
                Err(ControlError::Rejected(reason)) => {
                    process.terminate();
                    Err(Failure::with_message(FailureCode::AttachFailed, reason))
                }
                Err(ControlError::Broken(err)) => {
                    process.terminate();
                    Err(Failure::caused_by(FailureCode::AttachFailed, err.as_ref()))
                }
            }
        })
        .await
        .map_err(|error| Failure::caused_by(FailureCode::InternalError, &error))??;

        let handle = Arc::new(Mutex::new(spawned));
        self.companions
            .lock()
            .unwrap()
            .insert(target.instance_id.clone(), handle.clone());
        Ok(handle)
    }

    /// Restarts the execution session on an existing live Companion, optionally applying updated settings.
    /// Returns `Ok(None)` if no live Companion exists for `instance_id` (caller should spawn a new one).
    pub(super) async fn restart_session(
        &self,
        instance_id: &str,
        request_id: &str,
        settings: Option<HostSettings>,
        timeout: Duration,
    ) -> std::result::Result<Option<Arc<Mutex<CompanionProcess>>>, Failure> {
        let existing = self.companions.lock().unwrap().get(instance_id).cloned();
        let Some(handle) = existing else {
            return Ok(None);
        };
        let req_id = request_id.to_owned();
        let handle_for_call = handle.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            let mut proc = handle_for_call.lock().unwrap();
            if !proc.is_alive() {
                return None;
            }
            if let Err(err) = proc.restart_session(&req_id, timeout) {
                return Some(Err(err));
            }
            if let Some(settings) = settings {
                let settings_id = Uuid::new_v4().simple().to_string();
                if let Err(err) = proc.apply_settings(&settings_id, settings, timeout) {
                    return Some(Err(err));
                }
            }
            Some(Ok(()))
        })
        .await
        .map_err(|error| Failure::caused_by(FailureCode::InternalError, &error))?;

        match outcome {
            Some(Ok(())) => Ok(Some(handle)),
            Some(Err(ControlError::Rejected(reason))) => Err(Failure::with_message(FailureCode::AttachFailed, reason)),
            Some(Err(ControlError::Broken(error))) => {
                self.companions.lock().unwrap().remove(instance_id);
                Err(Failure::caused_by(FailureCode::AttachFailed, error.as_ref()))
            }
            None => {
                self.companions.lock().unwrap().remove(instance_id);
                Ok(None)
            }
        }
    }

    /// Sends `detach` to a supervised Companion and reclaims its child process.
    /// Returns true if a Companion entry was present.
    pub(super) async fn detach(&self, instance_id: &str, timeout: Duration) -> bool {
        let existing = self.companions.lock().unwrap().remove(instance_id);
        let Some(handle) = existing else {
            return false;
        };
        let _ = tokio::task::spawn_blocking(move || {
            if let Ok(mut proc) = handle.lock() {
                proc.detach_and_reclaim(timeout);
            }
        })
        .await;
        true
    }

    pub(super) fn evict(&self, instance_id: &str) {
        if let Some(proc) = self.companions.lock().unwrap().remove(instance_id) {
            if let Ok(mut guard) = proc.lock() {
                guard.terminate();
            }
        }
    }

    pub(super) fn sweep(&self) {
        let entries: Vec<(String, Arc<Mutex<CompanionProcess>>)> = self
            .companions
            .lock()
            .unwrap()
            .iter()
            .map(|(id, proc)| (id.clone(), proc.clone()))
            .collect();
        let mut dead = Vec::new();
        for (id, proc) in entries {
            if let Ok(mut guard) = proc.try_lock() {
                if !guard.is_alive() {
                    dead.push(id);
                }
            }
        }
        if !dead.is_empty() {
            let mut map = self.companions.lock().unwrap();
            for id in dead {
                map.remove(&id);
            }
        }
        let mut locks = self.attach_locks.lock().unwrap();
        locks.retain(|_, lock| Arc::strong_count(lock) > 1);
    }

    pub(super) fn shutdown_all(&self) {
        let drained: Vec<Arc<Mutex<CompanionProcess>>> =
            self.companions.lock().unwrap().drain().map(|(_, p)| p).collect();
        for proc in drained {
            if let Ok(mut guard) = proc.lock() {
                guard.shutdown(Duration::from_secs(3));
            }
        }
    }
}

fn read_stderr(path: &std::path::Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default().trim().to_owned()
}

fn format_stderr(stderr: &str) -> String {
    if stderr.is_empty() {
        String::new()
    } else {
        format!(": {stderr}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broken_control_exchange_terminates_process_so_channel_is_never_reused() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server_thread = std::thread::spawn(move || {
            let (mut server, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(server.try_clone().unwrap());
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            // Reply with a mismatched response ID to simulate a desynchronized stream.
            let _ = writeln!(server, r#"{{"id":"stale-id","ok":true}}"#);
            let _ = server.flush();
        });

        let client = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        let writer = client.try_clone().unwrap();
        let reader = BufReader::new(client);

        let mut cmd = {
            #[cfg(windows)]
            {
                let mut c = Command::new(std::env::var_os("ComSpec").expect("ComSpec"));
                c.args(["/d", "/c", "set /p FLINT_COMP_TEST="]);
                c
            }
            #[cfg(not(windows))]
            {
                let mut c = Command::new("sh");
                c.args(["-c", "read _"]);
                c
            }
        };
        let child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let job = ProcessJobHandle::attach_child(&child).unwrap();
        let mut proc = CompanionProcess {
            child,
            job,
            reader,
            writer,
            stderr_path: std::env::temp_dir().join("nonexistent-flint-companion-test.log"),
        };

        assert!(proc.is_alive());
        let err = proc
            .apply_settings(
                "req-1",
                HostSettings {
                    address: "127.0.0.1".into(),
                    port: Some(26321),
                    name: "Test".into(),
                    token: String::new(),
                },
                Duration::from_secs(2),
            )
            .unwrap_err();
        assert!(matches!(err, ControlError::Broken(_)), "expected Broken, got {err:?}");
        assert!(!proc.is_alive(), "broken channel must terminate the companion process");
        server_thread.join().unwrap();
    }
}
