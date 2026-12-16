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
            traceback: None,
            error: None,
            timed_out,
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
    pub(super) fn on_output(&self, update: ExecutionOutputUpdate) {
        match self {
            Self::Workflow {
                backend,
                workflow,
                execution,
                ..
            } => {
                let _ = backend.0.store.update(workflow, execution, |entry| {
                    entry.stdout += &update.stdout_delta;
                    entry.stderr += &update.stderr_delta;
                });
            }
            Self::Peer { tx } => {
                let _ = tx.send(PeerExecEvent::Output(update));
            }
        }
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
                });
                let response = match persisted {
                    Ok(()) => ExecuteResponse {
                        workflow_id: workflow,
                        execution_id: execution,
                        status: response.status,
                        traceback: response.traceback,
                        error: response.error,
                        timed_out: false,
                    },
                    Err(error) => ExecuteResponse {
                        workflow_id: workflow,
                        execution_id: execution,
                        status: ExecutionStatus::Failed as i32,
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
    let Some(sender) = session.sender.clone() else {
        return Err(Failure::with_message(
            FailureCode::InstanceOffline,
            "the execution channel is not ready",
        ));
    };
    let session_id = session_id.clone();
    if state.jobs.values().any(|j| j.session_id == session_id) {
        return Err(Failure::new(FailureCode::InstanceBusy));
    }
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

    match backend.0.peers.resolve_execution_target(
        &req.instance_id,
        req.node_id.as_deref(),
        is_local_shell || has_direct_session,
    )? {
        peer::ExecutionTarget::Peer(target_peer) => {
            return peer::initiator::submit_execution(backend, &target_peer, req);
        }
        peer::ExecutionTarget::Local => {}
    }

    // Check target availability before writing a workflow execution record.
    let is_shell = is_local_shell;
    {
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
        } else {
            let Some((session_id, session)) = state.session_for_instance(&req.instance_id) else {
                return Err(Failure::new(FailureCode::InstanceOffline));
            };
            if session.sender.is_none() {
                return Err(Failure::with_message(
                    FailureCode::InstanceOffline,
                    "the execution channel is not ready",
                ));
            }
            if state.jobs.values().any(|j| j.session_id == *session_id) {
                return Err(Failure::new(FailureCode::InstanceBusy));
            }
        }
    }

    let (workflow_id, execution_id) =
        backend
            .0
            .store
            .append(&req.workflow_id, &req.instance_id, req.code.clone(), req.name)?;
    let (tx, rx) = oneshot::channel();
    let sink = ExecutionSink::Workflow {
        backend: backend.clone(),
        workflow: workflow_id.clone(),
        execution: execution_id.clone(),
        result: tx,
    };
    if let Err(failure) = dispatch_local(backend, &req.instance_id, req.code, req.filename, None, sink) {
        let _ = backend.0.store.update(&workflow_id, &execution_id, |entry| {
            entry.status = ExecutionStatus::Failed as i32;
            entry.finished_at = Some(now());
            entry.error = Some(failure.clone());
        });
        return Err(failure);
    }
    Ok(SubmittedExecution {
        workflow_id,
        execution_id,
        completion: rx,
    })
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
            job.sink.on_output(update);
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
