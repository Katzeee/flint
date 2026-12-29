//! Initiator-side (A) TLS 1.3 Peer handler on the Bridge port and A -> B multiplexed RPC forwarding.

use super::{commands::PeerCommand, *};
use crate::store::now as iso_now;
use flint_contracts::{
    protocol::{
        App, DetachResponse, DialStage, ExecutionStatus, Failure, FailureCode, GetAppInfoResponse, HostExecuteResponse,
        PeerAttachRequest, PeerConnectRequest, PeerConnected, PeerDetachRequest, PeerExecuteRequest,
        PeerFocusAppRequest, PeerGetAppInfoRequest, PeerHeartbeatAck, PeerListAppsRequest, PeerPairRequest,
        PeerPairResponse, PeerPreflightRequest, PeerPreflightResponse, PeerState, RemoteDiagnosticEvent, StateTopic,
    },
    remote::{
        PEER_PREAUTH_MAX_FRAME_BYTES, PEER_PREAUTH_TIMEOUT, PEER_PROTOCOL_VERSION, constant_time_eq,
        generate_secret_256, hash_secret, intersect_capabilities,
    },
};
use futures_util::StreamExt;
use rustls::AlertDescription;
use tokio::net::TcpStream;
use tokio_rustls::server::TlsStream;

type PeerWire = flint_contracts::protocol::framing::Wire<TlsStream<TcpStream>>;

async fn send_failure(wire: &mut PeerWire, request_id: String, failure: Failure) -> Result<()> {
    wire.send(envelope(request_id, Payload::Failure(failure))).await?;
    Ok(())
}

fn record_inbound_handshake_failure(
    backend: &BackendHandle,
    peer_id: Option<String>,
    remote_addr: Option<String>,
    stage: DialStage,
    elapsed_ms: u64,
    error_code: impl Into<String>,
    summary: impl Into<String>,
) {
    backend.0.peers.record_diagnostic(
        backend,
        RemoteDiagnosticEvent {
            timestamp: iso_now(),
            operation: "inbound_handshake".into(),
            peer_id,
            remote_address: remote_addr,
            stage: stage as i32,
            ok: false,
            elapsed_ms,
            error_code: Some(error_code.into()),
            summary: summary.into(),
            attempts: Vec::new(),
        },
    );
}

fn classify_inbound_tls_error(err: &io::Error) -> (DialStage, FailureCode, String) {
    if let Some(tls_err) = err.get_ref().and_then(|e| e.downcast_ref::<rustls::Error>()) {
        if matches!(
            tls_err,
            rustls::Error::AlertReceived(
                AlertDescription::BadCertificate | AlertDescription::UnknownCA | AlertDescription::CertificateUnknown
            )
        ) {
            return (
                DialStage::Identity,
                FailureCode::TlsIdentityMismatch,
                "remote peer rejected this machine's TLS fingerprint (stale or mismatched invite)".into(),
            );
        }
    }
    (
        DialStage::Tls,
        FailureCode::TlsHandshakeFailed,
        format!("inbound TLS handshake failed: {err}"),
    )
}

/// Handles an incoming TLS 1.3 Peer connection on the Bridge port.
pub(crate) async fn handle_tls_connection(backend: BackendHandle, socket: TcpStream) -> Result<()> {
    let started = Instant::now();
    let remote_addr = socket.peer_addr().ok().map(|a| a.to_string());
    let tls_stream = match tokio::time::timeout(PEER_PREAUTH_TIMEOUT, backend.0.peers.tls.acceptor().accept(socket))
        .await
    {
        Ok(Ok(stream)) => stream,
        Ok(Err(err)) => {
            let elapsed_ms = started.elapsed().as_millis() as u64;
            let (stage, code, summary) = classify_inbound_tls_error(&err);
            record_inbound_handshake_failure(&backend, None, remote_addr, stage, elapsed_ms, code.as_str(), summary);
            return Err(err).context("peer TLS handshake failed");
        }
        Err(_) => {
            let elapsed_ms = started.elapsed().as_millis() as u64;
            record_inbound_handshake_failure(
                &backend,
                None,
                remote_addr,
                DialStage::Tls,
                elapsed_ms,
                FailureCode::ConnectionTimeout.as_str(),
                "inbound TLS handshake timed out",
            );
            anyhow::bail!("peer TLS handshake timed out");
        }
    };

    let (mut wire, first) =
        match first_message_limited(tls_stream, PEER_PREAUTH_TIMEOUT, PEER_PREAUTH_MAX_FRAME_BYTES).await {
            Ok(ok) => ok,
            Err(err) => {
                let elapsed_ms = started.elapsed().as_millis() as u64;
                let code = if err.to_string().contains("timed out") {
                    FailureCode::ConnectionTimeout
                } else {
                    FailureCode::ConnectionFailed
                };
                record_inbound_handshake_failure(
                    &backend,
                    None,
                    remote_addr,
                    DialStage::Auth,
                    elapsed_ms,
                    code.as_str(),
                    format!("inbound peer pre-auth message failed: {err}"),
                );
                return Err(err).context("peer pre-auth message failed");
            }
        };

    let request_id = first.request_id;
    match first.payload.unwrap() {
        Payload::PeerPreflightRequest(req) => {
            handle_preflight(&backend, &mut wire, request_id, req, remote_addr, started).await
        }
        Payload::PeerPairRequest(req) => handle_pair(&backend, &mut wire, request_id, req, remote_addr, started).await,
        Payload::PeerConnectRequest(req) => handle_connect(backend, wire, request_id, req, remote_addr, started).await,
        _ => {
            let failure = Failure::with_message(FailureCode::UnknownRequest, "expected a Peer handshake message");
            record_inbound_handshake_failure(
                &backend,
                None,
                remote_addr,
                DialStage::Auth,
                started.elapsed().as_millis() as u64,
                failure.code.clone(),
                failure.message.clone(),
            );
            send_failure(&mut wire, request_id, failure).await
        }
    }
}

