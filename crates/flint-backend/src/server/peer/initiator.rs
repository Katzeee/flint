//! Initiator-side (A) TLS 1.3 Peer handler on port 6321 and A -> B multiplexed RPC forwarding.

use super::*;
use crate::store::now as iso_now;
use flint_contracts::{
    protocol::{
        App, ExecuteResponse, ExecutionStatus, Failure, FailureCode, GetAppInfoResponse, HostExecuteResponse,
        PeerAttachRequest, PeerConnectRequest, PeerConnected, PeerExecuteRequest, PeerFocusAppRequest,
        PeerGetAppInfoRequest, PeerHeartbeatAck, PeerListAppsRequest, PeerPairRequest, PeerPairResponse,
        PeerPreflightRequest, PeerPreflightResponse, PeerState,
    },
    remote::{
        PEER_LIST_APPS_TIMEOUT, PEER_PREAUTH_MAX_FRAME_BYTES, PEER_PREAUTH_TIMEOUT, PEER_PROTOCOL_VERSION,
        constant_time_eq, generate_secret_256, hash_secret, intersect_capabilities,
    },
};
use futures_util::StreamExt;
use tokio::net::TcpStream;
use tokio_rustls::server::TlsStream;

type PeerWire = flint_contracts::protocol::framing::Wire<TlsStream<TcpStream>>;

async fn send_failure(wire: &mut PeerWire, request_id: String, failure: Failure) -> Result<()> {
    wire.send(envelope(request_id, Payload::Failure(failure))).await?;
    Ok(())
}

/// Handles an incoming TLS 1.3 Peer connection on port 6321.
pub(crate) async fn handle_tls_connection(backend: BackendHandle, socket: TcpStream) -> Result<()> {
    let remote_addr = socket.peer_addr().ok().map(|a| a.to_string());
    let tls_stream = tokio::time::timeout(PEER_PREAUTH_TIMEOUT, backend.0.peers.tls.acceptor().accept(socket))
        .await
        .context("peer TLS handshake timed out")?
        .context("peer TLS handshake failed")?;

    let (mut wire, first) = first_message_limited(tls_stream, PEER_PREAUTH_TIMEOUT, PEER_PREAUTH_MAX_FRAME_BYTES)
        .await
        .context("peer pre-auth message failed")?;

    let request_id = first.request_id;
    match first.payload.unwrap() {
        Payload::PeerPreflightRequest(req) => handle_preflight(&backend, &mut wire, request_id, req).await,
        Payload::PeerPairRequest(req) => handle_pair(&backend, &mut wire, request_id, req).await,
        Payload::PeerConnectRequest(req) => handle_connect(backend, wire, request_id, req, remote_addr).await,
        _ => {
            send_failure(
                &mut wire,
                request_id,
                Failure::with_message(FailureCode::UnknownRequest, "expected a Peer handshake message"),
            )
            .await
        }
    }
}

async fn handle_preflight(
    backend: &BackendHandle,
    wire: &mut PeerWire,
    request_id: String,
    req: PeerPreflightRequest,
) -> Result<()> {
    let presented_hash = hash_secret(&req.invite_secret);
    let response = {
        let store = backend.0.peers.store.lock().unwrap();
        let now = Instant::now();
        let matched = store.outbound.values().find(|peer| {
            peer.invite_secret_hash
                .as_ref()
                .is_some_and(|expected| constant_time_eq(expected, &presented_hash))
        });
        match matched {
            None => Err(Failure::new(FailureCode::InviteInvalid)),
            Some(peer) if peer.state != PeerState::Pending => Err(Failure::new(FailureCode::InviteInvalid)),
            Some(peer) if now >= peer.invite_deadline => Err(Failure::new(FailureCode::InviteExpired)),
            Some(_) if req.peer_protocol_version != PEER_PROTOCOL_VERSION => Err(Failure::with_message(
                FailureCode::IncompatiblePeer,
                format!(
                    "peer protocol version {} is incompatible with initiator version {}",
                    req.peer_protocol_version, PEER_PROTOCOL_VERSION
                ),
            )),
            Some(peer) => {
                let intersection = intersect_capabilities(&peer.requested_capabilities, &req.supported_capabilities);
                if intersection.is_empty() {
                    Err(Failure::with_message(
                        FailureCode::IncompatiblePeer,
                        "no mutually supported capabilities",
                    ))
                } else {
                    Ok(PeerPreflightResponse {
                        peer_id: peer.peer_id.clone(),
                        initiator_name: peer.initiator_name.clone(),
                        initiator_flint_version: env!("CARGO_PKG_VERSION").to_string(),
                        expires_at: peer.expires_at.clone(),
                        requested_capabilities: intersection,
                        peer_protocol_version: PEER_PROTOCOL_VERSION,
                    })
                }
            }
        }
    };

    match response {
        Ok(resp) => {
            wire.send(envelope(request_id, Payload::PeerPreflightResponse(resp)))
                .await?;
            Ok(())
        }
        Err(failure) => send_failure(wire, request_id, failure).await,
    }
}

