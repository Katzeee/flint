//! Out-of-process Companion Bridge spawning and dedicated loopback control channel.

use crate::{
    job::{PlatformJob, ProcessJobHandle},
    layout::{Layout, stage},
    net::listening_tcp_ports,
    runtime::python::{EnvError, resolve_prepared_env},
};
use anyhow::{Context, Result, bail, ensure};
use flint_contracts::{config::StateDir, host_settings::HostSettings, instance::TargetProcess};
use serde::{Deserialize, Serialize};
use std::{
    io::{BufRead, BufReader, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum CompanionError {
    #[error(transparent)]
    EnvNotPrepared(#[from] EnvError),
    #[error(transparent)]
    Control(#[from] ControlError),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

/// Outcome of a control-channel RPC to a running Companion subprocess.
#[derive(Debug, thiserror::Error)]
pub enum ControlError {
    /// The Companion answered cleanly on a synchronized channel and rejected the request
    /// (for example, while executing host code). The Companion remains reusable.
    #[error("{0}")]
    Rejected(String),
    /// A transport, timeout, EOF, JSON decode, or response-ID error left the control stream
    /// out of sync. The Companion has been terminated and must not be reused.
    #[error(transparent)]
    Broken(#[from] anyhow::Error),
}

pub struct CompanionAttach {
    pub(crate) host_id: String,
    pub(crate) layout: Layout,
    pub(crate) module: String,
    pub(crate) packages: Vec<String>,
}

impl CompanionAttach {
    pub fn host_id(&self) -> &str {
        &self.host_id
    }

    pub fn packages(&self) -> &[String] {
        &self.packages
    }

    pub fn spawn(
        self,
        target: &TargetProcess,
        state: &StateDir,
        settings: HostSettings,
        request_id: &str,
        timeout: Duration,
    ) -> Result<CompanionProcess, CompanionError> {
        let env = resolve_prepared_env(state, &self.host_id, &self.packages)?;
        let staged_root = stage(&state.attach_staging(), &self.layout).map_err(CompanionError::Other)?;
        let ports = listening_tcp_ports(target.pid);
        let mut process = CompanionProcess::launch(
            &env.python.executable,
            &staged_root,
            env.packages_dir.as_deref(),
            timeout,
        )
        .map_err(CompanionError::Other)?;

        let start_result = process.send_request(
            &ControlRequest::Start {
                id: request_id.to_owned(),
                module: self.module,
                target: target.clone(),
                listening_ports: ports,
                settings,
            },
            timeout,
        );
        if let Err(error) = start_result {
            process.terminate();
            return Err(CompanionError::Control(error));
        }
        Ok(process)
    }
}

#[derive(Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum ControlRequest {
    Start {
        id: String,
        module: String,
        target: TargetProcess,
        listening_ports: Vec<u16>,
        settings: HostSettings,
    },
    ApplySettings {
        id: String,
        settings: HostSettings,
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
pub struct CompanionProcess {
    child: Child,
    job: ProcessJobHandle,
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    stderr_path: PathBuf,
}

impl CompanionProcess {
    fn launch(
        python: &std::path::Path,
        staged_root: &std::path::Path,
        packages_dir: Option<&std::path::Path>,
        timeout: Duration,
    ) -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).context("cannot bind companion control socket")?;
        let control_port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;
        let token = Uuid::new_v4().simple().to_string();

        let stderr_dir = std::env::temp_dir().join("flint-companion");
        std::fs::create_dir_all(&stderr_dir)?;
        let stderr_path = stderr_dir.join(format!("companion-{}.stderr.log", Uuid::new_v4().simple()));
        let stderr_file = std::fs::File::create(&stderr_path)?;

        let mut command = Command::new(python);
        command
            .args([
                "-I",
                "-c",
                "import sys; sys.path.insert(0, sys.argv[1]); (sys.path.insert(1, sys.argv[2]) if sys.argv[2] else None); import flint_bridge.companion as _c; _c.main()",
            ])
            .arg(staged_root)
            .arg(packages_dir.map(|p| p.as_os_str()).unwrap_or_default())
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
            .with_context(|| format!("cannot spawn companion python {}", python.display()))?;
        let terminated = Arc::new(AtomicBool::new(false));
        let job = attach_job(&child, terminated)?;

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

    pub fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub fn stderr_summary(&self) -> String {
        format_stderr(&read_stderr(&self.stderr_path))
    }

    pub fn apply_settings(
        &mut self,
        request_id: &str,
        settings: HostSettings,
        timeout: Duration,
    ) -> Result<(), ControlError> {
        self.send_request(
            &ControlRequest::ApplySettings {
                id: request_id.to_owned(),
                settings,
            },
            timeout,
        )
    }

    pub fn shutdown(&mut self, timeout: Duration) {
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

    pub fn terminate(&mut self) {
        let _ = self.job.terminate();
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.job.release();
        let _ = std::fs::remove_file(&self.stderr_path);
    }

    fn send_request(&mut self, request: &ControlRequest, timeout: Duration) -> Result<(), ControlError> {
        let expected_id = match request {
            ControlRequest::Start { id, .. }
            | ControlRequest::ApplySettings { id, .. }
            | ControlRequest::Shutdown { id } => id.as_str(),
        };
        let response = self.exchange(request, expected_id, timeout);
        match response {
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

fn attach_job(child: &Child, terminated: Arc<AtomicBool>) -> Result<ProcessJobHandle> {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        let job = PlatformJob::new(terminated)?;
        job.assign(child.as_raw_handle())?;
        Ok(ProcessJobHandle::new(job))
    }
    #[cfg(not(windows))]
    {
        Ok(ProcessJobHandle::new(PlatformJob::from_pid(child.id(), terminated)))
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
        let job = attach_job(&child, Arc::new(AtomicBool::new(false))).unwrap();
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
