//! Helper-side (B) pinned TLS 1.3 connector, single inbound session lifecycle, and incoming RPC dispatch.

use super::*;
use crate::store::now as iso_now;
use flint_contracts::{
    protocol::{
        ExecutionOutputUpdate, Failure, FailureCode, InspectRemoteInviteResponse, JoinRemoteSessionRequest,
        PeerAttachResponse, PeerConnectRequest, PeerExecuteResponse, PeerFocusAppResponse, PeerGetAppInfoResponse,
        PeerHeartbeat, PeerListAppsResponse, PeerPairRequest, PeerPreflightRequest, PeerSessionInfo, PeerState,
        PeerStateUpdate,
    },
    remote::{
        InvitePayload, PEER_PREAUTH_MAX_FRAME_BYTES, PEER_PREAUTH_TIMEOUT, PEER_PROTOCOL_VERSION, decode_invite,
        default_capabilities, intersect_capabilities, parse_allowed_peer_addr,
    },
};
use futures_util::StreamExt;
use std::net::SocketAddr;
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;

type ClientPeerWire = flint_contracts::protocol::framing::Wire<TlsStream<TcpStream>>;

async fn connect_pinned_tls(addr: SocketAddr, fingerprint: &str) -> std::result::Result<TlsStream<TcpStream>, Failure> {
    let connector = tls::connector_for_fingerprint(fingerprint.to_string())
        .map_err(|e| Failure::caused_by(FailureCode::ConnectionFailed, e.as_ref()))?;
    let tcp = tokio::time::timeout(PEER_PREAUTH_TIMEOUT, TcpStream::connect(addr))
        .await
        .map_err(|_| Failure::with_message(FailureCode::ConnectionFailed, format!("timed out connecting to {addr}")))?
        .map_err(|e| Failure::caused_by(FailureCode::ConnectionFailed, &e))?;
    let tls_stream = tokio::time::timeout(PEER_PREAUTH_TIMEOUT, connector.connect(tls::server_name(), tcp))
        .await
        .map_err(|_| Failure::with_message(FailureCode::ConnectionFailed, "TLS handshake timed out"))?
        .map_err(|e| {
            Failure::with_message(
                FailureCode::ConnectionFailed,
                format!("TLS handshake or public-key fingerprint verification failed: {e}"),
            )
        })?;
    Ok(tls_stream)
}

async fn preflight_over_candidates(
    payload: &InvitePayload,
) -> std::result::Result<(SocketAddr, flint_contracts::protocol::PeerPreflightResponse), Failure> {
    let supported = default_capabilities();
    let mut last_error: Option<Failure> = None;
    for raw in &payload.addrs {
        let addr = match parse_allowed_peer_addr(raw) {
            Ok(addr) => addr,
            Err(err) => {
                last_error = Some(Failure::caused_by(FailureCode::InviteInvalid, err.as_ref()));
                continue;
            }
        };
        let tls_stream = match connect_pinned_tls(addr, &payload.fp).await {
            Ok(stream) => stream,
            Err(err) => {
                last_error = Some(err);
                continue;
            }
        };
        let mut wire = framed_with_limit(tls_stream, PEER_PREAUTH_MAX_FRAME_BYTES);
        let req_id = Uuid::new_v4().simple().to_string();
        let request = PeerPreflightRequest {
            invite_secret: payload.secret.clone(),
            peer_protocol_version: PEER_PROTOCOL_VERSION,
            flint_version: env!("CARGO_PKG_VERSION").to_string(),
            supported_capabilities: supported.clone(),
        };
        if let Err(err) = wire
            .send(envelope(req_id.clone(), Payload::PeerPreflightRequest(request)))
            .await
        {
            last_error = Some(Failure::caused_by(FailureCode::ConnectionFailed, &err));
            continue;
        }
        let resp = match tokio::time::timeout(PEER_PREAUTH_TIMEOUT, read_envelope(&mut wire)).await {
            Ok(Ok(env)) => env,
            Ok(Err(err)) => {
                last_error = Some(Failure::caused_by(FailureCode::ConnectionFailed, &err));
                continue;
            }
            Err(_) => {
                last_error = Some(Failure::with_message(
                    FailureCode::ConnectionFailed,
                    "preflight timed out",
                ));
                continue;
            }
        };
        match resp.payload.unwrap() {
            Payload::PeerPreflightResponse(ok) => return Ok((addr, ok)),
            Payload::Failure(failure) => return Err(failure),
            _ => {
                return Err(Failure::with_message(
                    FailureCode::InternalError,
                    "unexpected preflight response",
                ));
            }
        }
    }
    Err(last_error
        .unwrap_or_else(|| Failure::with_message(FailureCode::ConnectionFailed, "cannot reach any invite address")))
}