async fn handle_pair(
    backend: &BackendHandle,
    wire: &mut PeerWire,
    request_id: String,
    req: PeerPairRequest,
) -> Result<()> {
    let presented_hash = hash_secret(&req.invite_secret);
    let response = {
        let mut store = backend.0.peers.store.lock().unwrap();
        let now = Instant::now();
        match store.outbound.get_mut(&req.peer_id) {
            None => Err(Failure::new(FailureCode::InviteInvalid)),
            Some(peer) => {
                let secret_ok = peer
                    .invite_secret_hash
                    .as_ref()
                    .is_some_and(|expected| constant_time_eq(expected, &presented_hash));
                if !secret_ok || peer.state != PeerState::Pending {
                    Err(Failure::new(FailureCode::InviteInvalid))
                } else if now >= peer.invite_deadline {
                    Err(Failure::new(FailureCode::InviteExpired))
                } else if req.peer_protocol_version != PEER_PROTOCOL_VERSION {
                    Err(Failure::with_message(
                        FailureCode::IncompatiblePeer,
                        format!(
                            "peer protocol version {} is incompatible with initiator version {}",
                            req.peer_protocol_version, PEER_PROTOCOL_VERSION
                        ),
                    ))
                } else {
                    let negotiated = intersect_capabilities(&peer.requested_capabilities, &req.accepted_capabilities);
                    let mut accepted_sorted = req.accepted_capabilities.clone();
                    accepted_sorted.sort();
                    accepted_sorted.dedup();
                    if negotiated.is_empty() || negotiated != accepted_sorted {
                        Err(Failure::with_message(
                            FailureCode::IncompatiblePeer,
                            "accepted capabilities changed or are unsupported; re-confirm invite",
                        ))
                    } else {
                        match generate_secret_256() {
                            Ok(credential) => {
                                // Atomically consume the one-time invite secret; even if sending the reply
                                // fails, the invite is never restored and the orphaned credential expires in 30s.
                                peer.invite_secret_hash = None;
                                peer.credential_hash = Some(hash_secret(&credential));
                                peer.state = PeerState::Connecting;
                                peer.allow_reconnect = true;
                                peer.negotiated_capabilities = negotiated.clone();
                                peer.helper_name = (!req.helper_node_name.trim().is_empty())
                                    .then(|| req.helper_node_name.trim().to_string());
                                peer.handshake_deadline = Some(now + backend.0.peers.timings.handshake_timeout);
                                Ok(PeerPairResponse {
                                    peer_id: peer.peer_id.clone(),
                                    peer_credential: credential,
                                    negotiated_capabilities: negotiated,
                                })
                            }
                            Err(error) => Err(Failure::caused_by(FailureCode::InternalError, error.as_ref())),
                        }
                    }
                }
            }
        }
    };

    match response {
        Ok(resp) => {
            wire.send(envelope(request_id, Payload::PeerPairResponse(resp))).await?;
            Ok(())
        }
        Err(failure) => send_failure(wire, request_id, failure).await,
    }
}

