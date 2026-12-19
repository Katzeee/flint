//! Companion host launch description: stages files, resolves the host runtime, and enumerates target ports.

use crate::{
    layout::{Layout, stage},
    os::net::listening_tcp_ports,
    runtime::{CompanionCommand, EnvError, HostRuntime},
};
use flint_contracts::config::StateDir;

#[derive(Debug, thiserror::Error)]
pub enum CompanionPrepareError {
    #[error(transparent)]
    EnvNotPrepared(#[from] EnvError),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

/// Everything the backend's Companion supervisor needs to spawn and start one Companion subprocess.
#[derive(Debug, Clone)]
pub struct CompanionLaunch {
    pub command: CompanionCommand,
    pub module: String,
    pub listening_ports: Vec<u16>,
}

pub struct CompanionAttach {
    pub(crate) host_id: String,
    pub(crate) layout: Layout,
    pub(crate) module: String,
    pub(crate) runtime: HostRuntime,
}

impl CompanionAttach {
    pub fn host_id(&self) -> &str {
        &self.host_id
    }

    pub fn runtime(&self) -> &HostRuntime {
        &self.runtime
    }

    /// Resolves the prepared runtime, stages the host layout, and snapshots `target_pid`'s listening TCP ports.
    pub fn prepare_launch(self, target_pid: u32, state: &StateDir) -> Result<CompanionLaunch, CompanionPrepareError> {
        let staged_root = stage(&state.attach_staging(), &self.layout).map_err(CompanionPrepareError::Other)?;
        let command = self.runtime.resolve_command(state, &self.host_id, &staged_root)?;
        let listening_ports = listening_tcp_ports(target_pid);
        Ok(CompanionLaunch {
            command,
            module: self.module,
            listening_ports,
        })
    }
}
