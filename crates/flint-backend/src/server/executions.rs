//! Executions: submitted by control clients or remote peers, run by a local Bridge session
//! or the built-in Node shell, and kept in workflow records on the initiating backend.
use super::*;
use crate::store::now;
use state::Job;

#[allow(dead_code)]
pub(super) enum PeerExecEvent {
    Output(ExecutionOutputUpdate),
    Finish(HostExecuteResponse),
}

#[derive(Debug)]
pub(super) struct SubmittedExecution {
    pub(super) workflow_id: String,
    pub(super) execution_id: String,
    pub(super) completion: oneshot::Receiver<ExecuteResponse>,
}

impl SubmittedExecution {
    pub(super) fn running(&self, timed_out: bool) -> ExecuteResponse {
        ExecuteResponse {
            workflow_id: self.workflow_id.clone(),
            execution_id: self.execution_id.clone(),
            status: ExecutionStatus::Running as i32,
            stdout: None,
            stderr: None,
            traceback: None,
            error: None,
            timed_out,
        }
    }
}

#[derive(Clone)]
pub(super) enum ExecutionOutputSink {
    Workflow {
        backend: BackendHandle,
        workflow: String,
        execution: String,
    },
    Peer {
        tx: mpsc::UnboundedSender<PeerExecEvent>,
    },
}

impl ExecutionOutputSink {
    pub(super) fn send(self, update: ExecutionOutputUpdate) {
        match self {
            Self::Workflow {
                backend,
                workflow,
                execution,
            } => {
                let _ = backend.0.store.update(&workflow, &execution, |entry| {
                    entry.stdout += &update.stdout_delta;
                    entry.stderr += &update.stderr_delta;
                });
            }
            Self::Peer { tx } => {
                let _ = tx.send(PeerExecEvent::Output(update));
            }
        }
    }
}

pub(super) enum ExecutionSink {
    Workflow {
        backend: BackendHandle,
        workflow: String,
        execution: String,
        result: oneshot::Sender<ExecuteResponse>,
    },
    #[allow(dead_code)]
    Peer { tx: mpsc::UnboundedSender<PeerExecEvent> },
}

impl ExecutionSink {
    fn open_workflow(
        backend: &BackendHandle,
        workflow_id: &str,
        instance_id: &str,
        code: &str,
        name: String,
    ) -> Result<(Self, SubmittedExecution), Failure> {
        let (workflow_id, execution_id) = backend
            .0
            .store
            .append(workflow_id, instance_id, code.to_string(), name)?;
        let (tx, rx) = oneshot::channel();
        let sink = Self::Workflow {
            backend: backend.clone(),
            workflow: workflow_id.clone(),
            execution: execution_id.clone(),
            result: tx,
        };
        Ok((
            sink,
            SubmittedExecution {
                workflow_id,
                execution_id,
                completion: rx,
            },
        ))
    }

    pub(super) fn output_sink(&self) -> ExecutionOutputSink {
        match self {
            Self::Workflow {
                backend,
                workflow,
                execution,
                ..
            } => ExecutionOutputSink::Workflow {
                backend: backend.clone(),
                workflow: workflow.clone(),
                execution: execution.clone(),
            },
            Self::Peer { tx } => ExecutionOutputSink::Peer { tx: tx.clone() },
        }
    }

    pub(super) fn on_output(&self, update: ExecutionOutputUpdate) {
        self.output_sink().send(update);
    }

    pub(super) fn on_finish(self, response: HostExecuteResponse) {
        match self {
            Self::Workflow {
                backend,
                workflow,
                execution,
                result,
            } => {
                let persisted = backend.0.store.update(&workflow, &execution, |entry| {
                    entry.status = response.status;
                    entry.finished_at = Some(now());
                    entry.traceback = response.traceback.clone();
                    entry.error = response.error.clone();
                    (entry.stdout.clone(), entry.stderr.clone())
                });
                let response = match persisted {
                    Ok((stdout, stderr)) => ExecuteResponse {
                        workflow_id: workflow,
                        execution_id: execution,
                        status: response.status,
                        stdout: Some(stdout),
                        stderr: Some(stderr),
                        traceback: response.traceback,
                        error: response.error,
                        timed_out: false,
                    },
                    Err(error) => ExecuteResponse {
                        workflow_id: workflow,
                        execution_id: execution,
                        status: ExecutionStatus::Failed as i32,
                        stdout: None,
                        stderr: None,
                        traceback: None,
                        error: Some(Failure::caused_by(FailureCode::ResultPersistenceFailed, &error)),
                        timed_out: false,
                    },
                };
                let _ = result.send(response);
            }
            Self::Peer { tx } => {
                let _ = tx.send(PeerExecEvent::Finish(response));
            }
        }
    }
}