async fn handle_connect(
    backend: BackendHandle,
    mut wire: PeerWire,
    request_id: String,
    req: PeerConnectRequest,
    remote_addr: Option<String>,
) -> Result<()> {
    let presented_hash = hash_secret(&req.peer_credential);
    let peer_id = req.peer_id.clone();

    // Validate under lock BEFORE upgrading frame limits or sending PeerConnected.
    let admission = {
        let mut store = backend.0.peers.store.lock().unwrap();
        let now = Instant::now();
        match store.outbound.get_mut(&peer_id) {
            None => Err(Failure::new(FailureCode::PeerClosed)),
            Some(peer) => {
                let cred_ok = peer
                    .credential_hash
                    .as_ref()
                    .is_some_and(|expected| constant_time_eq(expected, &presented_hash));
                if !peer.allow_reconnect || matches!(peer.state, PeerState::Closing | PeerState::Ended) {
                    Err(Failure::new(FailureCode::PeerClosed))
                } else if !cred_ok {
                    Err(Failure::new(FailureCode::PeerCredentialInvalid))
                } else if (peer.state == PeerState::Connecting && peer.handshake_deadline.is_some_and(|d| now >= d))
                    || (peer.state == PeerState::Offline && peer.offline_deadline.is_some_and(|d| now >= d))
                {
                    Err(Failure::new(FailureCode::PeerClosed))
                } else if !matches!(peer.state, PeerState::Connecting | PeerState::Offline) {
                    Err(Failure::with_message(
                        FailureCode::RemoteSessionConflict,
                        "peer already has an active control connection",
                    ))
                } else {
                    let conn_gen = next_conn_gen();
                    let prev_channel = peer.channel.take();
                    peer.conn_gen = conn_gen;
                    peer.handshake_deadline = None;
                    peer.offline_deadline = None;
                    peer.last_heartbeat = now;
                    if !req.helper_node_name.trim().is_empty() {
                        peer.helper_name = Some(req.helper_node_name.trim().to_string());
                    }
                    peer.remote_address = remote_addr;
                    // Reserve slot in Connecting until PeerConnected is sent cleanly.
                    Ok((conn_gen, prev_channel))
                }
            }
        }
    };

    let (conn_gen, prev_channel) = match admission {
        Ok(ok) => ok,
        Err(failure) => return send_failure(&mut wire, request_id, failure).await,
    };
    if let Some(prev) = prev_channel {
        prev.cancel.cancel();
    }

    // Upgrade frame limit only after cryptographic authentication succeeded.
    wire.codec_mut().set_max_frame_bytes(MAX_FRAME_BYTES);

    // Send PeerConnected BEFORE publishing the channel so business frames never race the welcome.
    let connected_msg = PeerConnected {
        heartbeat_interval_ms: flint_contracts::protocol::timing::HEARTBEAT_INTERVAL.as_millis() as u64,
        idle_timeout_ms: backend.0.peers.timings.idle_timeout.as_millis() as u64,
        reconnect_window_ms: backend.0.peers.timings.reconnect_window.as_millis() as u64,
    };
    if let Err(err) = wire
        .send(envelope(request_id, Payload::PeerConnected(connected_msg)))
        .await
    {
        backend.0.peers.mark_outbound_offline(&peer_id, conn_gen);
        return Err(err.into());
    }

    let (hb_tx, hb_rx) = mpsc::channel(8);
    let (rpc_tx, rpc_rx) = mpsc::channel(64);
    let cancel = CancellationToken::new();
    let channel = PeerChannel {
        heartbeat_tx: hb_tx,
        rpc_tx,
        cancel: cancel.clone(),
    };

    let waiters = {
        let mut store = backend.0.peers.store.lock().unwrap();
        let Some(peer) = store.outbound.get_mut(&peer_id) else {
            return Ok(());
        };
        if peer.conn_gen != conn_gen || !peer.allow_reconnect {
            return Ok(());
        }
        peer.channel = Some(channel.clone());
        peer.pause_revision = peer.pause_revision.max(req.pause_revision);
        peer.state = if req.paused {
            PeerState::Paused
        } else {
            PeerState::Connected
        };
        if peer.connected_at.is_none() {
            peer.connected_at = Some(iso_now());
        }
        peer.last_heartbeat = Instant::now();
        let info = peer.to_info();
        let waiters: Vec<_> = peer.waiters.drain(..).collect();
        (info, waiters)
    };
    for waiter in waiters.1 {
        let _ = waiter.send(Ok(waiters.0.clone()));
    }

    let (sink, mut stream) = wire.split();
    let writer = tokio::spawn(run_priority_writer(sink, hb_rx, rpc_rx, cancel.clone()));

    let mut explicit_goodbye = false;
    loop {
        let next = tokio::select! {
            _ = cancel.cancelled() => break,
            frame = stream.next() => frame,
        };
        let Some(Ok(message)) = next else {
            break;
        };
        match message.payload.unwrap() {
            Payload::PeerHeartbeat(hb) => {
                let (ack, pending_execs) = {
                    let mut store = backend.0.peers.store.lock().unwrap();
                    let PeerStateStore {
                        outbound,
                        instance_routes,
                        ..
                    } = &mut *store;
                    if let Some(peer) = outbound.get_mut(&peer_id) {
                        if peer.conn_gen == conn_gen {
                            peer.last_heartbeat = Instant::now();
                            let interrupted = apply_pause_state(peer, instance_routes, hb.paused, hb.pause_revision);
                            (true, interrupted)
                        } else {
                            (false, Vec::new())
                        }
                    } else {
                        (false, Vec::new())
                    }
                };
                for exec in pending_execs {
                    exec.fail_disconnected();
                }
                if ack {
                    channel.try_send_heartbeat(envelope(
                        message.request_id,
                        Payload::PeerHeartbeatAck(PeerHeartbeatAck {}),
                    ));
                }
            }
            Payload::PeerStateUpdate(update) => {
                let pending_execs = {
                    let mut store = backend.0.peers.store.lock().unwrap();
                    let PeerStateStore {
                        outbound,
                        instance_routes,
                        ..
                    } = &mut *store;
                    let Some(peer) = outbound.get_mut(&peer_id) else {
                        break;
                    };
                    if peer.conn_gen != conn_gen {
                        break;
                    }
                    apply_pause_state(peer, instance_routes, update.paused, update.pause_revision)
                };
                for exec in pending_execs {
                    exec.fail_disconnected();
                }
            }
            Payload::PeerGoodbye(bye) => {
                explicit_goodbye = true;
                let reason = if bye.reason.is_empty() {
                    "closed_by_helper"
                } else {
                    bye.reason.as_str()
                };
                let _ = backend.0.peers.close_outbound_peer(&peer_id, reason).await;
                break;
            }
            Payload::ExecutionOutputUpdate(update) => {
                let store = backend.0.peers.store.lock().unwrap();
                if let Some(peer) = store.outbound.get(&peer_id) {
                    if peer.conn_gen == conn_gen {
                        if let Some(PendingPeerRequest::Execution {
                            backend: ref b,
                            ref workflow,
                            ref execution,
                            ..
                        }) = peer.pending_rpcs.get(&message.request_id)
                        {
                            let _ = b.0.store.update(workflow, execution, |entry| {
                                entry.stdout += &update.stdout_delta;
                                entry.stderr += &update.stderr_delta;
                            });
                        }
                    }
                }
            }
            Payload::PeerExecuteResponse(resp) => {
                let completed = {
                    let mut store = backend.0.peers.store.lock().unwrap();
                    store.outbound.get_mut(&peer_id).and_then(|peer| {
                        if peer.conn_gen != conn_gen {
                            return None;
                        }
                        let req = peer.pending_rpcs.remove(&message.request_id)?;
                        finish_active_op(peer);
                        Some(req)
                    })
                };
                if let Some(PendingPeerRequest::Execution {
                    backend: b,
                    workflow,
                    execution,
                    result,
                }) = completed
                {
                    let sink = executions::ExecutionSink::Workflow {
                        backend: b,
                        workflow,
                        execution,
                        result,
                    };
                    sink.on_finish(HostExecuteResponse {
                        status: resp.status,
                        traceback: resp.traceback,
                        error: resp.error,
                    });
                }
            }
            Payload::Failure(failure) => {
                let completed = {
                    let mut store = backend.0.peers.store.lock().unwrap();
                    store.outbound.get_mut(&peer_id).and_then(|peer| {
                        if peer.conn_gen != conn_gen {
                            return None;
                        }
                        let req = peer.pending_rpcs.remove(&message.request_id)?;
                        if matches!(req, PendingPeerRequest::Execution { .. }) {
                            finish_active_op(peer);
                        }
                        Some(req)
                    })
                };
                if let Some(req) = completed {
                    match req {
                        PendingPeerRequest::Unary(tx) => {
                            let _ = tx.send(Err(failure));
                        }
                        PendingPeerRequest::Execution {
                            backend: b,
                            workflow,
                            execution,
                            result,
                        } => {
                            let sink = executions::ExecutionSink::Workflow {
                                backend: b,
                                workflow,
                                execution,
                                result,
                            };
                            sink.on_finish(HostExecuteResponse {
                                status: ExecutionStatus::Failed as i32,
                                traceback: None,
                                error: Some(failure),
                            });
                        }
                    }
                }
            }
            other => {
                let completed = {
                    let mut store = backend.0.peers.store.lock().unwrap();
                    store.outbound.get_mut(&peer_id).and_then(|peer| {
                        if peer.conn_gen != conn_gen {
                            return None;
                        }
                        peer.pending_rpcs.remove(&message.request_id)
                    })
                };
                if let Some(PendingPeerRequest::Unary(tx)) = completed {
                    let _ = tx.send(Ok(other));
                }
            }
        }
    }

    cancel.cancel();
    let _ = writer.await;
    if !explicit_goodbye {
        backend.0.peers.mark_outbound_offline(&peer_id, conn_gen);
    }
    Ok(())
}

