//! Peer-to-peer remote assistance state machine, connection multiplexing, and lifecycle clocks.
//!
//! All peer credentials and session state live strictly in memory and vanish on backend restart.

pub(super) mod helper;
pub(super) mod initiator;
pub(super) mod routes;
pub(super) mod tls;

use super::*;
use crate::store::now as iso_now;
use chrono::Utc;
use flint_contracts::{
    protocol::{
        App, CreateRemoteInviteResponse, ExecuteResponse, ExecutionStatus, Failure, FailureCode, HostExecuteResponse,
        ListPeersResponse, NodeInfo, PeerGoodbye, PeerSessionInfo, PeerState, RemoteActivityEntry,
    },
    remote::{
        GOODBYE_WRITE_TIMEOUT, HANDSHAKE_TIMEOUT, IDLE_TIMEOUT, INVITE_TTL, InvitePayload, LOCAL_NODE_ID,
        MAX_INVITE_ADDRESSES, RECONNECT_WINDOW, default_capabilities, encode_invite, generate_peer_id,
        generate_secret_256, hash_secret, is_allowed_peer_ip,
    },
};
use std::{
    collections::{HashMap, VecDeque},
    net::SocketAddr,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::{
    sync::{mpsc, oneshot},
    time::Instant,
};
use tokio_util::sync::CancellationToken;

const MAX_RECENT_ENDED: usize = 20;
const MAX_ACTIVITY_ENTRIES: usize = 200;
pub(super) const PEER_OUTPUT_CHUNK_BYTES: usize = 32 * 1024;

static NEXT_CONN_GEN: AtomicU64 = AtomicU64::new(1);
static NEXT_SLOT_ID: AtomicU64 = AtomicU64::new(1);

pub(super) fn next_conn_gen() -> u64 {
    NEXT_CONN_GEN.fetch_add(1, Ordering::Relaxed)
}

pub(super) fn next_slot_id() -> u64 {
    NEXT_SLOT_ID.fetch_add(1, Ordering::Relaxed)
}

/// Priority-lane outbound channel for a live multiplexed Peer TCP stream.
/// Heartbeats travel on a dedicated high-priority queue so large previews or bursty stdout
/// cannot starve the 2s/8s keepalive loop.
#[derive(Clone)]
pub(super) struct PeerChannel {
    pub(super) heartbeat_tx: mpsc::Sender<Envelope>,
    pub(super) rpc_tx: mpsc::Sender<Envelope>,
    pub(super) cancel: CancellationToken,
}

impl PeerChannel {
    pub(super) fn try_send_heartbeat(&self, msg: Envelope) -> bool {
        self.heartbeat_tx.try_send(msg).is_ok()
    }

    pub(super) async fn send_rpc(&self, msg: Envelope) -> std::result::Result<(), Failure> {
        self.rpc_tx
            .send(msg)
            .await
            .map_err(|_| Failure::new(FailureCode::PeerOffline))
    }

    pub(super) fn try_send_goodbye(&self, reason: &str) {
        let msg = envelope(
            Uuid::new_v4().simple().to_string(),
            Payload::PeerGoodbye(PeerGoodbye {
                reason: reason.to_string(),
            }),
        );
        let _ = self.heartbeat_tx.try_send(msg);
    }
}

pub(super) enum PendingPeerRequest {
    Unary(oneshot::Sender<std::result::Result<Payload, Failure>>),
    Execution {
        backend: BackendHandle,
        workflow: String,
        execution: String,
        result: oneshot::Sender<ExecuteResponse>,
    },
}

impl PendingPeerRequest {
    pub(super) fn fail_disconnected(self) {
        match self {
            Self::Unary(tx) => {
                let _ = tx.send(Err(Failure::new(FailureCode::PeerOffline)));
            }
            Self::Execution {
                backend,
                workflow,
                execution,
                result,
            } => {
                let response = HostExecuteResponse {
                    status: ExecutionStatus::Failed as i32,
                    traceback: None,
                    error: Some(Failure::new(FailureCode::ExecutionDisconnected)),
                };
                let sink = executions::ExecutionSink::Workflow {
                    backend,
                    workflow,
                    execution,
                    result,
                };
                sink.on_finish(response);
            }
        }
    }
}

/// An initiator-side (A) Peer session tracking one invited / connected remote Node (B).
pub(super) struct OutboundPeer {
    pub(super) peer_id: String,
    pub(super) initiator_name: String,
    pub(super) helper_name: Option<String>,
    pub(super) state: PeerState,
    pub(super) invite_secret_hash: Option<[u8; 32]>,
    pub(super) credential_hash: Option<[u8; 32]>,
    pub(super) requested_capabilities: Vec<String>,
    pub(super) negotiated_capabilities: Vec<String>,
    pub(super) allow_reconnect: bool,
    pub(super) conn_gen: u64,
    pub(super) pause_revision: u64,
    pub(super) channel: Option<PeerChannel>,
    pub(super) remote_address: Option<String>,
    pub(super) pending_rpcs: HashMap<String, PendingPeerRequest>,
    pub(super) waiters: Vec<oneshot::Sender<std::result::Result<PeerSessionInfo, Failure>>>,
    /// Number of real active operations (exec/attach/info/focus); blocks idle timeout.
    pub(super) active_ops: usize,
    // Monotonic deadlines (never wall clock).
    pub(super) invite_deadline: Instant,
    pub(super) handshake_deadline: Option<Instant>,
    pub(super) offline_deadline: Option<Instant>,
    pub(super) last_activity: Instant,
    pub(super) last_heartbeat: Instant,
    // Display timestamps (RFC 3339).
    pub(super) created_at: String,
    pub(super) expires_at: String,
    pub(super) connected_at: Option<String>,
    pub(super) last_activity_iso: Option<String>,
    pub(super) end_reason: Option<String>,
}

impl OutboundPeer {
    pub(super) fn display_name(&self) -> String {
        self.helper_name
            .clone()
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| self.initiator_name.clone())
    }

    pub(super) fn to_info(&self) -> PeerSessionInfo {
        let caps = if self.negotiated_capabilities.is_empty() {
            self.requested_capabilities.clone()
        } else {
            self.negotiated_capabilities.clone()
        };
        PeerSessionInfo {
            peer_id: self.peer_id.clone(),
            role: "initiator".into(),
            name: self.display_name(),
            state: self.state as i32,
            capabilities: caps,
            created_at: self.created_at.clone(),
            expires_at: (self.state == PeerState::Pending).then(|| self.expires_at.clone()),
            connected_at: self.connected_at.clone(),
            last_activity_at: self.last_activity_iso.clone(),
            end_reason: self.end_reason.clone(),
            remote_address: self.remote_address.clone(),
        }
    }

    pub(super) fn to_node_info(&self) -> NodeInfo {
        NodeInfo {
            node_id: self.peer_id.clone(),
            name: self.display_name(),
            local: false,
            role: "outbound_peer".into(),
            state: self.state as i32,
            capabilities: self.negotiated_capabilities.clone(),
            connected_at: self.connected_at.clone(),
            last_activity_at: self.last_activity_iso.clone(),
        }
    }
}

