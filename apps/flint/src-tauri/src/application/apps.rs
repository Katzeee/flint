//! Host applications on the backend's machine.
use super::{Application, Result};
use flint_contracts::{
    protocol::{envelope::Payload, *},
    remote::{NodeTarget, parse_node_target},
};
use flint_hosts::HostKind;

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
        host_kind: Option<HostKind>,
        name: Option<String>,
        node_id: Option<String>,
    ) -> Result<App> {
        self.query(
            Payload::AttachRequest(AttachRequest {
                pid,
                host_kind: host_kind.map(|host| host.to_string()),
                name,
                node_id,
            }),
            |response| match response {
                Payload::AttachResponse(response) => response.app,
                _ => None,
            },
        )
        .await
    }
}
