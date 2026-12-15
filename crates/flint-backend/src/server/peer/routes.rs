//! Route table and disambiguation between local/direct instances and remote Peer Nodes.
//!
//! Only an unfiltered `list_apps` snapshot replaces a peer's route entries; filtered queries
//! (`--host`) and `attach` merge incrementally so filtering never erases unrelated routes.
//! Routes persist across transient `Paused`/`Offline` states and are cleared only when a peer closes.

use flint_contracts::{
    protocol::{App, Failure, FailureCode, PeerState},
    remote::LOCAL_NODE_ID,
};
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct PeerRouteTable {
    entries: HashMap<String, String>,
}

impl PeerRouteTable {
    pub(super) fn clear_peer(&mut self, peer_id: &str) {
        self.entries.retain(|_, owner| owner != peer_id);
    }

    pub(super) fn replace_peer(&mut self, peer_id: &str, apps: &[App]) {
        self.clear_peer(peer_id);
        self.merge_peer(peer_id, apps);
    }

    pub(super) fn merge_peer(&mut self, peer_id: &str, apps: &[App]) {
        for app in apps {
            if app.registration.is_some() {
                self.entries.insert(app.instance_id.clone(), peer_id.to_string());
            }
        }
    }

    pub(super) fn insert_single(&mut self, instance_id: String, peer_id: String) {
        self.entries.insert(instance_id, peer_id);
    }

    pub(super) fn peer_for(&self, instance_id: &str) -> Option<&str> {
        self.entries.get(instance_id).map(String::as_str)
    }
}

pub(crate) enum ExecutionTarget {
    Local,
    Peer(String),
}

/// Resolves whether an execution targets the local/direct backend or a specific remote Peer Node.
/// Explicit `--node` never falls back across routes; omitted `--node` rejects ambiguity when the
/// same `instance_id` is simultaneously reachable directly and via a Connected Peer Node, and
/// surfaces `PeerPaused` / `PeerOffline` when a remote peer owning that instance is paused or offline.
pub(crate) fn resolve_execution_target(
    instance_id: &str,
    explicit_node: Option<&str>,
    has_local_or_direct: bool,
    peer_route: Option<(String, PeerState)>,
) -> Result<ExecutionTarget, Failure> {
    if let Some(target_node) = explicit_node {
        return Ok(if target_node == LOCAL_NODE_ID {
            ExecutionTarget::Local
        } else {
            ExecutionTarget::Peer(target_node.to_string())
        });
    }
    match (has_local_or_direct, peer_route) {
        (true, Some((peer_id, PeerState::Connected))) => Err(Failure::with_message(
            FailureCode::InvalidArguments,
            format!(
                "instance {instance_id} is reachable both directly and via remote node {peer_id}; pass --node to disambiguate"
            ),
        )),
        (false, Some((peer_id, PeerState::Connected))) => Ok(ExecutionTarget::Peer(peer_id)),
        (false, Some((_, PeerState::Paused))) => Err(Failure::new(FailureCode::PeerPaused)),
        (false, Some((_, PeerState::Offline))) => Err(Failure::new(FailureCode::PeerOffline)),
        _ => Ok(ExecutionTarget::Local),
    }
}
