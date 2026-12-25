//! Single-owner dispatch table for unary Peer RPC commands:
//! capability requirement, activity accounting, timeout, audit metadata, framing, and local execution.

use super::*;
use flint_contracts::{
    protocol::{
        Failure, PeerAttachRequest, PeerAttachResponse, PeerDetachRequest, PeerDetachResponse, PeerFocusAppRequest,
        PeerFocusAppResponse, PeerGetAppInfoRequest, PeerGetAppInfoResponse, PeerListAppsRequest, PeerListAppsResponse,
    },
    remote::PEER_LIST_APPS_TIMEOUT,
};

pub(super) enum PeerCommand {
    ListApps(PeerListAppsRequest),
    GetAppInfo(PeerGetAppInfoRequest),
    FocusApp(PeerFocusAppRequest),
    Attach(PeerAttachRequest),
    Detach(PeerDetachRequest),
}

impl PeerCommand {
    pub(super) fn from_payload(payload: Payload) -> std::result::Result<Self, Box<Payload>> {
        match payload {
            Payload::PeerListAppsRequest(req) => Ok(Self::ListApps(req)),
            Payload::PeerGetAppInfoRequest(req) => Ok(Self::GetAppInfo(req)),
            Payload::PeerFocusAppRequest(req) => Ok(Self::FocusApp(req)),
            Payload::PeerAttachRequest(req) => Ok(Self::Attach(req)),
            Payload::PeerDetachRequest(req) => Ok(Self::Detach(req)),
            other => Err(Box::new(other)),
        }
    }

    pub(super) fn into_payload(self) -> Payload {
        match self {
            Self::ListApps(req) => Payload::PeerListAppsRequest(req),
            Self::GetAppInfo(req) => Payload::PeerGetAppInfoRequest(req),
            Self::FocusApp(req) => Payload::PeerFocusAppRequest(req),
            Self::Attach(req) => Payload::PeerAttachRequest(req),
            Self::Detach(req) => Payload::PeerDetachRequest(req),
        }
    }

    pub(super) fn required_capability(&self) -> &'static str {
        match self {
            Self::ListApps(_) | Self::FocusApp(_) => "apps",
            Self::GetAppInfo(req) => {
                if req.preview {
                    "preview"
                } else {
                    "apps"
                }
            }
            Self::Attach(_) | Self::Detach(_) => "attach",
        }
    }

    /// Polling queries (`ListApps`) do not count as activity so Desktop refresh never blocks idle reclamation.
    pub(super) fn counts_as_activity(&self) -> bool {
        !matches!(self, Self::ListApps(_))
    }

    /// Audit log `(action, target, summary)` for user-initiated operations on the helper node.
    pub(super) fn audit_target(&self) -> Option<(&'static str, String, String)> {
        match self {
            Self::ListApps(_) => None,
            Self::GetAppInfo(req) => {
                let action = if req.preview { "preview" } else { "info" };
                Some((
                    action,
                    format!("pid:{}", req.pid),
                    format!("{action} local pid {}", req.pid),
                ))
            }
            Self::FocusApp(req) => Some((
                "focus",
                format!("pid:{}", req.pid),
                format!("focus local pid {}", req.pid),
            )),
            Self::Attach(req) => Some((
                "attach",
                format!("pid:{}", req.pid),
                format!("attach local pid {}", req.pid),
            )),
            Self::Detach(req) => Some((
                "detach",
                req.instance_id.clone(),
                format!("detach local instance {}", req.instance_id),
            )),
        }
    }

    pub(super) fn timeout(&self, base: Duration) -> Duration {
        match self {
            Self::ListApps(_) => PEER_LIST_APPS_TIMEOUT,
            Self::GetAppInfo(_) | Self::FocusApp(_) | Self::Detach(_) => base,
            Self::Attach(_) => base + Duration::from_secs(5),
        }
    }

    pub(super) async fn execute_local(self, backend: &BackendHandle) -> std::result::Result<Payload, Failure> {
        match self {
            Self::ListApps(req) => apps::list_local_node(backend, req.host, false)
                .await
                .map(|apps| Payload::PeerListAppsResponse(PeerListAppsResponse { apps })),
            Self::GetAppInfo(req) => apps::info_local(backend, req.pid, req.preview)
                .await
                .map(|info| Payload::PeerGetAppInfoResponse(PeerGetAppInfoResponse { info: Some(info) })),
            Self::FocusApp(req) => apps::focus_local(backend, req.pid)
                .await
                .map(|()| Payload::PeerFocusAppResponse(PeerFocusAppResponse {})),
            Self::Attach(req) => apps::attach_local(backend, req.pid, req.host_kind, req.name, req.force)
                .await
                .map(|app| Payload::PeerAttachResponse(PeerAttachResponse { app: Some(app) })),
            Self::Detach(req) => apps::detach_local(backend, req.instance_id).await.map(|resp| {
                Payload::PeerDetachResponse(PeerDetachResponse {
                    instance_id: resp.instance_id,
                    detached: resp.detached,
                })
            }),
        }
    }
}