pub(crate) async fn inspect_invite(invite_uri: &str) -> std::result::Result<InspectRemoteInviteResponse, Failure> {
    let payload = decode_invite(invite_uri).map_err(|e| Failure::caused_by(FailureCode::InviteInvalid, e.as_ref()))?;
    let (addr, preflight) = preflight_over_candidates(&payload).await?;
    Ok(InspectRemoteInviteResponse {
        peer_id: preflight.peer_id,
        initiator_name: preflight.initiator_name,
        initiator_flint_version: preflight.initiator_flint_version,
        expires_at: preflight.expires_at,
        capabilities: preflight.requested_capabilities,
        selected_address: addr.to_string(),
        fingerprint: payload.fp,
    })
}

/// Atomically claims B's unique inbound slot, runs Preflight -> Pair on a single selected address ->
/// initial PeerConnect, and starts the background maintainer loop.
pub(crate) async fn join_session(
    backend: &BackendHandle,
    req: JoinRemoteSessionRequest,
) -> std::result::Result<PeerSessionInfo, Failure> {
    let payload = decode_invite(&req.invite).map_err(|e| Failure::caused_by(FailureCode::InviteInvalid, e.as_ref()))?;
    let helper_node_name = if req.node_name.trim().is_empty() {
        backend.0.shell.node_name().to_string()
    } else {
        req.node_name.trim().to_string()
    };

    // Atomically reserve B's single inbound slot BEFORE any network I/O to prevent concurrent double-join.
    let shutdown = CancellationToken::new();
    {
        let mut store = backend.0.peers.store.lock().unwrap();
        if store.inbound.is_some() {
            return Err(Failure::new(FailureCode::RemoteSessionConflict));
        }
        store.inbound = Some(InboundAssist {
            peer_id: String::new(),
            initiator_name: payload.hint.clone().unwrap_or_default(),
            helper_node_name: helper_node_name.clone(),
            state: PeerState::Connecting,
            remote_addr: None,
            fingerprint: payload.fp.clone(),
            credential: None,
            negotiated_capabilities: Vec::new(),
            local_paused: false,
            pause_revision: 0,
            allow_reconnect: false,
            conn_gen: 0,
            channel: None,
            shutdown: shutdown.clone(),
            active_ops: 0,
            offline_deadline: None,
            last_activity: Instant::now(),
            created_at: iso_now(),
            connected_at: None,
            last_activity_iso: None,
            end_reason: None,
            cleanup_pending: false,
        });
    }

    let result = join_inner(
        backend,
        payload,
        helper_node_name,
        req.expected_peer_id,
        req.accepted_capabilities,
        shutdown,
    )
    .await;
    if result.is_err() {
        let mut store = backend.0.peers.store.lock().unwrap();
        if store
            .inbound
            .as_ref()
            .is_some_and(|i| i.credential.is_none() && i.state == PeerState::Connecting)
        {
            store.inbound = None;
        }
    }
    result
}

