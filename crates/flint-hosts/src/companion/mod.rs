//! Companion host launch description: stages files, resolves the Companion environment, and runs declared target probes.

mod env;
mod python;

pub use env::{CompanionCommand, CompanionEnv, EnvError, PrepareEnvOutcome};

use crate::{
    discovery::process_executable,
    layout::{Layout, stage},
    os::net::listening_tcp_ports,
};
use flint_contracts::{config::StateDir, instance::TargetProcess};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

#[derive(Debug, thiserror::Error)]
pub enum CompanionPrepareError {
    #[error(transparent)]
    EnvNotPrepared(#[from] EnvError),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

/// Target process metadata delivered to a Companion Bridge on start.
/// Kept distinct from `TargetProcess` so BridgeCore's process-liveness check stays strict on `(pid, instance_id)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompanionTarget {
    pub pid: u32,
    pub instance_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub executable: Option<String>,
}

/// Optional OS-level target inspection declared by a Companion host plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetProbe {
    ListeningPorts,
}

impl TargetProbe {
    fn key(self) -> &'static str {
        match self {
            Self::ListeningPorts => "listening_ports",
        }
    }

    fn collect(self, pid: u32) -> Value {
        match self {
            Self::ListeningPorts => json!(listening_tcp_ports(pid)),
        }
    }
}

/// Everything the backend's Companion supervisor needs to spawn and start one Companion subprocess.
#[derive(Debug, Clone)]
pub struct CompanionLaunch {
    pub command: CompanionCommand,
    pub target: CompanionTarget,
    pub context: Map<String, Value>,
}

pub struct CompanionAttach {
    pub(crate) host_id: String,
    pub(crate) layout: Layout,
    pub(crate) env: CompanionEnv,
    pub(crate) probes: Vec<TargetProbe>,
}

impl CompanionAttach {
    pub fn host_id(&self) -> &str {
        &self.host_id
    }

    pub fn env(&self) -> &CompanionEnv {
        &self.env
    }

    pub fn probes(&self) -> &[TargetProbe] {
        &self.probes
    }

    /// Resolves the prepared Companion environment, stages the host layout, and collects declared probes.
    pub fn prepare_launch(
        self,
        target: &TargetProcess,
        state: &StateDir,
    ) -> Result<CompanionLaunch, CompanionPrepareError> {
        let staged_root = stage(&state.attach_staging(), &self.layout).map_err(CompanionPrepareError::Other)?;
        let command = self.env.resolve_command(state, &self.host_id, &staged_root)?;
        let executable = process_executable(target.pid);
        let mut context = Map::new();
        for probe in &self.probes {
            context.insert(probe.key().to_owned(), probe.collect(target.pid));
        }
        Ok(CompanionLaunch {
            command,
            target: CompanionTarget {
                pid: target.pid,
                instance_id: target.instance_id.clone(),
                executable,
            },
            context,
        })
    }
}
