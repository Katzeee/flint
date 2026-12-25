use crate::{
    execution::{Execution, Stage},
    settings::{ApplyResult, HostSettings, InitialSessionState, SettingsSnapshot},
};
use flint_contracts::protocol::{
    Envelope, ExecutionStatus, Failure, FailureCode, HostExecuteRequest, HostExecuteResponse, SessionState,
    SessionStateUpdate, envelope, envelope::Payload,
};
use serde::Serialize;
use std::sync::Arc;
use tokio::sync::{mpsc::UnboundedSender, watch};
use uuid::Uuid;

/// What the Bridge connection is doing now. A failure exists only inside the
/// state it explains, so leaving that state is what clears it.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum Connection {
    Stopped,
    Connecting,
    Connected,
    Retrying { obstacle: Obstacle },
}

/// Why the last connection session ended; the Bridge retries after a delay.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct Obstacle {
    pub(crate) kind: ObstacleKind,
    pub(crate) message: String,
}

/// The session stage that failed, which tells the user where to look.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ObstacleKind {
    /// No connection to the Bridge endpoint.
    Unreachable,
    /// Connected, but the backend did not complete registration.
    Registration,
    /// A registered session ended.
    Lost,
}

/// Lifecycle state of the host execution session, held as the single source of truth.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum SessionStatus {
    Starting,
    Ready,
    Busy,
    Lost { code: String, message: String },
    Closed,
}

impl SessionStatus {
    pub(crate) fn to_wire(&self) -> (SessionState, Option<Failure>) {
        match self {
            Self::Starting => (SessionState::Starting, None),
            Self::Ready => (SessionState::Ready, None),
            Self::Busy => (SessionState::Busy, None),
            Self::Lost { code, message } => (
                SessionState::Lost,
                Some(Failure {
                    code: code.clone(),
                    message: message.clone(),
                }),
            ),
            Self::Closed => (SessionState::Closed, None),
        }
    }
}

/// Host-reported session state transitions (`Ready <-> Busy` is owned by core).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ReportedSessionState {
    Starting,
    Ready {
        runtime_version: Option<String>,
    },
    Lost {
        code: Option<String>,
        message: Option<String>,
    },
    Closed {
        code: Option<String>,
        message: Option<String>,
    },
}

/// Side effects to perform outside the state mutex after a session transition.
pub(crate) struct TransitionEffect {
    pub(crate) invalidate_steps: bool,
    pub(crate) discard_result_id: Option<usize>,
}

#[derive(Serialize)]
pub(crate) struct StatusSnapshot<'a> {
    instance_id: &'a str,
    connection: &'a Connection,
    session: &'a SessionStatus,
    busy: bool,
    settings: &'a HostSettings,
    #[serde(skip_serializing_if = "Option::is_none")]
    resolved_port: Option<u16>,
}

pub(crate) struct BridgeState {
    instance_id: String,
    runtime_version: String,
    settings_snapshot: Arc<SettingsSnapshot>,
    resolved_port: Option<u16>,
    connection: Connection,
    pub(crate) session: SessionStatus,
    session_outbound: Option<UnboundedSender<Envelope>>,
    last_execution_id: u64,
    pub(crate) execution: Option<Execution>,
}

// Callers hold the same mutex for settings changes, registration commits, and
// execution admission: checking a revision and publishing state are indivisible.
impl BridgeState {
    pub(crate) fn new(
        instance_id: String,
        runtime_version: String,
        initial_session_state: InitialSessionState,
        settings_snapshot: Arc<SettingsSnapshot>,
    ) -> Self {
        let resolved_port = settings_snapshot.settings.port;
        let session = match initial_session_state {
            InitialSessionState::Starting => SessionStatus::Starting,
            InitialSessionState::Ready => SessionStatus::Ready,
        };
        Self {
            instance_id,
            runtime_version,
            settings_snapshot,
            resolved_port,
            connection: Connection::Connecting,
            session,
            session_outbound: None,
            last_execution_id: 0,
            execution: None,
        }
    }

    pub(crate) fn connected(&self) -> bool {
        matches!(self.connection, Connection::Connected)
    }

    pub(crate) fn busy(&self) -> bool {
        matches!(self.session, SessionStatus::Busy)
    }

    pub(crate) fn stopped(&self) -> bool {
        matches!(self.connection, Connection::Stopped)
    }

    pub(crate) fn stop(&mut self) {
        self.connection = Connection::Stopped;
        self.session_outbound = None;
        if self.execution.is_none() {
            self.session = SessionStatus::Closed;
        }
    }

    pub(crate) fn instance_id(&self) -> &str {
        &self.instance_id
    }

    pub(crate) fn registration_snapshot(&self) -> (String, SessionStatus) {
        (self.runtime_version.clone(), self.session.clone())
    }

