use crate::state::BridgeState;
use anyhow::Context;
use flint_contracts::protocol::{envelope::Payload, *};
use futures_util::SinkExt;
use std::sync::{Arc, Mutex, mpsc};
use tokio::{net::TcpStream, sync::mpsc as async_mpsc};

type Wire = flint_contracts::protocol::framing::Wire<TcpStream>;

const OUTPUT_LIMIT: usize = 64 * 1024;

/// Execution progress, including who resumes it when preparation completes.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Stage {
    Scheduled,
    /// The step being run still owns continuation after prepare completes.
    Preparing,
    /// Preparation completion must post a new step to continue.
    Awaiting,
    Prepared {
        result_id: usize,
    },
    Running,
}

impl Stage {
    fn failure_code(self) -> FailureCode {
        if self == Self::Running {
            FailureCode::ExecutionFailed
        } else {
            FailureCode::PreparationFailed
        }
    }
}

/// An execution outcome reported as protocol data rather than a Rust error.
pub(crate) enum ExecutionFailure {
    Stopped,
    SchedulingRejected,
    /// Absent values take the defaults of the stage that failed.
    Host {
        code: Option<String>,
        message: Option<String>,
        traceback: Option<String>,
    },
}

impl ExecutionFailure {
    fn into_response(self, stage: Stage) -> HostExecuteResponse {
        let failed = |error, traceback| HostExecuteResponse {
            status: ExecutionStatus::Failed as i32,
            traceback,
            error: Some(error),
        };
        match self {
            Self::Stopped => failed(Failure::new(FailureCode::BridgeStopped), None),
            Self::SchedulingRejected => failed(Failure::new(FailureCode::SchedulingRejected), None),
            Self::Host {
                code,
                message,
                traceback,
            } => {
                let default = stage.failure_code();
                let error = Failure {
                    code: code.unwrap_or_else(|| default.as_str().into()),
                    message: message.unwrap_or_else(|| default.description().into()),
                };
                failed(error, traceback)
            }
        }
    }
}

pub(crate) struct Execution {
    pub(crate) id: u64,
    pub(crate) request_id: String,
    /// Serialized as the request JSON passed to the host.
    pub(crate) request: HostExecuteRequest,
    pub(crate) stage: Stage,
    pub(crate) outbound: async_mpsc::UnboundedSender<Envelope>,
    stdout: String,
    stderr: String,
}

impl Execution {
    pub(crate) fn new(
        id: u64,
        request_id: String,
        request: HostExecuteRequest,
        outbound: async_mpsc::UnboundedSender<Envelope>,
    ) -> Self {
        Self {
            id,
            request_id,
            request,
            stage: Stage::Scheduled,
            outbound,
            stdout: String::new(),
            stderr: String::new(),
        }
    }
}

impl BridgeState {
    pub(crate) fn execution_mut(&mut self, id: u64) -> Option<&mut Execution> {
        self.execution.as_mut().filter(|execution| execution.id == id)
    }

    /// Reports the terminal result after buffered output.
    pub(crate) fn finish_execution(&mut self, id: u64, result: Result<(), ExecutionFailure>) -> bool {
        let Some(stage) = self.execution_mut(id).map(|execution| execution.stage) else {
            return false;
        };
        self.flush_output();
        let execution = self.execution.take().unwrap();
        let response = match result {
            Ok(()) => HostExecuteResponse {
                status: ExecutionStatus::Succeeded as i32,
                traceback: None,
                error: None,
            },
            Err(failure) => failure.into_response(stage),
        };
        let sent = execution
            .outbound
            .send(envelope(execution.request_id, Payload::HostExecuteResponse(response)))
            .is_ok();
        if matches!(self.session, crate::state::SessionStatus::Busy) {
            if self.stopped() {
                self.session = crate::state::SessionStatus::Closed;
            } else {
                self.session = crate::state::SessionStatus::Ready;
                self.send_session_update(None, None);
            }
        }
        sent
    }