/// Core local execution dispatcher shared by local Workflow executions and incoming Peer requests.
/// Enforces single-flight locking on DCC Bridges and bounded concurrency on the built-in shell.
pub(super) fn dispatch_local(
    backend: &BackendHandle,
    instance_id: &str,
    code: String,
    filename: Option<String>,
    owner_peer: Option<String>,
    sink: ExecutionSink,
) -> Result<(), Failure> {
    let request_id = Uuid::new_v4().simple().to_string();
    if instance_id == backend.0.shell.instance_id() {
        if backend.0.state.lock().unwrap().stopping {
            return Err(Failure::new(FailureCode::BackendStopping));
        }
        return backend.0.shell.start(request_id, owner_peer, code, sink);
    }

    let mut state = backend.0.state.lock().unwrap();
    if state.stopping {
        return Err(Failure::new(FailureCode::BackendStopping));
    }
    let Some((session_id, session)) = state.session_for_instance(instance_id) else {
        return Err(Failure::new(FailureCode::InstanceOffline));
    };
    // A peer helper exposes strictly its own Local Node, never static-token remote Bridges.
    if owner_peer.is_some() && !apps::is_local_registration(&session.registration) {
        return Err(Failure::new(FailureCode::InstanceOffline));
    }
    let session_id = session_id.clone();
    let has_active_job = state.jobs.values().any(|j| j.session_id == session_id);
    check_session_usable(session, has_active_job)?;
    let sender = session.sender.clone().unwrap();
    let command = HostExecuteRequest { code, filename };
    state.jobs.insert(
        request_id.clone(),
        Job {
            session_id: session_id.clone(),
            sink,
        },
    );
    if sender
        .try_send(envelope(request_id, Payload::HostExecuteRequest(command)))
        .is_err()
    {
        drop(state);
        disconnect(backend, &session_id);
        return Err(Failure::with_message(
            FailureCode::ConnectionFailed,
            "the execution channel is closed",
        ));
    }
    Ok(())
}

fn format_lost_reason(reason: Option<&Failure>) -> String {
    match reason {
        Some(reason) if !reason.message.is_empty() => {
            if reason.code.is_empty() || reason.code == FailureCode::HostSessionLost.as_str() {
                reason.message.clone()
            } else {
                format!("{} ({})", reason.message, reason.code)
            }
        }
        Some(reason) if !reason.code.is_empty() => reason.code.clone(),
        _ => FailureCode::HostSessionLost.description().to_owned(),
    }
}

fn check_session_usable(session: &state::Session, has_active_job: bool) -> Result<(), Failure> {
    if session.sender.is_none() {
        return Err(Failure::with_message(
            FailureCode::InstanceOffline,
            "the execution channel is not ready",
        ));
    }
    match session.session_state {
        SessionState::Starting => Err(Failure::with_message(
            FailureCode::InstanceOffline,
            "execution session is starting",
        )),
        SessionState::Lost => Err(Failure::with_message(
            FailureCode::HostSessionLost,
            format_lost_reason(session.session_reason.as_ref()),
        )),
        SessionState::Closed => Err(Failure::with_message(
            FailureCode::InstanceOffline,
            "execution session is closed",
        )),
        SessionState::Busy => Err(Failure::new(FailureCode::InstanceBusy)),
        SessionState::Ready => {
            if has_active_job {
                Err(Failure::new(FailureCode::InstanceBusy))
            } else {
                Ok(())
            }
        }
    }
}

fn check_local_ready(backend: &BackendHandle, instance_id: &str, is_shell: bool) -> Result<(), Failure> {
    let state = backend.0.state.lock().unwrap();
    if state.stopping {
        return Err(Failure::new(FailureCode::BackendStopping));
    }
    if is_shell {
        if backend.0.shell.app().is_none() {
            return Err(Failure::new(FailureCode::InstanceOffline));
        }
        if backend.0.shell.active_count() >= shell::SHELL_MAX_CONCURRENCY {
            return Err(Failure::new(FailureCode::InstanceBusy));
        }
        return Ok(());
    }
    let Some((session_id, session)) = state.session_for_instance(instance_id) else {
        return Err(Failure::new(FailureCode::InstanceOffline));
    };
    let has_active_job = state.jobs.values().any(|j| j.session_id == *session_id);
    check_session_usable(session, has_active_job)
}