async fn handle_preflight(
    backend: &BackendHandle,
    wire: &mut PeerWire,
    request_id: String,
    req: PeerPreflightRequest,
    remote_addr: Option<String>,
    started: Instant,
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
        Err(failure) => {
            record_inbound_handshake_failure(
                backend,
                None,
                remote_addr,
                DialStage::Auth,
                started.elapsed().as_millis() as u64,
                failure.code.clone(),
                format!("inbound preflight rejected: {}", failure.message),
            );
            send_failure(wire, request_id, failure).await
        }
    }
}

async fn handle_pair(
    backend: &BackendHandle,
    wire: &mut PeerWire,
    request_id: String,
    req: PeerPairRequest,
    remote_addr: Option<String>,
    started: Instant,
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
                                peer.pending_invite = None;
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
            backend.notify(&[StateTopic::Peers]);
            wire.send(envelope(request_id, Payload::PeerPairResponse(resp))).await?;
            Ok(())
        }
        Err(failure) => {
            record_inbound_handshake_failure(
                backend,
                (!req.peer_id.is_empty()).then_some(req.peer_id),
                remote_addr,
                DialStage::Auth,
                started.elapsed().as_millis() as u64,
                failure.code.clone(),
                format!("inbound pairing rejected: {}", failure.message),
            );
            send_failure(wire, request_id, failure).await
        }
    }
}

