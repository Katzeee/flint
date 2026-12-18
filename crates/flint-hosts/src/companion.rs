//! Out-of-process Companion Bridge spawning and dedicated loopback control channel.

use crate::{
    job::{PlatformJob, ProcessJobHandle},
    layout::{Layout, stage},
    net::listening_tcp_ports,
    runtime::python::{EnvError, resolve_prepared_env},
};
use anyhow::{Context, Result, bail, ensure};
use flint_contracts::{config::StateDir, host_settings::HostSettings};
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
    Other(#[from] anyhow::Error),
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
        target_pid: u32,
        expected_instance_id: &str,
        state: &StateDir,
        settings: HostSettings,
        request_id: &str,
        timeout: Duration,
    ) -> Result<CompanionProcess, CompanionError> {
        let env = resolve_prepared_env(state, &self.host_id, &self.packages)?;
        let staged_root = stage(&state.attach_staging(), &self.layout).map_err(CompanionError::Other)?;
        let ports = listening_tcp_ports(target_pid);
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
                target_pid,
                expected_instance_id: expected_instance_id.to_owned(),
                listening_ports: ports,
                settings,
                timeout_ms: timeout.as_millis() as u64,
            },
            timeout,
        );
        if let Err(error) = start_result {
            process.terminate();
            return Err(CompanionError::Other(error));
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
        target_pid: u32,
        expected_instance_id: String,
        listening_ports: Vec<u16>,
        settings: HostSettings,
        timeout_ms: u64,
    },
    ApplySettings {
        id: String,
        settings: HostSettings,
        timeout_ms: u64,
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

    pub fn apply_settings(&mut self, request_id: &str, settings: HostSettings, timeout: Duration) -> Result<()> {
        self.send_request(
            &ControlRequest::ApplySettings {
                id: request_id.to_owned(),
                settings,
                timeout_ms: timeout.as_millis() as u64,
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

    fn send_request(&mut self, request: &ControlRequest, timeout: Duration) -> Result<()> {
        let expected_id = match request {
            ControlRequest::Start { id, .. }
            | ControlRequest::ApplySettings { id, .. }
            | ControlRequest::Shutdown { id } => id.as_str(),
        };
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
        if !response.ok {
            bail!(
                "{}",
                response
                    .error
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "companion rejected request".into())
            );
        }
        Ok(())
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