fn apply_pause_state(
    peer: &mut OutboundPeer,
    instance_routes: &mut HashMap<String, String>,
    paused: bool,
    pause_revision: u64,
) -> Vec<PendingPeerRequest> {
    if pause_revision < peer.pause_revision {
        return Vec::new();
    }
    peer.pause_revision = pause_revision;
    if paused && peer.state == PeerState::Connected {
        peer.state = PeerState::Paused;
        let peer_id = peer.peer_id.clone();
        instance_routes.retain(|_, owner| owner != &peer_id);
        let exec_ids: Vec<String> = peer
            .pending_rpcs
            .iter()
            .filter(|(_, req)| matches!(req, PendingPeerRequest::Execution { .. }))
            .map(|(id, _)| id.clone())
            .collect();
        let mut interrupted = Vec::new();
        for id in exec_ids {
            if let Some(req) = peer.pending_rpcs.remove(&id) {
                finish_active_op(peer);
                interrupted.push(req);
            }
        }
        return interrupted;
    } else if !paused && peer.state == PeerState::Paused {
        peer.state = PeerState::Connected;
    }
    Vec::new()
}

fn finish_active_op(peer: &mut OutboundPeer) {
    peer.active_ops = peer.active_ops.saturating_sub(1);
    if peer.active_ops == 0 {
        peer.last_activity = Instant::now();
        peer.last_activity_iso = Some(iso_now());
    }
}