    pub(crate) fn status(&self) -> StatusSnapshot<'_> {
        StatusSnapshot {
            instance_id: &self.instance_id,
            connection: &self.connection,
            session: &self.session,
            busy: self.busy(),
            settings: &self.settings_snapshot.settings,
            resolved_port: self.resolved_port,
        }
    }

    pub(crate) fn set_resolved_port(&mut self, settings_snapshot: &SettingsSnapshot, port: u16) {
        if !self.stopped() && self.settings_snapshot.revision == settings_snapshot.revision {
            self.resolved_port = Some(port);
        }
    }

    pub(crate) fn apply_settings(
        &mut self,
        settings: HostSettings,
        updates: &watch::Sender<Arc<SettingsSnapshot>>,
    ) -> ApplyResult {
        if self.stopped() {
            return ApplyResult::Stopped;
        }
        if !settings.valid() {
            return ApplyResult::Invalid;
        }
        if self.busy() {
            return ApplyResult::Busy;
        }
        if self.settings_snapshot.settings == settings {
            return ApplyResult::Applied;
        }
        self.resolved_port = settings.port;
        self.settings_snapshot = Arc::new(SettingsSnapshot {
            revision: self.settings_snapshot.revision + 1,
            settings,
        });
        self.connection = Connection::Connecting;
        self.session_outbound = None;
        updates.send_replace(self.settings_snapshot.clone());
        ApplyResult::Applied
    }

    pub(crate) fn reconnect(&mut self) -> bool {
        if self.stopped() {
            return false;
        }
        self.connection = Connection::Connecting;
        self.session_outbound = None;
        true
    }

    pub(crate) fn complete_registration(&mut self, settings_snapshot: &SettingsSnapshot) -> anyhow::Result<()> {
        if self.stopped() {
            anyhow::bail!("bridge stopped during registration");
        }
        if self.settings_snapshot.revision != settings_snapshot.revision {
            anyhow::bail!("bridge settings changed during registration");
        }
        self.connection = Connection::Connected;
        Ok(())
    }

    pub(crate) fn attach_execution_channel(
        &mut self,
        outbound: UnboundedSender<Envelope>,
        registered_runtime: &str,
        registered_session: &SessionStatus,
    ) {
        self.session_outbound = Some(outbound);
        let runtime_changed = self.runtime_version != registered_runtime;
        if self.session != *registered_session || runtime_changed {
            self.send_session_update(None, runtime_changed.then(|| self.runtime_version.clone()));
        }
    }

    /// A session without an obstacle ended on request and starts over.
    pub(crate) fn finish_session(&mut self, settings_snapshot: &SettingsSnapshot, obstacle: Option<Obstacle>) {
        if self.stopped() || self.settings_snapshot.revision != settings_snapshot.revision {
            return;
        }
        self.session_outbound = None;
        self.connection = match obstacle {
            Some(obstacle) => Connection::Retrying { obstacle },
            None => Connection::Connecting,
        };
        // Host code can outlive this connection; only its result clears busy,
        // and a Lost execution session stays Lost until explicitly restarted.
    }

    pub(crate) fn send_session_update(&self, reason_override: Option<Failure>, runtime_version: Option<String>) {
        let Some(outbound) = self.session_outbound.as_ref() else {
            return;
        };
        let (wire_state, default_reason) = self.session.to_wire();
        let update = SessionStateUpdate {
            state: wire_state as i32,
            reason: reason_override.or(default_reason),
            runtime_version,
        };
        let _ = outbound.send(envelope(
            Uuid::new_v4().simple().to_string(),
            Payload::SessionStateUpdate(update),
        ));
    }

    pub(crate) fn begin_execution(
        &mut self,
        request_id: String,
        request: HostExecuteRequest,
        outbound: UnboundedSender<Envelope>,
    ) -> Result<u64, Failure> {
        if !self.connected() {
            return Err(Failure::new(FailureCode::InstanceOffline));
        }
        match &self.session {
            SessionStatus::Ready => {}
            SessionStatus::Busy => return Err(Failure::new(FailureCode::InstanceBusy)),
            SessionStatus::Starting => {
                return Err(Failure::with_message(
                    FailureCode::InstanceOffline,
                    "execution session is starting",
                ));
            }
            SessionStatus::Closed => {
                return Err(Failure::with_message(
                    FailureCode::InstanceOffline,
                    "execution session is closed",
                ));
            }
            SessionStatus::Lost { code, message } => {
                let text = if message.is_empty() {
                    code.clone()
                } else if code.is_empty() || code == FailureCode::HostSessionLost.as_str() {
                    message.clone()
                } else {
                    format!("{message} ({code})")
                };
                return Err(Failure::with_message(FailureCode::HostSessionLost, text));
            }
        }
        self.last_execution_id += 1;
        self.session = SessionStatus::Busy;
        self.execution = Some(Execution::new(self.last_execution_id, request_id, request, outbound));
        self.send_session_update(None, None);
        Ok(self.last_execution_id)
    }

    pub(crate) fn report_session_state(&mut self, reported: ReportedSessionState) -> Option<TransitionEffect> {
        if self.stopped() {
            return None;
        }
        match reported {
            ReportedSessionState::Starting => {
                if self.busy() {
                    return None;
                }
                if self.session != SessionStatus::Starting {
                    self.session = SessionStatus::Starting;
                    self.send_session_update(None, None);
                }
                Some(TransitionEffect {
                    invalidate_steps: false,
                    discard_result_id: None,
                })
            }
            ReportedSessionState::Ready { runtime_version } => {
                if self.busy() {
                    return None;
                }
                let updated_runtime = runtime_version.and_then(|rv| {
                    if rv != self.runtime_version {
                        self.runtime_version = rv.clone();
                        Some(rv)
                    } else {
                        None
                    }
                });
                let state_changed = self.session != SessionStatus::Ready;
                if state_changed || updated_runtime.is_some() {
                    self.session = SessionStatus::Ready;
                    self.send_session_update(None, updated_runtime);
                }
                Some(TransitionEffect {
                    invalidate_steps: false,
                    discard_result_id: None,
                })
            }
            ReportedSessionState::Lost { code, message } => {
                if matches!(self.session, SessionStatus::Closed) {
                    return None;
                }
                let lost_code = code.unwrap_or_else(|| FailureCode::HostSessionLost.as_str().into());
                let lost_message = message.unwrap_or_else(|| FailureCode::HostSessionLost.description().into());
                let mut invalidate_steps = false;
                let mut discard_result_id = None;
                if let Some(exec) = self.execution.as_ref() {
                    if let Stage::Prepared { result_id } = exec.stage {
                        discard_result_id = Some(result_id);
                    }
                    self.flush_output();
                    let exec = self.execution.take().unwrap();
                    let _ = exec.outbound.send(envelope(
                        exec.request_id,
                        Payload::HostExecuteResponse(HostExecuteResponse {
                            status: ExecutionStatus::Failed as i32,
                            traceback: None,
                            error: Some(Failure::with_message(
                                FailureCode::HostSessionLost,
                                lost_message.clone(),
                            )),
                        }),
                    ));
                    invalidate_steps = true;
                }
                let next = SessionStatus::Lost {
                    code: lost_code,
                    message: lost_message,
                };
                if self.session != next {
                    self.session = next;
                    self.send_session_update(None, None);
                }
                Some(TransitionEffect {
                    invalidate_steps,
                    discard_result_id,
                })
            }
            ReportedSessionState::Closed { code, message } => {
                if self.busy() {
                    return None;
                }
                let reason = match (code, message) {
                    (None, None) => None,
                    (code, message) => Some(Failure {
                        code: code.unwrap_or_else(|| FailureCode::BridgeStopped.as_str().into()),
                        message: message.unwrap_or_default(),
                    }),
                };
                if self.session != SessionStatus::Closed || reason.is_some() {
                    self.session = SessionStatus::Closed;
                    self.send_session_update(reason, None);
                }
                Some(TransitionEffect {
                    invalidate_steps: false,
                    discard_result_id: None,
                })
            }
        }
    }

    /// Abandons any in-flight execution, marks the session Closed, and notifies the backend.
    pub(crate) fn abandon(&mut self, reason: Option<String>) -> Option<TransitionEffect> {
        if self.stopped() {
            return None;
        }
        let mut invalidate_steps = false;
        let mut discard_result_id = None;
        let message =
            reason.unwrap_or_else(|| "execution abandoned by detach; host execution outcome is unknown".into());
        if let Some(exec) = self.execution.as_ref() {
            if let Stage::Prepared { result_id } = exec.stage {
                discard_result_id = Some(result_id);
            }
            self.flush_output();
            let exec = self.execution.take().unwrap();
            let _ = exec.outbound.send(envelope(
                exec.request_id,
                Payload::HostExecuteResponse(HostExecuteResponse {
                    status: ExecutionStatus::Failed as i32,
                    traceback: None,
                    error: Some(Failure::with_message(
                        FailureCode::ExecutionDisconnected,
                        message.clone(),
                    )),
                }),
            ));
            invalidate_steps = true;
        }
        self.session = SessionStatus::Closed;
        self.send_session_update(Some(Failure::with_message(FailureCode::BridgeStopped, message)), None);
        Some(TransitionEffect {
            invalidate_steps,
            discard_result_id,
        })
    }
}

#[cfg(test)]
mod tests;