async fn join_inner(
    backend: &BackendHandle,
    payload: InvitePayload,
    helper_node_name: String,
    expected_peer_id: Option<String>,
    accepted_capabilities: Vec<String>,
    shutdown: CancellationToken,
) -> std::result::Result<PeerSessionInfo, Failure> {
    // 1. Preflight to select a single reachable, fingerprint-verified address.
    let (selected_addr, preflight) = preflight_over_candidates(&payload).await?;
    if let Some(expected) = expected_peer_id {
        if !expected.is_empty() && expected != preflight.peer_id {
            return Err(Failure::with_message(
                FailureCode::IncompatiblePeer,
                "invite peer_id changed since inspection; re-confirm before joining",
            ));
        }
    }
    let caps_to_accept = if accepted_capabilities.is_empty() {
        intersect_capabilities(&preflight.requested_capabilities, &default_capabilities())
    } else {
        let mut sorted_req = preflight.requested_capabilities.clone();
        sorted_req.sort();
        sorted_req.dedup();
        let mut sorted_acc = accepted_capabilities.clone();
        sorted_acc.sort();
        sorted_acc.dedup();
        if sorted_req != sorted_acc {
            return Err(Failure::with_message(
                FailureCode::IncompatiblePeer,
                "requested capabilities changed since inspection; re-confirm before joining",
            ));
        }
        sorted_acc
    };

    // 2. Pair strictly against `selected_addr` over pinned TLS 1.3.
    let pair_stream = connect_pinned_tls(selected_addr, &payload.fp).await?;
    let mut pair_wire = framed_with_limit(pair_stream, PEER_PREAUTH_MAX_FRAME_BYTES);
    let pair_req_id = Uuid::new_v4().simple().to_string();
    pair_wire
        .send(envelope(
            pair_req_id,
            Payload::PeerPairRequest(PeerPairRequest {
                invite_secret: payload.secret,
                peer_id: preflight.peer_id.clone(),
                peer_protocol_version: PEER_PROTOCOL_VERSION,
                helper_node_name: helper_node_name.clone(),
                accepted_capabilities: caps_to_accept,
            }),
        ))
        .await
        .map_err(|e| Failure::caused_by(FailureCode::ConnectionFailed, &e))?;
    let pair_env = tokio::time::timeout(PEER_PREAUTH_TIMEOUT, read_envelope(&mut pair_wire))
        .await
        .map_err(|_| Failure::with_message(FailureCode::ConnectionFailed, "pairing timed out"))?
        .map_err(|e| Failure::caused_by(FailureCode::ConnectionFailed, &e))?;
    let pair_resp = match pair_env.payload.unwrap() {
        Payload::PeerPairResponse(resp) => resp,
        Payload::Failure(failure) => return Err(failure),
        _ => {
            return Err(Failure::with_message(
                FailureCode::InternalError,
                "unexpected pair response",
            ));
        }
    };
    drop(pair_wire);

    // 3. Persist in-memory pairing credentials inside our reserved inbound slot.
    {
        let mut store = backend.0.peers.store.lock().unwrap();
        let Some(inbound) = store.inbound.as_mut() else {
            return Err(Failure::new(FailureCode::PeerClosed));
        };
        inbound.peer_id = pair_resp.peer_id.clone();
        inbound.initiator_name = preflight.initiator_name.clone();
        inbound.remote_addr = Some(selected_addr);
        inbound.credential = Some(pair_resp.peer_credential.clone());
        inbound.negotiated_capabilities = pair_resp.negotiated_capabilities.clone();
        inbound.allow_reconnect = true;
        store.record_activity(
            "session",
            &pair_resp.peer_id,
            "paired",
            format!("paired with {} ({selected_addr})", preflight.initiator_name),
        );
    }

    // 4. Perform the first persistent PeerConnect synchronously so `join` returns Connected.
    let (wire, conn_gen) = open_and_authenticate_connection(
        backend,
        selected_addr,
        &payload.fp,
        &pair_resp.peer_id,
        &pair_resp.peer_credential,
        &helper_node_name,
        false,
        0,
    )
    .await?;

    let info = {
        let store = backend.0.peers.store.lock().unwrap();
        store
            .inbound
            .as_ref()
            .map(InboundAssist::to_info)
            .ok_or_else(|| Failure::new(FailureCode::PeerClosed))?
    };

    // 5. Spawn background maintainer loop for heartbeats, incoming RPCs, and 2m backoff reconnect.
    let backend_clone = backend.clone();
    tokio::spawn(async move {
        maintain_inbound_connection(backend_clone, wire, conn_gen, shutdown).await;
    });

    Ok(info)
}

