//! The product API shared by application frontends.
//!
//! Operations on a machine's host applications and workflows are backend requests
//! over the control protocol and never start a process implicitly; `start_backend`
//! establishes one. Bridge exports write to the caller's file system.

mod apps;
mod bridge;
mod control;
mod remote;
mod workflows;

use flint_hosts::HostRegistry;
use serde::Serialize;
use std::{
    path::PathBuf,
    sync::{Arc, OnceLock},
};

pub use bridge::ExportResult;
pub use control::{BackendStopped, Snapshot, StateSubscription};
use flint_contracts::config::Config;
pub use flint_contracts::protocol::{
    AddressAttempt, App, CreateRemoteInviteResponse, DEFAULT_WORKFLOW_ID, DetachResponse, DialStage, ExecuteRequest,
    ExecuteResponse, Execution, ExecutionStatus, ExecutionView, Failure, FailureCode, GetAppInfoResponse,
    InspectRemoteInviteResponse, ListPeersResponse, LocalReachability, NetworkAddressKind, NodeInfo, PeerSessionInfo,
    PeerState, PendingInboundInviteInfo, PingResponse, RemoteActivityEntry, RemoteDiagnosticEvent, SessionState,
    StartWorkflowRequest, StartWorkflowResponse, StateChangedEvent, StateTopic, Workflow, WorkflowSummary,
};
pub use flint_hosts::PrepareEnvOutcome;
pub type Result<T> = std::result::Result<T, Failure>;

#[derive(Serialize, specta::Type)]
pub struct ApplicationInfo {
    pub version: &'static str,
    pub state_dir: PathBuf,
}

pub struct Application {
    config: Config,
    hosts: OnceLock<Arc<HostRegistry>>,
}

impl Application {
    /// Loads the product runtime without creating files or starting a backend.
    pub fn load() -> Result<Self> {
        Ok(Self {
            config: Config::load().map_err(|error| Failure::caused_by(FailureCode::CommandFailed, error.as_ref()))?,
            hosts: OnceLock::new(),
        })
    }

    pub(crate) fn hosts(&self) -> Arc<HostRegistry> {
        self.hosts
            .get_or_init(|| Arc::new(HostRegistry::load(&self.config.state)))
            .clone()
    }

    pub fn info(&self) -> ApplicationInfo {
        ApplicationInfo {
            version: env!("CARGO_PKG_VERSION"),
            state_dir: self.config.state.root().to_path_buf(),
        }
    }
}

#[cfg(test)]
mod tests;