/// Helper-side (B) single active inbound assistance session.
pub(super) struct InboundAssist {
    /// Local monotonic reservation ID preventing stale async join/close callbacks from
    /// mutating or releasing a newer inbound session.
    pub(super) slot_id: u64,
    pub(super) peer_id: String,
    pub(super) initiator_name: String,
    pub(super) helper_node_name: String,
    pub(super) state: PeerState,
    pub(super) remote_addr: Option<SocketAddr>,
    pub(super) fingerprint: String,
    pub(super) credential: Option<String>,
    pub(super) negotiated_capabilities: Vec<String>,
    /// Local pause state owned by B independently of network connectivity.
    pub(super) local_paused: bool,
    pub(super) pause_revision: u64,
    pub(super) allow_reconnect: bool,
    pub(super) conn_gen: u64,
    pub(super) channel: Option<PeerChannel>,
    pub(super) shutdown: CancellationToken,
    pub(super) active_ops: usize,
    pub(super) offline_deadline: Option<Instant>,
    pub(super) last_activity: Instant,
    pub(super) created_at: String,
    pub(super) connected_at: Option<String>,
    pub(super) last_activity_iso: Option<String>,
    pub(super) end_reason: Option<String>,
    pub(super) cleanup_pending: bool,
}

impl InboundAssist {
    pub(super) fn to_info(&self) -> PeerSessionInfo {
        PeerSessionInfo {
            peer_id: self.peer_id.clone(),
            role: "helper".into(),
            name: self.initiator_name.clone(),
            state: self.state as i32,
            capabilities: self.negotiated_capabilities.clone(),
            created_at: self.created_at.clone(),
            expires_at: None,
            connected_at: self.connected_at.clone(),
            last_activity_at: self.last_activity_iso.clone(),
            end_reason: self.end_reason.clone(),
            remote_address: self.remote_addr.map(|a| a.to_string()),
        }
    }
}