    /// Small writes are combined here; the network runtime flushes them on its own schedule.
    pub(crate) fn buffer_output(&mut self, id: u64, stdout: &str, stderr: &str) -> bool {
        if self.execution_mut(id).is_none() {
            return false;
        }
        for (mut text, is_error) in [(stdout, false), (stderr, true)] {
            while !text.is_empty() {
                let execution = self.execution.as_mut().unwrap();
                let available = OUTPUT_LIMIT - execution.stdout.len() - execution.stderr.len();
                let mut end = text.len().min(available);
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                let buffer = if is_error {
                    &mut execution.stderr
                } else {
                    &mut execution.stdout
                };
                buffer.push_str(&text[..end]);
                text = &text[end..];
                if end == 0 || execution.stdout.len() + execution.stderr.len() == OUTPUT_LIMIT {
                    self.flush_output();
                }
            }
        }
        true
    }

    pub(crate) fn flush_output(&mut self) {
        let Some(execution) = self.execution.as_mut() else {
            return;
        };
        if execution.stdout.is_empty() && execution.stderr.is_empty() {
            return;
        }
        let _ = execution.outbound.send(envelope(
            execution.request_id.clone(),
            Payload::ExecutionOutputUpdate(ExecutionOutputUpdate {
                stdout_delta: std::mem::take(&mut execution.stdout),
                stderr_delta: std::mem::take(&mut execution.stderr),
            }),
        ));
    }
}

pub(crate) enum ExecutionStop {
    ClosedByBackend,
    Stopped,
}

async fn drain_outbound(wire: &mut Wire, outbound_rx: &mut async_mpsc::UnboundedReceiver<Envelope>) {
    let _ = tokio::time::timeout(std::time::Duration::from_millis(250), async {
        while let Ok(outgoing) = outbound_rx.try_recv() {
            if wire.send(outgoing).await.is_err() {
                break;
            }
        }
    })
    .await;
}

pub(crate) async fn run_execution(
    mut wire: Wire,
    state: Arc<Mutex<BridgeState>>,
    coordinator: Arc<crate::execution_coordinator::ExecutionCoordinator>,
    schedule: mpsc::Sender<u64>,
    registered_runtime: String,
    registered_session: crate::state::SessionStatus,
    stop: tokio_util::sync::CancellationToken,
) -> anyhow::Result<ExecutionStop> {
    // Each session owns its receiver; executions retain only this session's sender.
    let (outbound_tx, mut outbound_rx) = async_mpsc::unbounded_channel();
    state
        .lock()
        .unwrap()
        .attach_execution_channel(outbound_tx.clone(), &registered_runtime, &registered_session);
    loop {
        tokio::select! {
            biased;
            _ = stop.cancelled() => {
                drain_outbound(&mut wire, &mut outbound_rx).await;
                return Ok(ExecutionStop::Stopped);
            }
            incoming = read_envelope(&mut wire) => {
                let message = incoming?;
                match message.payload.unwrap() {
                    Payload::HostExecuteRequest(request) => {
                        let admitted = state.lock().unwrap().begin_execution(
                            message.request_id.clone(), request, outbound_tx.clone(),
                        );
                        match admitted {
                            Ok(id) => {
                                schedule.send(id)
                                    .context("execution dispatcher stopped")?;
                            }
                            Err(failure) => {
                                wire.send(envelope(message.request_id, Payload::HostExecuteResponse(HostExecuteResponse {
                                    status: ExecutionStatus::Failed as i32,
                                    traceback: None,
                                    error: Some(failure),
                                }))).await?;
                            }
                        }
                    }
                    Payload::CloseBridge(close) => {
                        let effect = state.lock().unwrap().abandon(close.reason.clone());
                        if let Some(effect) = effect {
                            coordinator.apply_transition(effect);
                        }
                        // Flush any terminal execution response and SessionStateUpdate(Closed) before replying.
                        drain_outbound(&mut wire, &mut outbound_rx).await;
                        let _ = wire.send(envelope(message.request_id, Payload::Ack(Ack {}))).await;
                        return Ok(ExecutionStop::ClosedByBackend);
                    }
                    _ => anyhow::bail!("unexpected execution message"),
                }
            }
            Some(outgoing) = outbound_rx.recv() => {
                wire.send(outgoing).await?;
            }
        }
    }
}