#[allow(clippy::too_many_arguments)]
async fn open_and_authenticate_connection(
    backend: &BackendHandle,
    addr: SocketAddr,
    fingerprint: &str,
    peer_id: &str,
    credential: &str,
    helper_node_name: &str,
    paused: bool,
    pause_revision: u64,
) -> std::result::Result<(ClientPeerWire, u64), Failure> {
    let tls_stream = connect_pinned_tls(addr, fingerprint).await?;
    let mut wire = framed_with_limit(tls_stream, PEER_PREAUTH_MAX_FRAME_BYTES);
    let req_id = Uuid::new_v4().simple().to_string();
    wire.send(envelope(
        req_id,
        Payload::PeerConnectRequest(PeerConnectRequest {
            peer_id: peer_id.to_string(),
            peer_credential: credential.to_string(),
            paused,
            pause_revision,
            helper_node_name: helper_node_name.to_string(),
        }),
    ))
    .await
    .map_err(|e| Failure::caused_by(FailureCode::ConnectionFailed, &e))?;

    let resp = tokio::time::timeout(PEER_PREAUTH_TIMEOUT, read_envelope(&mut wire))
        .await
        .map_err(|_| Failure::with_message(FailureCode::ConnectionFailed, "peer connect timed out"))?
        .map_err(|e| Failure::caused_by(FailureCode::ConnectionFailed, &e))?;

    match resp.payload.unwrap() {
        Payload::PeerConnected(_) => {
            wire.codec_mut().set_max_frame_bytes(MAX_FRAME_BYTES);
            let conn_gen = next_conn_gen();
            let mut store = backend.0.peers.store.lock().unwrap();
            let Some(inbound) = store.inbound.as_mut() else {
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
            }
            Ok((wire, conn_gen))
        }
        Payload::Failure(failure) => Err(failure),
        _ => Err(Failure::with_message(
            FailureCode::InternalError,
            "unexpected peer connect response",
        )),
    }
}

async fn maintain_inbound_connection(
    backend: BackendHandle,
    initial_wire: ClientPeerWire,
    initial_gen: u64,
    shutdown: CancellationToken,
) {
    let mut current = Some((initial_wire, initial_gen));
    loop {
        if let Some((wire, conn_gen)) = current.take() {
            let ended_explicitly = run_single_inbound_connection(&backend, wire, conn_gen, &shutdown).await;
            if ended_explicitly || shutdown.is_cancelled() {
                return;
            }
            // Transition to Offline and immediately kill remote-owned Shell subprocess trees.
            let peer_id = {
                let mut store = backend.0.peers.store.lock().unwrap();
                let Some(inbound) = store.inbound.as_mut() else {
                    return;
                };
                if !inbound.allow_reconnect || inbound.conn_gen != conn_gen {
                    return;
                }
                inbound.state = PeerState::Offline;
                inbound.channel = None;
                inbound.active_ops = 0;
                if inbound.offline_deadline.is_none() {
                    inbound.offline_deadline = Some(Instant::now() + backend.0.peers.timings.reconnect_window);
                }
                let peer_id = inbound.peer_id.clone();
                store.record_activity("session", &peer_id, "offline", "connection lost; attempting reconnect");
                peer_id
            };
            let _ = backend.0.shell.terminate_owner(&peer_id);
        }

        // Exponential backoff reconnect within B's independent 2m offline window.
        let mut backoff = Duration::from_secs(1);
        loop {
            let reconnect_params = {
                let store = backend.0.peers.store.lock().unwrap();
                let Some(inbound) = store.inbound.as_ref() else {
                    return;
                };
                if !inbound.allow_reconnect || inbound.state != PeerState::Offline {
                    return;
                }
                if inbound.offline_deadline.is_some_and(|d| Instant::now() >= d) {
                    None
                } else {
                    Some((
                        inbound.remote_addr,
                        inbound.fingerprint.clone(),
                        inbound.peer_id.clone(),
                        inbound.credential.clone(),
                        inbound.helper_node_name.clone(),
                        inbound.local_paused,
                        inbound.pause_revision,
                    ))
                }
            };

            let Some((Some(addr), fp, peer_id, Some(cred), node_name, paused, rev)) = reconnect_params else {
                let _ = backend
                    .0
                    .peers
                    .close_inbound_assist(&backend, "reconnect_timeout")
                    .await;
                return;
            };

            tokio::select! {
                _ = shutdown.cancelled() => return,
                _ = tokio::time::sleep(backoff) => {}
            }

            match open_and_authenticate_connection(&backend, addr, &fp, &peer_id, &cred, &node_name, paused, rev).await
            {
                Ok((wire, conn_gen)) => {
                    backend.0.peers.store.lock().unwrap().record_activity(
                        "session",
                        &peer_id,
                        "reconnected",
                        format!("reconnected to {addr}"),
                    );
                    current = Some((wire, conn_gen));
                    break;
                }
                Err(failure)
                    if failure.is(FailureCode::PeerClosed) || failure.is(FailureCode::PeerCredentialInvalid) =>
                {
                    // Authenticated revocation from pinned A: stop immediately without waiting 2m.
                    let _ = backend
                        .0
                        .peers
                        .close_inbound_assist(&backend, "revoked_by_initiator")
                        .await;
                    return;
                }
                Err(_) => {
                    // Transport / transient error: keep retrying until offline_deadline (never extend it).
                    backoff = (backoff * 2).min(Duration::from_secs(15));
                }
            }
        }
    }
}