async fn handle_connect(
    backend: BackendHandle,
    mut wire: PeerWire,
    request_id: String,
    req: PeerConnectRequest,
    remote_addr: Option<String>,
    started: Instant,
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
                    peer.last_heartbeat = now;
                    if !req.helper_node_name.trim().is_empty() {
                        peer.helper_name = Some(req.helper_node_name.trim().to_string());
                    }
                    peer.remote_address = remote_addr.clone();
                    // Preserve handshake/offline deadlines until PeerConnected is sent cleanly.
                    Ok((conn_gen, prev_channel))
                }
            }
        }
    };

    let (conn_gen, prev_channel) = match admission {
        Ok(ok) => ok,
        Err(failure) => {
            record_inbound_handshake_failure(
                &backend,
                (!peer_id.is_empty()).then_some(peer_id),
                remote_addr,
                DialStage::Auth,
                started.elapsed().as_millis() as u64,
                failure.code.clone(),
                format!("inbound connect rejected: {}", failure.message),
            );
            return send_failure(&mut wire, request_id, failure).await;
        }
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
        backend.0.peers.mark_outbound_offline(&backend, &peer_id, conn_gen);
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
        peer.handshake_deadline = None;
        peer.offline_deadline = None;
        peer.pause_revision = peer.pause_revision.max(req.pause_revision);
        peer.state = if req.paused {
            PeerState::Paused
        } else {
            PeerState::Connected
        };
        peer.activity.mark_connected_if_first();
        peer.last_heartbeat = Instant::now();
        let info = peer.to_info();
        let waiters: Vec<_> = peer.waiters.drain(..).collect();
        (info, waiters)
    };
    for waiter in waiters.1 {
        let _ = waiter.send(Ok(waiters.0.clone()));
    }
    backend.notify(&[StateTopic::Peers, StateTopic::Apps]);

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
                let (ack, changed, pending_execs) = {
                    let mut store = backend.0.peers.store.lock().unwrap();
                    if let Some(peer) = store.outbound.get_mut(&peer_id).filter(|p| p.conn_gen == conn_gen) {
                        peer.last_heartbeat = Instant::now();
                        let prev_state = peer.state;
                        let pending = apply_pause_state(peer, hb.paused, hb.pause_revision);
                        (true, peer.state != prev_state, pending)
                    } else {
                        (false, false, Vec::new())
                    }
                };
                if changed {
                    backend.notify(&[StateTopic::Peers, StateTopic::Apps]);
                }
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
                let (changed, pending_execs) = {
                    let mut store = backend.0.peers.store.lock().unwrap();
                    let Some(peer) = store.outbound.get_mut(&peer_id).filter(|p| p.conn_gen == conn_gen) else {
                        break;
                    };
                    let prev_state = peer.state;
                    let pending = apply_pause_state(peer, update.paused, update.pause_revision);
                    (peer.state != prev_state, pending)
                };
                if changed {
                    backend.notify(&[StateTopic::Peers, StateTopic::Apps]);
                }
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
                let _ = backend.0.peers.close_outbound_peer(&backend, &peer_id, reason).await;
                break;
            }
            Payload::ExecutionOutputUpdate(update) => {
                let sink = {
                    let store = backend.0.peers.store.lock().unwrap();
                    store.outbound.get(&peer_id).and_then(|peer| {
                        (peer.conn_gen == conn_gen)
                            .then(|| peer.pending_rpcs.get(&message.request_id))
                            .flatten()
                            .and_then(|req| match req {
                                PendingPeerRequest::Execution(sink) => Some(sink.output_sink()),
                                PendingPeerRequest::Unary(_) => None,
                            })
                    })
                };
                if let Some(sink) = sink {
                    sink.send(update);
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
                        peer.activity.end_op(true);
                        Some(req)
                    })
                };
                if let Some(PendingPeerRequest::Execution(sink)) = completed {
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
                        if matches!(req, PendingPeerRequest::Execution(_)) {
                            // Rejected requests must not extend idle timeout.
                            peer.activity.end_op(false);
                        }
                        Some(req)
                    })
                };
                if let Some(req) = completed {
                    match req {
                        PendingPeerRequest::Unary(tx) => {
                            let _ = tx.send(Err(failure));
                        }
                        PendingPeerRequest::Execution(sink) => {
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
        backend.0.peers.mark_outbound_offline(&backend, &peer_id, conn_gen);
    }
    Ok(())
}

fn apply_pause_state(peer: &mut OutboundPeer, paused: bool, pause_revision: u64) -> Vec<PendingPeerRequest> {
    if pause_revision < peer.pause_revision {
        return Vec::new();
    }
    peer.pause_revision = pause_revision;
    if paused && peer.state == PeerState::Connected {
        peer.state = PeerState::Paused;
        // Retain routes across transient Pause so Resume works without re-listing apps.
        let exec_ids: Vec<String> = peer
            .pending_rpcs
            .iter()
            .filter(|(_, req)| matches!(req, PendingPeerRequest::Execution(_)))
            .map(|(id, _)| id.clone())
            .collect();
        let mut interrupted = Vec::new();
        for id in exec_ids {
            if let Some(req) = peer.pending_rpcs.remove(&id) {
                peer.activity.end_op(false);
                interrupted.push(req);
            }
        }
        return interrupted;
    } else if !paused && peer.state == PeerState::Paused {
        peer.state = PeerState::Connected;
    }
    Vec::new()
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
) -> std::result::Result<Payload, Failure> {
    let request_id = Uuid::new_v4().simple().to_string();
    let (channel, rx) = {
        let mut store = backend.0.peers.store.lock().unwrap();
        let Some(peer) = store.outbound.get_mut(peer_id) else {
            return Err(Failure::with_message(
                FailureCode::NodeNotFound,
                format!("unknown node {peer_id}"),
            ));
        };
        let channel = peer.require_connected_channel(required_capability)?;
        let (tx, rx) = oneshot::channel();
        peer.pending_rpcs
            .insert(request_id.clone(), PendingPeerRequest::Unary(tx));
        if counts_as_activity {
            peer.activity.begin_op();
        }
        (channel, rx)
    };

    if let Err(failure) = channel.send_rpc(envelope(request_id.clone(), payload)).await {
        let mut store = backend.0.peers.store.lock().unwrap();
        if let Some(peer) = store.outbound.get_mut(peer_id) {
            peer.pending_rpcs.remove(&request_id);
            if counts_as_activity {
                peer.activity.end_op(false);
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
            peer.activity.end_op(response.is_ok());
        }
    }

    response
}

async fn call_peer_command(
    backend: &BackendHandle,
    peer_id: &str,
    command: PeerCommand,
) -> std::result::Result<Payload, Failure> {
    let required_capability = command.required_capability();
    let timeout = command.timeout(backend.0.timeout);
    let counts_as_activity = command.counts_as_activity();
    call_peer_unary(
        backend,
        peer_id,
        required_capability,
        command.into_payload(),
        timeout,
        counts_as_activity,
    )
    .await
}

pub(crate) async fn list_apps(
    backend: &BackendHandle,
    peer_id: &str,
    host: Option<String>,
) -> std::result::Result<Vec<App>, Failure> {
    let is_full_snapshot = host.is_none();
    let payload = call_peer_command(backend, peer_id, PeerCommand::ListApps(PeerListAppsRequest { host })).await?;
    let Payload::PeerListAppsResponse(resp) = payload else {
        return Err(Failure::with_message(
            FailureCode::InternalError,
            "unexpected peer list_apps response",
        ));
    };
    let mut apps = resp.apps;
    backend
        .0
        .peers
        .store
        .lock()
        .unwrap()
        .observe_remote_apps(peer_id, &mut apps, is_full_snapshot);
    Ok(apps)
}

pub(crate) async fn app_info(
    backend: &BackendHandle,
    peer_id: &str,
    pid: u32,
    preview: bool,
) -> std::result::Result<GetAppInfoResponse, Failure> {
    let payload = call_peer_command(
        backend,
        peer_id,
        PeerCommand::GetAppInfo(PeerGetAppInfoRequest { pid, preview }),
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
        backend
            .0
            .peers
            .store
            .lock()
            .unwrap()
            .observe_remote_apps(peer_id, std::slice::from_mut(app), false);
    }
    Ok(info)
}

pub(crate) async fn focus_app(backend: &BackendHandle, peer_id: &str, pid: u32) -> std::result::Result<(), Failure> {
    let payload = call_peer_command(backend, peer_id, PeerCommand::FocusApp(PeerFocusAppRequest { pid })).await?;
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
    force: bool,
) -> std::result::Result<App, Failure> {
    let payload = call_peer_command(
        backend,
        peer_id,
        PeerCommand::Attach(PeerAttachRequest {
            pid,
            host_kind,
            name,
            force,
        }),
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
    backend
        .0
        .peers
        .store
        .lock()
        .unwrap()
        .observe_remote_apps(peer_id, std::slice::from_mut(&mut app), false);
    Ok(app)
}

pub(crate) async fn detach(
    backend: &BackendHandle,
    peer_id: &str,
    instance_id: String,
) -> std::result::Result<DetachResponse, Failure> {
    let payload = call_peer_command(backend, peer_id, PeerCommand::Detach(PeerDetachRequest { instance_id })).await?;
    let Payload::PeerDetachResponse(resp) = payload else {
        return Err(Failure::with_message(
            FailureCode::InternalError,
            "unexpected peer detach response",
        ));
    };
    Ok(DetachResponse {
        instance_id: resp.instance_id,
        detached: resp.detached,
    })
}

/// Verifies that outbound peer `peer_id` is connected and authorized for `exec`.
pub(crate) fn require_execution_ready(backend: &BackendHandle, peer_id: &str) -> std::result::Result<(), Failure> {
    let store = backend.0.peers.store.lock().unwrap();
    let Some(peer) = store.outbound.get(peer_id) else {
        return Err(Failure::with_message(
            FailureCode::NodeNotFound,
            format!("unknown node {peer_id}"),
        ));
    };
    peer.require_connected_channel("exec").map(|_| ())
}

/// Dispatches an execution from A to remote peer B, delivering streamed output and completion to `sink`.
pub(crate) fn dispatch_execution(
    backend: &BackendHandle,
    peer_id: &str,
    instance_id: String,
    code: String,
    filename: Option<String>,
    sink: executions::ExecutionSink,
) -> std::result::Result<(), Failure> {
    let request_id = Uuid::new_v4().simple().to_string();
    let channel = {
        let mut store = backend.0.peers.store.lock().unwrap();
        let Some(peer) = store.outbound.get_mut(peer_id) else {
            return Err(Failure::with_message(
                FailureCode::NodeNotFound,
                format!("unknown node {peer_id}"),
            ));
        };
        let channel = peer.require_connected_channel("exec")?;
        peer.pending_rpcs
            .insert(request_id.clone(), PendingPeerRequest::Execution(sink));
        peer.activity.begin_op();
        channel
    };

    let wire_msg = envelope(
        request_id.clone(),
        Payload::PeerExecuteRequest(PeerExecuteRequest {
            instance_id,
            code,
            filename,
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
                    peer.activity.end_op(false);
                    Some(req)
                })
            };
            if let Some(req) = failed {
                req.fail_disconnected();
            }
        }
    });
    Ok(())
}
