//! Route table and disambiguation between local/direct instances and remote Peer Nodes.
//!
//! Only an unfiltered `list_apps` snapshot replaces a peer's route entries; filtered queries
//! (`--host`) and `attach` merge incrementally so filtering never erases unrelated routes.

use flint_contracts::{
    protocol::{App, Failure, FailureCode},
    remote::LOCAL_NODE_ID,
};
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct PeerRouteTable {
    /// Cached `instance_id -> peer_id` for registered apps on remote peers.
    entries: HashMap<String, String>,
}

impl PeerRouteTable {
    pub(super) fn clear_peer(&mut self, peer_id: &str) {
        self.entries.retain(|_, owner| owner != peer_id);
    }

    /// Replaces all cached routes for `peer_id` from a complete (unfiltered) `list_apps` snapshot.
    pub(super) fn replace_peer(&mut self, peer_id: &str, apps: &[App]) {
        self.clear_peer(peer_id);
        self.merge_peer(peer_id, apps);
    }

    /// Incrementally merges routes from a filtered query or single `attach` without erasing
    /// other instances previously discovered on `peer_id`.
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
/// same `instance_id` is simultaneously reachable directly and via a Connected Peer Node.
pub(crate) fn resolve_execution_target(
    instance_id: &str,
    explicit_node: Option<&str>,
    has_local_or_direct: bool,
    connected_peer: Option<String>,
) -> Result<ExecutionTarget, Failure> {
    if let Some(target_node) = explicit_node {
        if target_node == LOCAL_NODE_ID {
            return Ok(ExecutionTarget::Local);
        }
        return Ok(ExecutionTarget::Peer(target_node.to_string()));
    }
    match (has_local_or_direct, connected_peer) {
        (true, Some(peer_id)) => Err(Failure::with_message(
            FailureCode::InvalidArguments,
            format!(
                "instance {instance_id} is reachable both directly and via remote node {peer_id}; pass --node to disambiguate"
            ),
        )),
        (false, Some(peer_id)) => Ok(ExecutionTarget::Peer(peer_id)),
        _ => Ok(ExecutionTarget::Local),
    }
}