/// Runs one live inbound connection until it drops or receives an explicit PeerGoodbye.
/// Returns `true` if the session terminated explicitly (no reconnect should be attempted).
async fn run_single_inbound_connection(
    backend: &BackendHandle,
    wire: ClientPeerWire,
    conn_gen: u64,
    shutdown: &CancellationToken,
) -> bool {
    let (hb_tx, hb_rx) = mpsc::channel(8);
    let (rpc_tx, rpc_rx) = mpsc::channel(64);
    let cancel = CancellationToken::new();
    let channel = PeerChannel {
        heartbeat_tx: hb_tx,
        rpc_tx,
        cancel: cancel.clone(),
    };

    {
        let mut store = backend.0.peers.store.lock().unwrap();
        let Some(inbound) = store.inbound.as_mut() else {
            return true;
        };
        if inbound.conn_gen != conn_gen || !inbound.allow_reconnect {
            return true;
        }
        inbound.channel = Some(channel.clone());
    }

    let (sink, mut stream) = wire.split();
    let writer = tokio::spawn(run_priority_writer(sink, hb_rx, rpc_rx, cancel.clone()));
    let mut hb_interval = tokio::time::interval(flint_contracts::protocol::timing::HEARTBEAT_INTERVAL);
    hb_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_ack = Instant::now();
    let mut explicit_end = false;

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => {
                explicit_end = true;
                break;
            }
            _ = cancel.cancelled() => {
                break;
            }
            _ = hb_interval.tick() => {
                if last_ack.elapsed() >= HEARTBEAT_IDLE_TIMEOUT {
                    break;
                }
                let hb = {
                    let store = backend.0.peers.store.lock().unwrap();
                    store.inbound.as_ref().filter(|i| i.conn_gen == conn_gen).map(|i| PeerHeartbeat {
                        paused: i.local_paused,
                        pause_revision: i.pause_revision,
                    })
                };
                if let Some(hb) = hb {
                    if !channel.try_send_heartbeat(envelope(Uuid::new_v4().simple().to_string(), Payload::PeerHeartbeat(hb))) {
                        break;
                    }
                } else {
                    explicit_end = true;
                    break;
                }
            }
            next = stream.next() => {
                let Some(Ok(message)) = next else {
                    break;
                };
                match message.payload.unwrap() {
                    Payload::PeerHeartbeatAck(_) => {
                        last_ack = Instant::now();
                    }
                    Payload::PeerGoodbye(bye) => {
                        explicit_end = true;
                        let reason = if bye.reason.is_empty() { "closed_by_initiator" } else { bye.reason.as_str() };
                        let _ = backend.0.peers.close_inbound_assist(backend, reason).await;
                        break;
                    }
                    payload => {
                        let backend_clone = backend.clone();
                        let channel_clone = channel.clone();
                        let req_id = message.request_id;
                        tokio::spawn(async move {
                            handle_incoming_rpc(backend_clone, channel_clone, conn_gen, req_id, payload).await;
                        });
                    }
                }
            }
        }
    }

    cancel.cancel();
    let _ = writer.await;
    explicit_end
}