#[derive(Default)]
pub(super) struct PeerStateStore {
    pub(super) outbound: HashMap<String, OutboundPeer>,
    pub(super) inbound: Option<InboundAssist>,
    pub(super) recent_ended: VecDeque<PeerSessionInfo>,
    pub(super) inbound_activity: VecDeque<RemoteActivityEntry>,
    pub(self) routes: routes::PeerRouteTable,
}

impl PeerStateStore {
    pub(super) fn record_ended(&mut self, info: PeerSessionInfo) {
        self.recent_ended.push_front(info);
        while self.recent_ended.len() > MAX_RECENT_ENDED {
            self.recent_ended.pop_back();
        }
    }

    pub(super) fn record_activity(
        &mut self,
        action: &str,
        target: impl Into<String>,
        outcome: &str,
        summary: impl Into<String>,
    ) {
        self.inbound_activity.push_front(RemoteActivityEntry {
            timestamp: iso_now(),
            action: action.to_string(),
            target: target.into(),
            outcome: outcome.to_string(),
            summary: summary.into(),
        });
        while self.inbound_activity.len() > MAX_ACTIVITY_ENTRIES {
            self.inbound_activity.pop_back();
        }
    }

    pub(super) fn reserve_inbound(
        &mut self,
        initiator_hint: String,
        helper_node_name: String,
        fingerprint: String,
        shutdown: CancellationToken,
    ) -> std::result::Result<u64, Failure> {
        if self.inbound.is_some() {
            return Err(Failure::new(FailureCode::RemoteSessionConflict));
        }
        let slot_id = next_slot_id();
        self.inbound = Some(InboundAssist {
            slot_id,
            peer_id: String::new(),
            initiator_name: initiator_hint,
            helper_node_name,
            state: PeerState::Connecting,
            remote_addr: None,
            fingerprint,
            credential: None,
            negotiated_capabilities: Vec::new(),
            local_paused: false,
            pause_revision: 0,
            allow_reconnect: false,
            conn_gen: 0,
            channel: None,
            shutdown,
            active_ops: 0,
            offline_deadline: None,
            last_activity: Instant::now(),
            created_at: iso_now(),
            connected_at: None,
            last_activity_iso: None,
            end_reason: None,
            cleanup_pending: false,
        });
        Ok(slot_id)
    }

    pub(super) fn commit_inbound_pair(
        &mut self,
        slot_id: u64,
        peer_id: String,
        initiator_name: String,
        selected_addr: SocketAddr,
        credential: String,
        negotiated_capabilities: Vec<String>,
    ) -> std::result::Result<(), Failure> {
        let Some(inbound) = self.inbound.as_mut().filter(|i| i.slot_id == slot_id) else {
            return Err(Failure::new(FailureCode::PeerClosed));
        };
        if matches!(inbound.state, PeerState::Closing | PeerState::Ended) {
            return Err(Failure::new(FailureCode::PeerClosed));
        }
        inbound.peer_id = peer_id.clone();
        inbound.initiator_name = initiator_name.clone();
        inbound.remote_addr = Some(selected_addr);
        inbound.credential = Some(credential);
        inbound.negotiated_capabilities = negotiated_capabilities;
        inbound.allow_reconnect = true;
        self.record_activity(
            "session",
            &peer_id,
            "paired",
            format!("paired with {initiator_name} ({selected_addr})"),
        );
        Ok(())
    }

    pub(super) fn commit_inbound_connect(
        &mut self,
        slot_id: u64,
        peer_id: &str,
        conn_gen: u64,
    ) -> std::result::Result<(), Failure> {
        let Some(inbound) = self.inbound.as_mut().filter(|i| i.slot_id == slot_id) else {
            return Err(Failure::new(FailureCode::PeerClosed));
        };
        if !inbound.allow_reconnect || inbound.peer_id != peer_id {
            return Err(Failure::new(FailureCode::PeerClosed));
        }
        inbound.conn_gen = conn_gen;
        inbound.offline_deadline = None;
        inbound.state = if inbound.local_paused {
            PeerState::Paused
        } else {
            PeerState::Connected
        };
        if inbound.connected_at.is_none() {
            inbound.connected_at = Some(iso_now());
            // Start idle clock on first connect (not on reconnects).
            inbound.last_activity = Instant::now();
        }
        Ok(())
    }

