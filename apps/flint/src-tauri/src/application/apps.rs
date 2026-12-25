//! Host applications on the backend's machine.
use super::{Application, Failure, FailureCode, PrepareEnvOutcome, Result};
use flint_contracts::{
    protocol::{envelope::Payload, *},
    remote::{NodeTarget, parse_node_target},
};

impl Application {
    pub async fn apps(&self, host: Option<String>, node_id: Option<String>) -> Result<Vec<App>> {
        self.query(
            Payload::ListAppsRequest(ListAppsRequest { host, node_id }),
            |response| match response {
                Payload::ListAppsResponse(response) => Some(response.apps),
                _ => None,
            },
        )
        .await
    }

    pub async fn app_info(&self, pid: u32, preview: bool, node_id: Option<String>) -> Result<GetAppInfoResponse> {
        self.query(
            Payload::GetAppInfoRequest(GetAppInfoRequest { pid, preview, node_id }),
            |response| match response {
                Payload::GetAppInfoResponse(response) => Some(response),
                _ => None,
            },
        )
        .await
    }

    pub async fn focus_app(&self, pid: u32, node_id: Option<String>) -> Result<()> {
        if !matches!(parse_node_target(node_id.as_deref()), NodeTarget::Peer(_)) {
            if let Some(backend) = self.backend_status().await? {
                flint_hosts::allow_focus(backend.pid);
            }
        }
        self.query(
            Payload::FocusAppRequest(FocusAppRequest { pid, node_id }),
            |response| match response {
                Payload::FocusAppResponse(_) => Some(()),
                _ => None,
            },
        )
        .await
    }

    pub async fn attach(
        &self,
        pid: u32,
        host_kind: Option<String>,
        name: Option<String>,
        node_id: Option<String>,
        force: bool,
    ) -> Result<App> {
        self.query(
            Payload::AttachRequest(AttachRequest {
                pid,
                host_kind,
                name,
                node_id,
                force,
            }),
            |response| match response {
                Payload::AttachResponse(response) => response.app,
                _ => None,
            },
        )
        .await
    }

    pub async fn detach(&self, instance_id: String, node_id: Option<String>) -> Result<DetachResponse> {
        self.query(
            Payload::DetachRequest(DetachRequest { instance_id, node_id }),
            |response| match response {
                Payload::DetachResponse(response) => Some(response),
                _ => None,
            },
        )
        .await
    }

    pub async fn prepare_host(&self, host_id: String) -> Result<PrepareEnvOutcome> {
        let state = self.config.state.clone();
        let registry = self.hosts();
        tokio::task::spawn_blocking(move || {
            let plugin = registry.get(&host_id).ok_or_else(|| {
                Failure::with_message(FailureCode::InvalidArguments, format!("unknown host {host_id:?}"))
            })?;
            plugin
                .prepare_env(&state)
                .map_err(|error| Failure::caused_by(FailureCode::CommandFailed, error.as_ref()))
        })
        .await
        .map_err(|error| Failure::caused_by(FailureCode::InternalError, &error))?
    }
}
