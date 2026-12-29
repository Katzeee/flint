//! Node listing and Peer-to-Peer remote assistance product operations.
use super::{Application, Result};
use flint_contracts::protocol::{envelope::Payload, *};

impl Application {
    pub async fn nodes(&self) -> Result<Vec<NodeInfo>> {
        self.query(
            Payload::ListNodesRequest(ListNodesRequest {}),
            |response| match response {
                Payload::ListNodesResponse(response) => Some(response.nodes),
                _ => None,
            },
        )
        .await
    }

    pub async fn create_remote_invite(&self, name: String, ttl_ms: Option<u64>) -> Result<CreateRemoteInviteResponse> {
        self.query(
            Payload::CreateRemoteInviteRequest(CreateRemoteInviteRequest { name, ttl_ms }),
            |response| match response {
                Payload::CreateRemoteInviteResponse(response) => Some(response),
                _ => None,
            },
        )
        .await
    }

    pub async fn wait_for_peer(&self, peer_id: String, timeout_ms: Option<u64>) -> Result<PeerSessionInfo> {
        self.query(
            Payload::WaitForPeerRequest(WaitForPeerRequest { peer_id, timeout_ms }),
            |response| match response {
                Payload::WaitForPeerResponse(response) => response.peer,
                _ => None,
            },
        )
        .await
    }

    pub async fn list_peers(&self) -> Result<ListPeersResponse> {
        self.query(
            Payload::ListPeersRequest(ListPeersRequest {}),
            |response| match response {
                Payload::ListPeersResponse(response) => Some(*response),
                _ => None,
            },
        )
        .await
    }

    pub async fn revoke_peer(&self, peer_id: String) -> Result<PeerSessionInfo> {
        self.query(
            Payload::RevokePeerRequest(RevokePeerRequest { peer_id }),
            |response| match response {
                Payload::RevokePeerResponse(response) => response.peer,
                _ => None,
            },
        )
        .await
    }

    pub async fn inspect_remote_invite(&self, invite: String) -> Result<PendingInboundInvite> {
        self.query(
            Payload::InspectRemoteInviteRequest(InspectRemoteInviteRequest { invite }),
            |response| match response {
                Payload::InspectRemoteInviteResponse(response) => response.pending,
                _ => None,
            },
        )
        .await
    }

    pub async fn cancel_pending_inbound(&self) -> Result<bool> {
        self.query(
            Payload::CancelPendingInboundRequest(CancelPendingInboundRequest {}),
            |response| match response {
                Payload::CancelPendingInboundResponse(response) => Some(response.cancelled),
                _ => None,
            },
        )
        .await
    }

    pub async fn join_remote_session(&self, invite: String, node_name: String) -> Result<PeerSessionInfo> {
        self.query(
            Payload::JoinRemoteSessionRequest(JoinRemoteSessionRequest {
                node_name,
                target: Some(join_remote_session_request::Target::Invite(invite)),
            }),
            |response| match response {
                Payload::JoinRemoteSessionResponse(response) => response.session,
                _ => None,
            },
        )
        .await
    }

    pub async fn approve_pending_inbound(&self, peer_id: String, node_name: String) -> Result<PeerSessionInfo> {
        self.query(
            Payload::JoinRemoteSessionRequest(JoinRemoteSessionRequest {
                node_name,
                target: Some(join_remote_session_request::Target::PendingPeerId(peer_id)),
            }),
            |response| match response {
                Payload::JoinRemoteSessionResponse(response) => response.session,
                _ => None,
            },
        )
        .await
    }

    pub async fn set_inbound_assist_paused(&self, paused: bool) -> Result<PeerSessionInfo> {
        self.query(
            Payload::SetInboundAssistPausedRequest(SetInboundAssistPausedRequest { paused }),
            |response| match response {
                Payload::SetInboundAssistPausedResponse(response) => response.session,
                _ => None,
            },
        )
        .await
    }

    pub async fn leave_inbound_assist(&self) -> Result<PeerSessionInfo> {
        self.query(
            Payload::LeaveInboundAssistRequest(LeaveInboundAssistRequest {}),
            |response| match response {
                Payload::LeaveInboundAssistResponse(response) => response.session,
                _ => None,
            },
        )
        .await
    }

    pub async fn inbound_activity(&self, limit: u32) -> Result<Vec<RemoteActivityEntry>> {
        self.query(
            Payload::GetInboundActivityRequest(GetInboundActivityRequest { limit }),
            |response| match response {
                Payload::GetInboundActivityResponse(response) => Some(response.entries),
                _ => None,
            },
        )
        .await
    }
}