    /// Releases the inbound reservation on Join failure, strictly matching `slot_id`.
    pub(super) fn release_inbound_if_slot(&mut self, slot_id: u64) {
        if self
            .inbound
            .as_ref()
            .is_some_and(|i| i.slot_id == slot_id && i.connected_at.is_none())
        {
            self.inbound = None;
        }
    }

    pub(super) fn clear_routes_for_peer(&mut self, peer_id: &str) {
        self.routes.clear_peer(peer_id);
    }

    pub(super) fn replace_routes_for_peer(&mut self, peer_id: &str, apps: &[App]) {
        self.routes.replace_peer(peer_id, apps);
    }

    pub(super) fn merge_routes_for_peer(&mut self, peer_id: &str, apps: &[App]) {
        self.routes.merge_peer(peer_id, apps);
    }
}

pub(super) struct PeerManager {
    pub(self) tls: tls::PeerTlsIdentity,
    pub(super) store: Mutex<PeerStateStore>,
    pub(super) timings: PeerTimings,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PeerTimings {
    pub(super) invite_ttl: Duration,
    pub(super) handshake_timeout: Duration,
    pub(super) reconnect_window: Duration,
    pub(super) idle_timeout: Duration,
}

impl Default for PeerTimings {
    fn default() -> Self {
        Self {
            invite_ttl: INVITE_TTL,
            handshake_timeout: HANDSHAKE_TIMEOUT,
            reconnect_window: RECONNECT_WINDOW,
            idle_timeout: IDLE_TIMEOUT,
        }
    }
}

impl PeerManager {
    pub(super) fn new() -> Result<Self> {
        Ok(Self {
            tls: tls::PeerTlsIdentity::generate()?,
            store: Mutex::new(PeerStateStore::default()),
            timings: PeerTimings::default(),
        })
    }

    #[cfg(test)]
    pub(super) fn with_timings(timings: PeerTimings) -> Result<Self> {
        Ok(Self {
            tls: tls::PeerTlsIdentity::generate()?,
            store: Mutex::new(PeerStateStore::default()),
            timings,
        })
    }

    pub(super) fn create_invite(
        &self,
        backend: &BackendHandle,
        name: String,
        ttl_ms: Option<u64>,
    ) -> std::result::Result<CreateRemoteInviteResponse, Failure> {
        let ttl = match ttl_ms {
            Some(0) => {
                return Err(Failure::with_message(
                    FailureCode::InvalidArguments,
                    "invite ttl must be greater than 0",
                ));
            }
            Some(ms) => Duration::from_millis(ms).min(self.timings.invite_ttl),
            None => self.timings.invite_ttl,
        };
        let initiator_name = if name.trim().is_empty() {
            backend.0.shell.node_name().to_string()
        } else {
            name.trim().to_string()
        };
        let status = backend.status();
        let port = status.bridge_port;
        let mut addresses: Vec<String> = status
            .bridge_addresses
            .into_iter()
            .filter_map(|net| {
                let ip: IpAddr = net.address.parse().ok()?;
                is_allowed_peer_ip(ip).then(|| format!("{ip}:{port}"))
            })
            .take(MAX_INVITE_ADDRESSES)
            .collect();
        addresses.sort();
        addresses.dedup();
        if addresses.is_empty() {
            return Err(Failure::with_message(
                FailureCode::CommandFailed,
                "no private LAN address available to advertise for remote assistance",
            ));
        }

        let peer_id = generate_peer_id().map_err(|e| Failure::caused_by(FailureCode::InternalError, e.as_ref()))?;
        let secret = generate_secret_256().map_err(|e| Failure::caused_by(FailureCode::InternalError, e.as_ref()))?;
        let secret_hash = hash_secret(&secret);
        let fp = self.tls.fingerprint().to_string();

        let invite = encode_invite(&InvitePayload {
            v: 1,
            addrs: addresses.clone(),
            fp: fp.clone(),
            secret,
            hint: Some(initiator_name.clone()),
        })
        .map_err(|e| Failure::caused_by(FailureCode::InternalError, e.as_ref()))?;

        let now_mono = Instant::now();
        let created_at = iso_now();
        let expires_at = (Utc::now() + chrono::Duration::from_std(ttl).unwrap_or_default()).to_rfc3339();
        let requested_capabilities = default_capabilities();

        let peer = OutboundPeer {
            peer_id: peer_id.clone(),
            initiator_name,
            helper_name: None,
            state: PeerState::Pending,
            invite_secret_hash: Some(secret_hash),
            credential_hash: None,
            requested_capabilities,
            negotiated_capabilities: Vec::new(),
            allow_reconnect: false,
            conn_gen: 0,
            pause_revision: 0,
            channel: None,
            remote_address: None,
            pending_rpcs: HashMap::new(),
            waiters: Vec::new(),
            active_ops: 0,
            invite_deadline: now_mono + ttl,
            handshake_deadline: None,
            offline_deadline: None,
            last_activity: now_mono,
            last_heartbeat: now_mono,
            created_at,
            expires_at: expires_at.clone(),
            connected_at: None,
            last_activity_iso: None,
            end_reason: None,
        };
        self.store.lock().unwrap().outbound.insert(peer_id.clone(), peer);

        Ok(CreateRemoteInviteResponse {
            peer_id,
            invite,
            expires_at,
            addresses,
            fingerprint: fp,
        })
    }