fn check_inbound_authorization(
    backend: &BackendHandle,
    conn_gen: u64,
    capability: &str,
    counts_as_activity: bool,
) -> std::result::Result<String, Failure> {
    let mut store = backend.0.peers.store.lock().unwrap();
    let Some(inbound) = store.inbound.as_mut() else {
        return Err(Failure::new(FailureCode::PeerClosed));
    };
    if inbound.conn_gen != conn_gen
        || !inbound.allow_reconnect
        || matches!(inbound.state, PeerState::Closing | PeerState::Ended)
    {
        return Err(Failure::new(FailureCode::PeerClosed));
    }
    if inbound.local_paused || inbound.state == PeerState::Paused {
        return Err(Failure::new(FailureCode::PeerPaused));
    }
    if !inbound.negotiated_capabilities.iter().any(|c| c == capability) {
        return Err(Failure::with_message(
            FailureCode::PeerCapabilityDenied,
            format!("capability {capability:?} was not negotiated"),
        ));
    }
    if counts_as_activity {
        inbound.active_ops += 1;
    }
    Ok(inbound.peer_id.clone())
}

fn finish_inbound_op(backend: &BackendHandle, conn_gen: u64, succeeded: bool) {
    let mut store = backend.0.peers.store.lock().unwrap();
    if let Some(inbound) = store.inbound.as_mut() {
        if inbound.conn_gen == conn_gen {
            inbound.active_ops = inbound.active_ops.saturating_sub(1);
            if succeeded && inbound.active_ops == 0 {
                inbound.last_activity = Instant::now();
                inbound.last_activity_iso = Some(iso_now());
            }
        }
    }
}

