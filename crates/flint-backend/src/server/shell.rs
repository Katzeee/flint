//! Built-in Local Node shell host managed directly by the backend.

use crate::server::executions::{ExecutionSink, PeerExecEvent};
use anyhow::Result;
use flint_contracts::{
    instance::id_for_process,
    protocol::{
        App, ExecutionOutputUpdate, ExecutionStatus, Failure, FailureCode, HostExecuteResponse, Registration,
        SessionState,
    },
    remote::LOCAL_NODE_ID,
};
use flint_hosts::{
    SHELL_HOST_ID,
    os::shell::{ShellJobHandle, ShellOutput, ShellRuntime, resolve_shell, run_shell_script},
};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::sync::mpsc;

pub const SHELL_MAX_CONCURRENCY: usize = 8;

struct ActiveShellJob {
    owner: Option<String>,
    handle: Option<ShellJobHandle>,
}

pub(super) struct LocalShell {
    instance_id: String,
    pid: u32,
    node_name: String,
    runtime: Option<ShellRuntime>,
    script_dir: PathBuf,
    active: Arc<Mutex<HashMap<String, ActiveShellJob>>>,
}

impl LocalShell {
    pub(super) fn new(state_root: PathBuf) -> Self {
        let pid = std::process::id();
        #[cfg(not(test))]
        let instance_id = id_for_process(pid).unwrap_or_else(|_| format!("shell-{pid}"));
        #[cfg(test)]
        let instance_id = {
            // Multiple in-process TestBackends share one OS PID; mix in the isolated state_root
            // so each test node gets a distinct shell instance_id like separate processes do.
            let base = id_for_process(pid).unwrap_or_else(|_| format!("shell-{pid}"));
            let digest =
                flint_contracts::remote::sha256_base64url(format!("{base}:{}", state_root.display()).as_bytes());
            digest[..16].to_string()
        };
        let node_name = sysinfo::System::host_name()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| "local".into());
        let runtime = match resolve_shell() {
            Ok(rt) => Some(rt),
            Err(error) => {
                eprintln!("built-in shell host unavailable: {error:#}");
                None
            }
        };
        let script_dir = state_root.join("runtime").join("shell-scripts");
        Self {
            instance_id,
            pid,
            node_name,
            runtime,
            script_dir,
            active: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub(super) fn instance_id(&self) -> &str {
        &self.instance_id
    }

    pub(super) fn pid(&self) -> u32 {
        self.pid
    }

    pub(super) fn node_name(&self) -> &str {
        &self.node_name
    }

    pub(super) fn app(&self) -> Option<App> {
        let runtime = self.runtime.as_ref()?;
        Some(App {
            instance_id: self.instance_id.clone(),
            host: SHELL_HOST_ID.to_string(),
            pid: self.pid,
            local: true,
            registration: Some(Registration {
                name: format!("{} (Shell)", self.node_name),
                runtime_version: runtime.version.clone(),
                bridge_version: env!("CARGO_PKG_VERSION").to_string(),
                execution_ready: true,
                session_state: SessionState::Ready as i32,
                session_reason: None,
            }),
            candidate: None,
            node_id: LOCAL_NODE_ID.to_string(),
            node_name: self.node_name.clone(),
            host_display_name: None,
        })
    }

    pub(super) fn active_count(&self) -> usize {
        self.active.lock().unwrap().len()
    }

    #[allow(dead_code)]
    pub(super) fn active_count_for_owner(&self, owner: &str) -> usize {
        self.active
            .lock()
            .unwrap()
            .values()
            .filter(|job| job.owner.as_deref() == Some(owner))
            .count()
    }

    /// Forcibly terminates all active shell subprocess trees owned by `owner`.
    /// Removes entries immediately so any still-starting job also self-terminates before resuming.
    pub(super) fn terminate_owner(&self, owner: &str) -> Result<()> {
        let handles: Vec<ShellJobHandle> = {
            let mut active = self.active.lock().unwrap();
            let ids: Vec<String> = active
                .iter()
                .filter(|(_, job)| job.owner.as_deref() == Some(owner))
                .map(|(id, _)| id.clone())
                .collect();
            let mut handles = Vec::new();
            for id in ids {
                if let Some(job) = active.remove(&id) {
                    if let Some(handle) = job.handle {
                        handles.push(handle);
                    }
                }
            }
            handles
        };
        let mut first_error = None;
        for handle in handles {
            if let Err(err) = handle.terminate() {
                if first_error.is_none() {
                    first_error = Some(err);
                }
            }
        }
        if let Some(err) = first_error {
            return Err(err);
        }
        Ok(())
    }

    pub(super) fn terminate_all(&self) {
        let handles: Vec<ShellJobHandle> = {
            let mut active = self.active.lock().unwrap();
            active.drain().filter_map(|(_, job)| job.handle).collect()
        };
        for handle in handles {
            let _ = handle.terminate();
        }
    }

    pub(super) fn start(
        &self,
        request_id: String,
        owner: Option<String>,
        code: String,
        sink: ExecutionSink,
    ) -> std::result::Result<(), Failure> {
        let Some(runtime) = self.runtime.clone() else {
            return Err(Failure::with_message(
                FailureCode::InstanceOffline,
                "built-in shell host is unavailable on this machine",
            ));
        };
        {
            let mut active = self.active.lock().unwrap();
            if active.len() >= SHELL_MAX_CONCURRENCY {
                return Err(Failure::with_message(
                    FailureCode::InstanceBusy,
                    format!("built-in shell reached concurrency limit ({SHELL_MAX_CONCURRENCY})"),
                ));
            }
            active.insert(request_id.clone(), ActiveShellJob { owner, handle: None });
        }

        let active_map = self.active.clone();
        let script_dir = self.script_dir.clone();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<ShellOutput>();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();

        let start_active = active_map.clone();
        let start_id = request_id.clone();
        tokio::task::spawn_blocking(move || {
            let result = run_shell_script(&runtime, &script_dir, &code, out_tx, |job_handle| {
                let mut active = start_active.lock().unwrap();
                if let Some(entry) = active.get_mut(&start_id) {
                    entry.handle = Some(job_handle);
                } else {
                    // Owner was revoked/paused while this process was still starting; terminate
                    // before ResumeThread runs.
                    drop(active);
                    let _ = job_handle.terminate();
                }
            });
            start_active.lock().unwrap().remove(&start_id);
            let _ = done_tx.send(result);
        });

        tokio::spawn(async move {
            while let Some(chunk) = out_rx.recv().await {
                let update = match chunk {
                    ShellOutput::Stdout(stdout_delta) => ExecutionOutputUpdate {
                        stdout_delta,
                        stderr_delta: String::new(),
                    },
                    ShellOutput::Stderr(stderr_delta) => ExecutionOutputUpdate {
                        stdout_delta: String::new(),
                        stderr_delta,
                    },
                };
                sink.on_output(update);
            }
            let response = match done_rx.await {
                Ok(Ok(outcome)) if outcome.terminated => HostExecuteResponse {
                    status: ExecutionStatus::Failed as i32,
                    traceback: None,
                    error: Some(Failure::new(FailureCode::ExecutionDisconnected)),
                },
                Ok(Ok(outcome)) if outcome.exit_code == 0 => HostExecuteResponse {
                    status: ExecutionStatus::Succeeded as i32,
                    traceback: None,
                    error: None,
                },
                Ok(Ok(outcome)) => HostExecuteResponse {
                    status: ExecutionStatus::Failed as i32,
                    traceback: None,
                    error: Some(Failure::with_message(
                        FailureCode::ExecutionFailed,
                        format!("shell exited with code {}", outcome.exit_code),
                    )),
                },
                Ok(Err(error)) => HostExecuteResponse {
                    status: ExecutionStatus::Failed as i32,
                    traceback: None,
                    error: Some(Failure::caused_by(FailureCode::ExecutionFailed, error.as_ref())),
                },
                Err(_) => HostExecuteResponse {
                    status: ExecutionStatus::Failed as i32,
                    traceback: None,
                    error: Some(Failure::new(FailureCode::ExecutionInterrupted)),
                },
            };
            sink.on_finish(response);
        });

        // Keep PeerExecEvent referenced even before Phase 2 uses it.
        let _ = std::marker::PhantomData::<PeerExecEvent>;
        Ok(())
    }
}