    pub(super) fn list_nodes(&self, backend: &BackendHandle) -> Vec<NodeInfo> {
        let mut nodes = vec![NodeInfo {
            node_id: LOCAL_NODE_ID.into(),
            name: backend.0.shell.node_name().to_string(),
            local: true,
            role: "local".into(),
            state: PeerState::Connected as i32,
            capabilities: default_capabilities(),
            connected_at: None,
            last_activity_at: None,
        }];
        let store = self.store.lock().unwrap();
        let mut remotes: Vec<NodeInfo> = store
            .outbound
            .values()
            .filter(|peer| {
                matches!(
                    peer.state,
                    PeerState::Connected | PeerState::Paused | PeerState::Offline
                )
            })
            .map(OutboundPeer::to_node_info)
            .collect();
        remotes.sort_by(|a, b| a.node_id.cmp(&b.node_id));
        nodes.extend(remotes);
        nodes
    }

    pub(super) fn list_peers(&self) -> ListPeersResponse {
        let store = self.store.lock().unwrap();
        let mut outbound: Vec<_> = store.outbound.values().map(OutboundPeer::to_info).collect();
        outbound.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.peer_id.cmp(&b.peer_id)));
        ListPeersResponse {
            outbound,
            inbound: store.inbound.as_ref().map(InboundAssist::to_info),
            recent_ended: store.recent_ended.iter().cloned().collect(),
        }
    }

    pub(super) fn inbound_activity(&self, limit: u32) -> Vec<RemoteActivityEntry> {
        let store = self.store.lock().unwrap();
        let cap = if limit == 0 {
            50usize
        } else {
            (limit as usize).min(MAX_ACTIVITY_ENTRIES)
        };
        store.inbound_activity.iter().take(cap).cloned().collect()
    }

    /// Registers a waiter for an outbound peer to reach `Connected` (or fail immediately if ended).
    pub(super) async fn wait_for_peer(
        &self,
        peer_id: String,
        timeout_ms: Option<u64>,
    ) -> std::result::Result<PeerSessionInfo, Failure> {
        let rx = {
            let mut store = self.store.lock().unwrap();
            if let Some(peer) = store.outbound.get_mut(&peer_id) {
                let now = Instant::now();
                if peer.state == PeerState::Pending && now >= peer.invite_deadline {
                    return Err(Failure::new(FailureCode::InviteExpired));
                }
                if peer.state == PeerState::Connected || peer.state == PeerState::Paused {
                    return Ok(peer.to_info());
                }
                if peer.state == PeerState::Closing || peer.state == PeerState::Ended {
                    return Err(Failure::new(FailureCode::PeerClosed));
                }
                let (tx, rx) = oneshot::channel();
                peer.waiters.push(tx);
                rx
            } else if let Some(ended) = store.recent_ended.iter().find(|p| p.peer_id == peer_id) {
                return Err(Failure::with_message(
                    FailureCode::PeerClosed,
                    format!(
                        "peer session ended ({})",
                        ended.end_reason.as_deref().unwrap_or("closed")
                    ),
                ));
            } else {
                return Err(Failure::with_message(
                    FailureCode::NodeNotFound,
                    format!("unknown peer {peer_id}"),
                ));
            }
        };

        let result = if let Some(ms) = timeout_ms {
            if ms == 0 {
                return Err(Failure::with_message(
                    FailureCode::InvalidArguments,
                    "wait timeout must be greater than 0",
                ));
            }
            match tokio::time::timeout(Duration::from_millis(ms), rx).await {
                Ok(Ok(res)) => res,
                Ok(Err(_)) => Err(Failure::new(FailureCode::PeerClosed)),
                Err(_) => Err(Failure::with_message(
                    FailureCode::PeerOffline,
                    "timed out waiting for remote peer to connect",
                )),
            }
        } else {
            rx.await.unwrap_or_else(|_| Err(Failure::new(FailureCode::PeerClosed)))
        };
        result
    }

    /// Two-step Closing for an outbound peer (A side):
    /// Step 1 (under lock): revoke invite/credential hashes, disable reconnect, cancel RPCs/waiters.
    /// Step 2 (async): best-effort Goodbye (1s) -> close TCP -> record Ended.
    pub(super) async fn close_outbound_peer(
        &self,
        peer_id: &str,
        reason: &str,
    ) -> std::result::Result<PeerSessionInfo, Failure> {
        let (info, channel, pending, waiters) = {
            let mut store = self.store.lock().unwrap();
            let Some(peer) = store.outbound.get_mut(peer_id) else {
                return Err(Failure::with_message(
                    FailureCode::NodeNotFound,
                    format!("unknown peer {peer_id}"),
                ));
            };
            // Step 1: synchronously revoke credentials & disallow reconnect before any I/O.
            peer.state = PeerState::Closing;
            peer.invite_secret_hash = None;
            peer.credential_hash = None;
            peer.allow_reconnect = false;
            peer.conn_gen = next_conn_gen();
            peer.end_reason = Some(reason.to_string());
            let channel = peer.channel.take();
            let pending: Vec<_> = peer.pending_rpcs.drain().map(|(_, req)| req).collect();
            let waiters: Vec<_> = peer.waiters.drain(..).collect();
            let mut info = peer.to_info();
            info.state = PeerState::Ended as i32;
            store.outbound.remove(peer_id);
            store.clear_routes_for_peer(peer_id);
            store.record_ended(info.clone());
            (info, channel, pending, waiters)
        };

        // Fail pending RPCs / executions with ExecutionDisconnected / PeerOffline.
        for req in pending {
            req.fail_disconnected();
        }
        for waiter in waiters {
            let _ = waiter.send(Err(Failure::with_message(
                FailureCode::PeerClosed,
                format!("peer session ended ({reason})"),
            )));
        }

        // Step 2: best-effort Goodbye with bounded timeout, then cancel TCP loop.
        if let Some(ch) = channel {
            ch.try_send_goodbye(reason);
            tokio::time::sleep(Duration::from_millis(25).min(GOODBYE_WRITE_TIMEOUT)).await;
            ch.cancel.cancel();
        }

        Ok(info)
    }

    /// Two-step Closing for the inbound assistance session (B side).
    /// Step 1 (under lock): revoke credential, disable reconnect, flip state to Closing.
    /// Step 2 (async): best-effort Goodbye -> cancel TCP -> terminate remote Shell Job Objects.
    /// If Job cleanup fails, remains in `Closing` for sweep retry (credentials already revoked).
    pub(super) async fn close_inbound_assist(
        &self,
        backend: &BackendHandle,
        reason: &str,
    ) -> std::result::Result<PeerSessionInfo, Failure> {
        self.close_inbound_assist_slot(backend, None, reason).await
    }

    pub(super) async fn close_inbound_assist_slot(
        &self,
        backend: &BackendHandle,
        expected_slot: Option<u64>,
        reason: &str,
    ) -> std::result::Result<PeerSessionInfo, Failure> {
        let (slot_id, peer_id, channel, shutdown) = {
            let mut store = self.store.lock().unwrap();
            let Some(inbound) = store.inbound.as_mut() else {
                return Err(Failure::with_message(
                    FailureCode::PeerClosed,
                    "no active inbound remote assistance session",
                ));
            };
            if let Some(expected) = expected_slot {
                if inbound.slot_id != expected {
                    return Err(Failure::new(FailureCode::PeerClosed));
                }
            }
            // Step 1: synchronously revoke credential & block any reconnect or dispatch.
            inbound.state = PeerState::Closing;
            inbound.credential = None;
            inbound.allow_reconnect = false;
            inbound.local_paused = true;
            inbound.pause_revision += 1;
            inbound.conn_gen = next_conn_gen();
            inbound.end_reason = Some(reason.to_string());
            inbound.cleanup_pending = true;
            let slot_id = inbound.slot_id;
            let channel = inbound.channel.take();
            let shutdown = inbound.shutdown.clone();
            let peer_id = inbound.peer_id.clone();
            store.record_activity("session", &peer_id, "closing", format!("ended: {reason}"));
            (slot_id, peer_id, channel, shutdown)
        };

        // Step 2: best-effort Goodbye, stop maintainer loop, terminate remote-owned Shell Job Objects.
        if let Some(ch) = channel {
            ch.try_send_goodbye(reason);
            tokio::time::sleep(Duration::from_millis(25).min(GOODBYE_WRITE_TIMEOUT)).await;
            ch.cancel.cancel();
        }
        shutdown.cancel();

        let cleanup_ok = backend.0.shell.terminate_owner(&peer_id).is_ok();
        let mut store = self.store.lock().unwrap();
        if cleanup_ok && store.inbound.as_ref().is_some_and(|i| i.slot_id == slot_id) {
            let mut inbound = store.inbound.take().unwrap();
            inbound.state = PeerState::Ended;
            inbound.cleanup_pending = false;
            let info = inbound.to_info();
            store.record_ended(info.clone());
            return Ok(info);
        }
        if let Some(inbound) = store.inbound.as_ref().filter(|i| i.slot_id == slot_id) {
            return Ok(inbound.to_info());
        }
        Ok(PeerSessionInfo {
            peer_id,
            role: "helper".into(),
            state: PeerState::Ended as i32,
            end_reason: Some(reason.to_string()),
            ..Default::default()
        })
    }

    /// Periodic sweep called by `Backend::run` every 2s (and directly in unit tests).
    /// Enforces all four monotonic clocks under lock and retries any pending inbound cleanup.
    pub(super) async fn sweep(&self, backend: &BackendHandle) {
        let now = Instant::now();
        let mut outbound_to_close: Vec<(String, &'static str)> = Vec::new();
        let mut outbound_to_offline: Vec<(String, u64)> = Vec::new();
        let mut inbound_to_close: Option<(u64, &'static str)> = None;
        let mut retry_inbound_cleanup: Option<(u64, String)> = None;

        {
            let store = self.store.lock().unwrap();
            for (peer_id, peer) in &store.outbound {
                match peer.state {
                    PeerState::Pending => {
                        if now >= peer.invite_deadline {
                            outbound_to_close.push((peer_id.clone(), "invite_expired"));
                        }
                    }
                    PeerState::Connecting => {
                        if peer.handshake_deadline.is_some_and(|d| now >= d) {
                            outbound_to_close.push((peer_id.clone(), "handshake_timeout"));
                        }
                    }
                    PeerState::Connected | PeerState::Paused => {
                        if now.duration_since(peer.last_heartbeat) >= HEARTBEAT_IDLE_TIMEOUT {
                            outbound_to_offline.push((peer_id.clone(), peer.conn_gen));
                        } else if peer.active_ops == 0
                            && now.duration_since(peer.last_activity) >= self.timings.idle_timeout
                        {
                            outbound_to_close.push((peer_id.clone(), "idle_timeout"));
                        }
                    }
                    PeerState::Offline => {
                        if peer.offline_deadline.is_some_and(|d| now >= d) {
                            outbound_to_close.push((peer_id.clone(), "reconnect_timeout"));
                        }
                    }
                    PeerState::Closing | PeerState::Ended => {}
                }
            }

            if let Some(inbound) = store.inbound.as_ref() {
                match inbound.state {
                    PeerState::Closing if inbound.cleanup_pending => {
                        retry_inbound_cleanup = Some((inbound.slot_id, inbound.peer_id.clone()));
                    }
                    PeerState::Offline => {
                        if inbound.offline_deadline.is_some_and(|d| now >= d) {
                            inbound_to_close = Some((inbound.slot_id, "reconnect_timeout"));
                        }
                    }
                    PeerState::Connected | PeerState::Paused => {
                        if inbound.active_ops == 0
                            && now.duration_since(inbound.last_activity) >= self.timings.idle_timeout
                        {
                            inbound_to_close = Some((inbound.slot_id, "idle_timeout"));
                        }
                    }
                    _ => {}
                }
            }
        }

        for (peer_id, conn_gen) in outbound_to_offline {
            self.mark_outbound_offline(&peer_id, conn_gen);
        }
        for (peer_id, reason) in outbound_to_close {
            let _ = self.close_outbound_peer(&peer_id, reason).await;
        }
        if let Some((slot_id, reason)) = inbound_to_close {
            let _ = self.close_inbound_assist_slot(backend, Some(slot_id), reason).await;
        }
        if let Some((slot_id, peer_id)) = retry_inbound_cleanup {
            if backend.0.shell.terminate_owner(&peer_id).is_ok() {
                let mut store = self.store.lock().unwrap();
                if store
                    .inbound
                    .as_ref()
                    .is_some_and(|i| i.slot_id == slot_id && i.state == PeerState::Closing)
                {
                    let mut inbound = store.inbound.take().unwrap();
                    inbound.state = PeerState::Ended;
                    inbound.cleanup_pending = false;
                    let info = inbound.to_info();
                    store.record_ended(info);
                }
            }
        }
    }

    pub(super) fn mark_outbound_offline(&self, peer_id: &str, expected_gen: u64) {
        let (channel, pending) = {
            let mut store = self.store.lock().unwrap();
            let Some(peer) = store.outbound.get_mut(peer_id) else {
                return;
            };
            // Connection generation filter: an old dying connection must never clobber a newer one.
            if peer.conn_gen != expected_gen || !matches!(peer.state, PeerState::Connected | PeerState::Paused) {
                return;
            }
            peer.state = PeerState::Offline;
            // Start 2m offline deadline ONLY when entering Offline (never extended by retries).
            peer.offline_deadline = Some(Instant::now() + self.timings.reconnect_window);
            peer.active_ops = 0;
            let channel = peer.channel.take();
            let pending: Vec<_> = peer.pending_rpcs.drain().map(|(_, req)| req).collect();
            store.clear_routes_for_peer(peer_id);
            (channel, pending)
        };
        if let Some(ch) = channel {
            ch.cancel.cancel();
        }
        for req in pending {
            req.fail_disconnected();
        }
    }

    pub(super) async fn shutdown_all(&self, backend: &BackendHandle) {
        let outbound_ids: Vec<String> = self.store.lock().unwrap().outbound.keys().cloned().collect();
        for id in outbound_ids {
            let _ = self.close_outbound_peer(&id, "backend_stopping").await;
        }
        if self.store.lock().unwrap().inbound.is_some() {
            let _ = self.close_inbound_assist(backend, "backend_stopping").await;
        }
    }

    pub(super) fn active_remote_executions(&self) -> usize {
        let store = self.store.lock().unwrap();
        let outbound_execs: usize = store
            .outbound
            .values()
            .map(|p| {
                p.pending_rpcs
                    .values()
                    .filter(|r| matches!(r, PendingPeerRequest::Execution { .. }))
                    .count()
            })
            .sum();
        outbound_execs
    }

    pub(super) fn connected_peer_ids(&self) -> Vec<String> {
        let store = self.store.lock().unwrap();
        store
            .outbound
            .values()
            .filter(|p| p.state == PeerState::Connected)
            .map(|p| p.peer_id.clone())
            .collect()
    }

    pub(super) fn peer_route_for_instance(&self, instance_id: &str) -> Option<String> {
        let store = self.store.lock().unwrap();
        let peer_id = store.routes.peer_for(instance_id)?;
        let peer = store.outbound.get(peer_id)?;
        (peer.state == PeerState::Connected).then(|| peer_id.to_string())
    }
}

/// Runs the prioritized outbound writer for any Peer TLS stream (initiator or helper).
/// Heartbeats and PeerGoodbye frames are always drained ahead of normal RPC/output traffic.
pub(super) async fn run_priority_writer<S>(
    mut sink: futures_util::stream::SplitSink<flint_contracts::protocol::framing::Wire<S>, Envelope>,
    mut heartbeat_rx: mpsc::Receiver<Envelope>,
    mut rpc_rx: mpsc::Receiver<Envelope>,
    cancel: CancellationToken,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                // Drain any pending Goodbye frame before exiting the writer task.
                while let Ok(msg) = heartbeat_rx.try_recv() {
                    let is_goodbye = matches!(msg.payload, Some(Payload::PeerGoodbye(_)));
                    let _ = tokio::time::timeout(GOODBYE_WRITE_TIMEOUT, sink.send(msg)).await;
                    if is_goodbye {
                        break;
                    }
                }
                break;
            }
            Some(hb) = heartbeat_rx.recv() => {
                let is_goodbye = matches!(hb.payload, Some(Payload::PeerGoodbye(_)));
                if sink.send(hb).await.is_err() || is_goodbye {
                    break;
                }
            }
            Some(msg) = rpc_rx.recv() => {
                if sink.send(msg).await.is_err() {
                    break;
                }
            }
            else => break,
        }
    }
}

#[cfg(test)]
mod tests;