async fn handle_incoming_rpc(
    backend: BackendHandle,
    channel: PeerChannel,
    conn_gen: u64,
    request_id: String,
    payload: Payload,
) {
    match payload {
        Payload::PeerListAppsRequest(req) => {
            let reply = match check_inbound_authorization(&backend, conn_gen, "apps", false) {
                Ok(_) => match apps::list_local_node(&backend, req.host, false).await {
                    Ok(apps) => Payload::PeerListAppsResponse(PeerListAppsResponse { apps }),
                    Err(failure) => Payload::Failure(failure),
                },
                Err(failure) => Payload::Failure(failure),
            };
            let _ = channel.send_rpc(envelope(request_id, reply)).await;
        }
        Payload::PeerGetAppInfoRequest(req) => {
            let cap = if req.preview { "preview" } else { "apps" };
            let reply = match check_inbound_authorization(&backend, conn_gen, cap, true) {
                Ok(_) => {
                    let res = apps::info_local(&backend, req.pid, req.preview).await;
                    finish_inbound_op(&backend, conn_gen, res.is_ok());
                    backend.0.peers.store.lock().unwrap().record_activity(
                        if req.preview { "preview" } else { "info" },
                        format!("pid:{}", req.pid),
                        if res.is_ok() { "ok" } else { "failed" },
                        format!("inspected local pid {}", req.pid),
                    );
                    match res {
                        Ok(info) => Payload::PeerGetAppInfoResponse(PeerGetAppInfoResponse { info: Some(info) }),
                        Err(failure) => Payload::Failure(failure),
                    }
                }
                Err(failure) => Payload::Failure(failure),
            };
            let _ = channel.send_rpc(envelope(request_id, reply)).await;
        }
        Payload::PeerFocusAppRequest(req) => {
            let reply = match check_inbound_authorization(&backend, conn_gen, "apps", true) {
                Ok(_) => {
                    let res = apps::focus_local(req.pid).await;
                    finish_inbound_op(&backend, conn_gen, res.is_ok());
                    backend.0.peers.store.lock().unwrap().record_activity(
                        "focus",
                        format!("pid:{}", req.pid),
                        if res.is_ok() { "ok" } else { "failed" },
                        format!("focused local pid {}", req.pid),
                    );
                    match res {
                        Ok(()) => Payload::PeerFocusAppResponse(PeerFocusAppResponse {}),
                        Err(failure) => Payload::Failure(failure),
                    }
                }
                Err(failure) => Payload::Failure(failure),
            };
            let _ = channel.send_rpc(envelope(request_id, reply)).await;
        }
        Payload::PeerAttachRequest(req) => {
            let reply = match check_inbound_authorization(&backend, conn_gen, "attach", true) {
                Ok(_) => {
                    let res = apps::attach_local(&backend, req.pid, req.host_kind, req.name).await;
                    finish_inbound_op(&backend, conn_gen, res.is_ok());
                    backend.0.peers.store.lock().unwrap().record_activity(
                        "attach",
                        format!("pid:{}", req.pid),
                        if res.is_ok() { "ok" } else { "failed" },
                        format!("attached bridge to local pid {}", req.pid),
                    );
                    match res {
                        Ok(app) => Payload::PeerAttachResponse(PeerAttachResponse { app: Some(app) }),
                        Err(failure) => Payload::Failure(failure),
                    }
                }
                Err(failure) => Payload::Failure(failure),
            };
            let _ = channel.send_rpc(envelope(request_id, reply)).await;
        }
        Payload::PeerExecuteRequest(req) => {
            let required_cap = if req.instance_id == backend.0.shell.instance_id() {
                "shell"
            } else {
                "exec"
            };
            let peer_id = match check_inbound_authorization(&backend, conn_gen, required_cap, true) {
                Ok(id) => id,
                Err(failure) => {
                    let _ = channel.send_rpc(envelope(request_id, Payload::Failure(failure))).await;
                    return;
                }
            };
            // Also require general "exec" capability even for shell.
            if required_cap == "shell" {
                let allowed = backend.0.peers.store.lock().unwrap().inbound.as_ref().is_some_and(|i| {
                    i.conn_gen == conn_gen && !i.local_paused && i.negotiated_capabilities.iter().any(|c| c == "exec")
                });
                if !allowed {
                    finish_inbound_op(&backend, conn_gen, false);
                    let _ = channel
                        .send_rpc(envelope(
                            request_id,
                            Payload::Failure(Failure::new(FailureCode::PeerCapabilityDenied)),
                        ))
                        .await;
                    return;
                }
            }

            let (tx, mut rx) = mpsc::unbounded_channel();
            let sink = executions::ExecutionSink::Peer { tx };
            let target_id = req.instance_id.clone();
            let dispatch_res =
                executions::dispatch_local(&backend, &req.instance_id, req.code, req.filename, Some(peer_id), sink);
            if let Err(failure) = dispatch_res {
                finish_inbound_op(&backend, conn_gen, false);
                backend.0.peers.store.lock().unwrap().record_activity(
                    "exec",
                    target_id,
                    "rejected",
                    failure.message.clone(),
                );
                let _ = channel.send_rpc(envelope(request_id, Payload::Failure(failure))).await;
                return;
            }

            backend.0.peers.store.lock().unwrap().record_activity(
                "exec",
                &target_id,
                "started",
                format!("executing on {target_id}"),
            );

            let mut succeeded = false;
            while let Some(event) = rx.recv().await {
                // Stop forwarding output immediately if paused or connection generation advanced.
                let still_forwarding = backend
                    .0
                    .peers
                    .store
                    .lock()
                    .unwrap()
                    .inbound
                    .as_ref()
                    .is_some_and(|i| i.conn_gen == conn_gen && !i.local_paused && i.state == PeerState::Connected);
                match event {
                    executions::PeerExecEvent::Output(update) => {
                        if !still_forwarding {
                            continue;
                        }
                        for chunk in chunk_output_update(update) {
                            if channel
                                .send_rpc(envelope(request_id.clone(), Payload::ExecutionOutputUpdate(chunk)))
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                    executions::PeerExecEvent::Finish(resp) => {
                        succeeded = resp.status() == ExecutionStatus::Succeeded;
                        backend.0.peers.store.lock().unwrap().record_activity(
                            "exec",
                            &target_id,
                            if succeeded { "succeeded" } else { "failed" },
                            resp.error
                                .as_ref()
                                .map(|e| e.message.clone())
                                .unwrap_or_else(|| "completed".into()),
                        );
                        if still_forwarding {
                            let _ = channel
                                .send_rpc(envelope(
                                    request_id.clone(),
                                    Payload::PeerExecuteResponse(PeerExecuteResponse {
                                        status: resp.status,
                                        traceback: resp.traceback,
                                        error: resp.error,
                                    }),
                                ))
                                .await;
                        }
                        break;
                    }
                }
            }
            finish_inbound_op(&backend, conn_gen, succeeded);
        }
        _ => {
            let _ = channel
                .send_rpc(envelope(
                    request_id,
                    Payload::Failure(Failure::new(FailureCode::UnknownRequest)),
                ))
                .await;
        }
    }
}

fn chunk_output_update(update: ExecutionOutputUpdate) -> Vec<ExecutionOutputUpdate> {
    if update.stdout_delta.len() <= PEER_OUTPUT_CHUNK_BYTES && update.stderr_delta.len() <= PEER_OUTPUT_CHUNK_BYTES {
        return vec![update];
    }
    let mut chunks = Vec::new();
    for piece in split_utf8_chunks(&update.stdout_delta, PEER_OUTPUT_CHUNK_BYTES) {
        chunks.push(ExecutionOutputUpdate {
            stdout_delta: piece.to_string(),
            stderr_delta: String::new(),
        });
    }
    for piece in split_utf8_chunks(&update.stderr_delta, PEER_OUTPUT_CHUNK_BYTES) {
        chunks.push(ExecutionOutputUpdate {
            stdout_delta: String::new(),
            stderr_delta: piece.to_string(),
        });
    }
    chunks
}

fn split_utf8_chunks(mut s: &str, max_bytes: usize) -> Vec<&str> {
    let mut out = Vec::new();
    while !s.is_empty() {
        if s.len() <= max_bytes {
            out.push(s);
            break;
        }
        let mut idx = max_bytes;
        while idx > 0 && !s.is_char_boundary(idx) {
            idx -= 1;
        }
        if idx == 0 {
            idx = s.chars().next().map_or(s.len(), char::len_utf8);
        }
        let (head, tail) = s.split_at(idx);
        out.push(head);
        s = tail;
    }
    out
}

/// Updates B's local pause flag FIRST (stopping local dispatch & killing remote Shell jobs when pausing),
/// then notifies A with the new pause revision.
pub(crate) async fn set_paused(backend: &BackendHandle, paused: bool) -> std::result::Result<PeerSessionInfo, Failure> {
    let (info, peer_id, channel, rev) = {
        let mut store = backend.0.peers.store.lock().unwrap();
        let Some(inbound) = store.inbound.as_mut() else {
            return Err(Failure::with_message(
                FailureCode::PeerClosed,
                "no active inbound remote assistance session",
            ));
        };
        if matches!(inbound.state, PeerState::Closing | PeerState::Ended) {
            return Err(Failure::new(FailureCode::PeerClosed));
        }
        inbound.local_paused = paused;
        inbound.pause_revision += 1;
        if inbound.state == PeerState::Connected && paused {
            inbound.state = PeerState::Paused;
        } else if inbound.state == PeerState::Paused && !paused {
            inbound.state = PeerState::Connected;
        }
        let rev = inbound.pause_revision;
        let peer_id = inbound.peer_id.clone();
        let channel = inbound.channel.clone();
        let info = inbound.to_info();
        store.record_activity(
            "session",
            &peer_id,
            if paused { "paused" } else { "resumed" },
            if paused {
                "remote assistance paused by helper"
            } else {
                "remote assistance resumed by helper"
            },
        );
        (info, peer_id, channel, rev)
    };

    // On pause, immediately terminate remote-owned Shell subprocess trees on B.
    if paused {
        let _ = backend.0.shell.terminate_owner(&peer_id);
    }

    if let Some(ch) = channel {
        let _ = ch.try_send_heartbeat(envelope(
            Uuid::new_v4().simple().to_string(),
            Payload::PeerStateUpdate(PeerStateUpdate {
                paused,
                pause_revision: rev,
            }),
        ));
    }

    Ok(info)
}