/// Dispatches a unary RPC from A to Connected peer B.
/// `counts_as_activity` MUST be false for polling RPCs (`list_apps`) so Desktop refresh
/// never prevents idle timeout reclamation.
async fn call_peer_unary(
    backend: &BackendHandle,
    peer_id: &str,
    required_capability: &str,
    payload: Payload,
    timeout: Duration,
    counts_as_activity: bool,
) -> std::result::Result<(Payload, String), Failure> {
    let request_id = Uuid::new_v4().simple().to_string();
    let (channel, helper_name, rx) = {
        let mut store = backend.0.peers.store.lock().unwrap();
        let Some(peer) = store.outbound.get_mut(peer_id) else {
            return Err(Failure::with_message(
                FailureCode::NodeNotFound,
                format!("unknown node {peer_id}"),
            ));
        };
        match peer.state {
            PeerState::Connected => {}
            PeerState::Paused => return Err(Failure::new(FailureCode::PeerPaused)),
            PeerState::Offline | PeerState::Pending | PeerState::Connecting => {
                return Err(Failure::new(FailureCode::PeerOffline));
            }
            PeerState::Closing | PeerState::Ended => return Err(Failure::new(FailureCode::PeerClosed)),
        }
        if !peer.negotiated_capabilities.iter().any(|c| c == required_capability) {
            return Err(Failure::with_message(
                FailureCode::PeerCapabilityDenied,
                format!("remote peer did not authorize capability {required_capability:?}"),
            ));
        }
        let Some(channel) = peer.channel.clone() else {
            return Err(Failure::new(FailureCode::PeerOffline));
        };
        let (tx, rx) = oneshot::channel();
        peer.pending_rpcs
            .insert(request_id.clone(), PendingPeerRequest::Unary(tx));
        if counts_as_activity {
            peer.active_ops += 1;
        }
        (channel, peer.display_name(), rx)
    };

    if let Err(failure) = channel.send_rpc(envelope(request_id.clone(), payload)).await {
        let mut store = backend.0.peers.store.lock().unwrap();
        if let Some(peer) = store.outbound.get_mut(peer_id) {
            peer.pending_rpcs.remove(&request_id);
            if counts_as_activity {
                finish_active_op(peer);
            }
        }
        return Err(failure);
    }

    let response = match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(res)) => res,
        Ok(Err(_)) => Err(Failure::new(FailureCode::PeerOffline)),
        Err(_) => {
            let mut store = backend.0.peers.store.lock().unwrap();
            if let Some(peer) = store.outbound.get_mut(peer_id) {
                peer.pending_rpcs.remove(&request_id);
            }
            Err(Failure::with_message(
                FailureCode::PeerOffline,
                "remote peer request timed out",
            ))
        }
    };

    if counts_as_activity {
        let mut store = backend.0.peers.store.lock().unwrap();
        if let Some(peer) = store.outbound.get_mut(peer_id) {
            // Rejected requests (e.g. PeerPaused) must not refresh idle timer.
            if response.is_ok() {
                finish_active_op(peer);
            } else {
                peer.active_ops = peer.active_ops.saturating_sub(1);
            }
        }
    }

    response.map(|p| (p, helper_name))
}