/// Validates availability before persisting a workflow entry, then submits execution.
pub(super) fn execute(backend: &BackendHandle, req: ExecuteRequest) -> Result<SubmittedExecution, Failure> {
    if req.detach && req.timeout_ms.is_some() {
        return Err(Failure::with_message(
            FailureCode::InvalidArguments,
            "--detach and --timeout cannot be used together",
        ));
    }
    if req.timeout_ms == Some(0) {
        return Err(Failure::with_message(
            FailureCode::InvalidArguments,
            "--timeout must be greater than 0; use -d/--detach for async submit, or omit --timeout to wait indefinitely",
        ));
    }
    // Resolve explicit or implicit route without ever silently failing over across routes.
    let is_local_shell = req.instance_id == backend.0.shell.instance_id();
    let has_direct_session = {
        let state = backend.0.state.lock().unwrap();
        if state.stopping {
            return Err(Failure::new(FailureCode::BackendStopping));
        }
        state.session_for_instance(&req.instance_id).is_some()
    };

    let target = backend.0.peers.resolve_execution_target(
        &req.instance_id,
        req.node_id.as_deref(),
        is_local_shell || has_direct_session,
    )?;

    // Check target availability before writing a workflow execution record.
    match &target {
        peer::ExecutionTarget::Local => check_local_ready(backend, &req.instance_id, is_local_shell)?,
        peer::ExecutionTarget::Peer(peer_id) => peer::initiator::require_execution_ready(backend, peer_id)?,
    }

    let (sink, submitted) =
        ExecutionSink::open_workflow(backend, &req.workflow_id, &req.instance_id, &req.code, req.name)?;
    let dispatched = match target {
        peer::ExecutionTarget::Local => dispatch_local(backend, &req.instance_id, req.code, req.filename, None, sink),
        peer::ExecutionTarget::Peer(peer_id) => {
            peer::initiator::dispatch_execution(backend, &peer_id, req.instance_id, req.code, req.filename, sink)
        }
    };
    if let Err(failure) = dispatched {
        let _ = backend
            .0
            .store
            .update(&submitted.workflow_id, &submitted.execution_id, |entry| {
                entry.status = ExecutionStatus::Failed as i32;
                entry.finished_at = Some(now());
                entry.error = Some(failure.clone());
            });
        return Err(failure);
    }
    Ok(submitted)
}

/// Applies a message from a session's execution channel to the job its request ID names.
pub(super) fn receive(backend: &BackendHandle, session_id: &str, message: Envelope) -> Result<()> {
    let mut state = backend.0.state.lock().unwrap();
    if !state.sessions.contains_key(session_id) {
        return Ok(());
    }
    let Some(job) = state.jobs.get(&message.request_id) else {
        return Ok(());
    };
    anyhow::ensure!(job.session_id == session_id, "response belongs to another session");
    match message.payload.unwrap() {
        Payload::ExecutionOutputUpdate(update) => {
            let sink = job.sink.output_sink();
            drop(state);
            sink.send(update);
        }
        Payload::HostExecuteResponse(response) => {
            let job = state.jobs.remove(&message.request_id).unwrap();
            drop(state);
            job.sink.on_finish(response);
        }
        _ => anyhow::bail!("unexpected host message"),
    }
    Ok(())
}

pub(super) fn fail_disconnected(jobs: Vec<Job>) {
    for job in jobs {
        let response = HostExecuteResponse {
            status: ExecutionStatus::Failed as i32,
            traceback: None,
            error: Some(Failure::new(FailureCode::ExecutionDisconnected)),
        };
        job.sink.on_finish(response);
    }
}

pub(super) fn fail_session_lost(jobs: Vec<Job>, reason: Option<Failure>) {
    let message = format_lost_reason(reason.as_ref());
    for job in jobs {
        let response = HostExecuteResponse {
            status: ExecutionStatus::Failed as i32,
            traceback: None,
            error: Some(Failure::with_message(FailureCode::HostSessionLost, message.clone())),
        };
        job.sink.on_finish(response);
    }
}
