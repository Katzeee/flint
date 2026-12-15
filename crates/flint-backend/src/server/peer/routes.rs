//! Execution target resolution between local/direct instances and remote Peer Nodes.
//!
//! Each `OutboundPeer` owns its own `known_instances` set, so observed instances persist across
//! transient `Paused`/`Offline` states and disappear automatically when a peer session closes.

use flint_contracts::{
    protocol::{Failure, FailureCode, PeerState},
    remote::LOCAL_NODE_ID,
};

pub(crate) enum ExecutionTarget {
    Local,
    Peer(String),
}

/// Resolves whether an execution targets the local/direct backend or a specific remote Peer Node.
/// Explicit `--node` never falls back across routes. Omitted `--node` rejects ambiguity whenever
/// an instance is reachable through more than one active route (direct + active peer, or multiple
/// active peers) — including while a peer is transiently `Paused` or `Offline` — and surfaces
/// `PeerPaused` / `PeerOffline` when the sole matching peer is paused or offline.
pub(crate) fn resolve_execution_target(
    instance_id: &str,
    explicit_node: Option<&str>,
    has_local_or_direct: bool,
    peer_routes: &[(String, PeerState)],
) -> Result<ExecutionTarget, Failure> {
    if let Some(target_node) = explicit_node {
        return Ok(if target_node == LOCAL_NODE_ID {
            ExecutionTarget::Local
        } else {
            ExecutionTarget::Peer(target_node.to_string())
        });
    }
    match (has_local_or_direct, peer_routes) {
        (_, []) => Ok(ExecutionTarget::Local),
        (false, [(peer_id, PeerState::Connected)]) => Ok(ExecutionTarget::Peer(peer_id.clone())),
        (false, [(_, PeerState::Paused)]) => Err(Failure::new(FailureCode::PeerPaused)),
        (false, [(_, PeerState::Offline)]) => Err(Failure::new(FailureCode::PeerOffline)),
        _ => {
            let peers = peer_routes
                .iter()
                .map(|(id, _)| id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let scope = if has_local_or_direct {
                format!("both directly and via remote node(s) {peers}")
            } else {
                format!("via multiple remote nodes ({peers})")
            };
            Err(Failure::with_message(
                FailureCode::InvalidArguments,
                format!("instance {instance_id} is reachable {scope}; pass --node to disambiguate"),
            ))
        }
    }
}