pub(crate) async fn list_apps(
    backend: &BackendHandle,
    peer_id: &str,
    host: Option<String>,
) -> std::result::Result<Vec<App>, Failure> {
    let (payload, helper_name) = call_peer_unary(
        backend,
        peer_id,
        "apps",
        Payload::PeerListAppsRequest(PeerListAppsRequest { host }),
        PEER_LIST_APPS_TIMEOUT,
        false,
    )
    .await?;
    let Payload::PeerListAppsResponse(resp) = payload else {
        return Err(Failure::with_message(
            FailureCode::InternalError,
            "unexpected peer list_apps response",
        ));
    };
    let mut apps = resp.apps;
    for app in &mut apps {
        app.local = false;
        app.node_id = peer_id.to_string();
        app.node_name = helper_name.clone();
    }
    backend
        .0
        .peers
        .store
        .lock()
        .unwrap()
        .update_routes_for_peer(peer_id, &apps);
    Ok(apps)
}

pub(crate) async fn app_info(
    backend: &BackendHandle,
    peer_id: &str,
    pid: u32,
    preview: bool,
) -> std::result::Result<GetAppInfoResponse, Failure> {
    let cap = if preview { "preview" } else { "apps" };
    let (payload, helper_name) = call_peer_unary(
        backend,
        peer_id,
        cap,
        Payload::PeerGetAppInfoRequest(PeerGetAppInfoRequest { pid, preview }),
        backend.0.config.timeout,
        true,
    )
    .await?;
    let Payload::PeerGetAppInfoResponse(resp) = payload else {
        return Err(Failure::with_message(
            FailureCode::InternalError,
            "unexpected peer app_info response",
        ));
    };
    let mut info = resp
        .info
        .ok_or_else(|| Failure::with_message(FailureCode::InternalError, "missing app info from peer"))?;
    if let Some(app) = info.app.as_mut() {
        app.local = false;
        app.node_id = peer_id.to_string();
        app.node_name = helper_name;
    }
    Ok(info)
}

pub(crate) async fn focus_app(backend: &BackendHandle, peer_id: &str, pid: u32) -> std::result::Result<(), Failure> {
    let (payload, _) = call_peer_unary(
        backend,
        peer_id,
        "apps",
        Payload::PeerFocusAppRequest(PeerFocusAppRequest { pid }),
        backend.0.config.timeout,
        true,
    )
    .await?;
    match payload {
        Payload::PeerFocusAppResponse(_) => Ok(()),
        _ => Err(Failure::with_message(
            FailureCode::InternalError,
            "unexpected peer focus response",
        )),
    }
}

