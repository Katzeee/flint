use crate::{
    execution::Execution,
    settings::{ApplyResult, HostSettings, SettingsSnapshot},
};
use flint_contracts::protocol::{Envelope, HostExecuteRequest};
use serde::Serialize;
use std::sync::Arc;
use tokio::sync::{mpsc::UnboundedSender, watch};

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

#[derive(Serialize)]
pub(crate) struct StatusSnapshot<'a> {
    instance_id: &'a str,
    connection: &'a Connection,
    busy: bool,
    settings: &'a HostSettings,
    #[serde(skip_serializing_if = "Option::is_none")]
    resolved_port: Option<u16>,
}

pub(crate) struct BridgeState {
    instance_id: String,
    settings_snapshot: Arc<SettingsSnapshot>,
    resolved_port: Option<u16>,
    connection: Connection,
    last_execution_id: u64,
    pub(crate) execution: Option<Execution>,
}

// Callers hold the same mutex for settings changes, registration commits, and
// execution admission: checking a revision and publishing state are indivisible.
impl BridgeState {
    pub(crate) fn new(instance_id: String, settings_snapshot: Arc<SettingsSnapshot>) -> Self {
        let resolved_port = settings_snapshot.settings.port;
        Self {
            instance_id,
            settings_snapshot,
            resolved_port,
            connection: Connection::Connecting,
            last_execution_id: 0,
            execution: None,
        }
    }

    pub(crate) fn connected(&self) -> bool {
        matches!(self.connection, Connection::Connected)
    }

    pub(crate) fn busy(&self) -> bool {
        self.execution.is_some()
    }

    pub(crate) fn stopped(&self) -> bool {
        matches!(self.connection, Connection::Stopped)
    }

    pub(crate) fn stop(&mut self) {
        self.connection = Connection::Stopped;
    }

    pub(crate) fn instance_id(&self) -> &str {
        &self.instance_id
    }

    pub(crate) fn status(&self) -> StatusSnapshot<'_> {
        StatusSnapshot {
            instance_id: &self.instance_id,
            connection: &self.connection,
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
        updates.send_replace(self.settings_snapshot.clone());
        ApplyResult::Applied
    }

    pub(crate) fn reconnect(&mut self) -> bool {
        if self.stopped() {
            return false;
        }
        self.connection = Connection::Connecting;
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

    /// A session without an obstacle ended on request and starts over.
    pub(crate) fn finish_session(&mut self, settings_snapshot: &SettingsSnapshot, obstacle: Option<Obstacle>) {
        if self.stopped() || self.settings_snapshot.revision != settings_snapshot.revision {
            return;
        }
        self.connection = match obstacle {
            Some(obstacle) => Connection::Retrying { obstacle },
            None => Connection::Connecting,
        };
        // Host code can outlive this connection; only its result clears busy.
    }

    pub(crate) fn begin_execution(
        &mut self,
        request_id: String,
        request: HostExecuteRequest,
        outbound: UnboundedSender<Envelope>,
    ) -> Option<u64> {
        if !self.connected() || self.busy() {
            return None;
        }
        self.last_execution_id += 1;
        self.execution = Some(Execution::new(self.last_execution_id, request_id, request, outbound));
        Some(self.last_execution_id)
    }
}

#[cfg(test)]
mod tests;