pub(crate) async fn attach(
    backend: &BackendHandle,
    peer_id: &str,
    pid: u32,
    host_kind: Option<String>,
    name: Option<String>,
) -> std::result::Result<App, Failure> {
    let (payload, helper_name) = call_peer_unary(
        backend,
        peer_id,
        "attach",
        Payload::PeerAttachRequest(PeerAttachRequest { pid, host_kind, name }),
        backend.0.config.timeout + Duration::from_secs(5),
        true,
    )
    .await?;
    let Payload::PeerAttachResponse(resp) = payload else {
        return Err(Failure::with_message(
            FailureCode::InternalError,
            "unexpected peer attach response",
        ));
    };
    let mut app = resp
        .app
        .ok_or_else(|| Failure::with_message(FailureCode::InternalError, "missing attached app from peer"))?;
    app.local = false;
    app.node_id = peer_id.to_string();
    app.node_name = helper_name;
    if app.registration.is_some() {
        backend
            .0
            .peers
            .store
            .lock()
            .unwrap()
            .instance_routes
            .insert(app.instance_id.clone(), peer_id.to_string());
    }
    Ok(app)
}

/// Submits an execution from A to remote peer B, streaming deltas into A's Workflow Store.
pub(crate) fn submit_execution(
    backend: &BackendHandle,
    peer_id: &str,
    req: ExecuteRequest,
) -> std::result::Result<(String, oneshot::Receiver<ExecuteResponse>), Failure> {
    let request_id = Uuid::new_v4().simple().to_string();
    let (channel, rx, execution_id) = {
        let mut store = backend.0.peers.store.lock().unwrap();
        let Some(peer) = store.outbound.get_mut(peer_id) else {
            return Err(Failure::with_message(
                FailureCode::NodeNotFound,
                format!("unknown node {peer_id}"),
            ));
        };
        match peer.state {
            PeerState::Connected => {}
            PeerState::Paused => return Err(Failure::new(FailureCode::PeerPaused)),
            PeerState::Offline | PeerState::Pending | PeerState::Connecting => {
                return Err(Failure::new(FailureCode::PeerOffline));
            }
            PeerState::Closing | PeerState::Ended => return Err(Failure::new(FailureCode::PeerClosed)),
        }
        if !peer.negotiated_capabilities.iter().any(|c| c == "exec") {
            return Err(Failure::with_message(
                FailureCode::PeerCapabilityDenied,
                "remote peer did not authorize capability \"exec\"",
            ));
        }
        let Some(channel) = peer.channel.clone() else {
            return Err(Failure::new(FailureCode::PeerOffline));
        };
        let execution_id = backend
            .0
            .store
            .append(&req.workflow_id, &req.instance_id, req.code.clone(), req.name)?;
        let (tx, rx) = oneshot::channel();
        peer.pending_rpcs.insert(
            request_id.clone(),
            PendingPeerRequest::Execution {
                backend: backend.clone(),
                workflow: req.workflow_id,
                execution: execution_id.clone(),
                result: tx,
            },
        );
        peer.active_ops += 1;
        (channel, rx, execution_id)
    };

    let wire_msg = envelope(
        request_id.clone(),
        Payload::PeerExecuteRequest(PeerExecuteRequest {
            instance_id: req.instance_id,
            code: req.code,
            filename: req.filename,
        }),
    );
    let backend_clone = backend.clone();
    let peer_id_owned = peer_id.to_string();
    tokio::spawn(async move {
        if channel.send_rpc(wire_msg).await.is_err() {
            let failed = {
                let mut store = backend_clone.0.peers.store.lock().unwrap();
                store.outbound.get_mut(&peer_id_owned).and_then(|peer| {
                    let req = peer.pending_rpcs.remove(&request_id)?;
                    peer.active_ops = peer.active_ops.saturating_sub(1);
                    Some(req)
                })
            };
            if let Some(req) = failed {
                req.fail_disconnected();
            }
        }
    });
    Ok((execution_id, rx))
}
