//! Helper-side (B) pinned TLS 1.3 connector, single inbound session lifecycle, and incoming RPC dispatch.

use super::*;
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
    let slot_id = backend.0.peers.store.lock().unwrap().reserve_inbound(
        payload.hint.clone().unwrap_or_default(),
        helper_node_name.clone(),
        payload.fp.clone(),
        shutdown.clone(),
    )?;

    let result = tokio::select! {
        biased;
        _ = shutdown.cancelled() => Err(Failure::new(FailureCode::PeerClosed)),
        res = join_inner(
            backend,
            slot_id,
            payload,
            helper_node_name,
            req.expected_peer_id,
            req.accepted_capabilities,
            shutdown.clone(),
        ) => res,
    };
    if result.is_err() {
        // Release ONLY our own reservation slot on any failure (including Pair-succeeded / Connect-failed).
        backend.0.peers.store.lock().unwrap().release_inbound_if_slot(slot_id);
    }
    result
}

async fn join_inner(
    backend: &BackendHandle,
    slot_id: u64,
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
                accepted_capabilities: caps_to_accept.clone(),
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

    // Verify Pair response matches the peer_id and capabilities approved during preflight.
    let mut negotiated_sorted = pair_resp.negotiated_capabilities.clone();
    negotiated_sorted.sort();
    negotiated_sorted.dedup();
    if pair_resp.peer_id != preflight.peer_id || negotiated_sorted != caps_to_accept {
        return Err(Failure::with_message(
            FailureCode::IncompatiblePeer,
            "pair response peer_id or capabilities did not match approved invite",
        ));
    }

    // 3. Commit in-memory pairing credentials strictly into our own reserved slot.
    backend.0.peers.store.lock().unwrap().commit_inbound_pair(
        slot_id,
        pair_resp.peer_id.clone(),
        preflight.initiator_name.clone(),
        selected_addr,
        pair_resp.peer_credential.clone(),
        pair_resp.negotiated_capabilities.clone(),
    )?;

    // 4. Perform the first persistent PeerConnect synchronously so `join` returns Connected.
    let (wire, conn_gen) = open_and_authenticate_connection(
        backend,
        slot_id,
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
            .filter(|i| i.slot_id == slot_id && i.allow_reconnect)
            .map(InboundAssist::to_info)
            .ok_or_else(|| Failure::new(FailureCode::PeerClosed))?
    };

    // 5. Spawn background maintainer loop for heartbeats, incoming RPCs, and 2m backoff reconnect.
    let backend_clone = backend.clone();
    tokio::spawn(async move {
        maintain_inbound_connection(backend_clone, slot_id, wire, conn_gen, shutdown).await;
    });

    Ok(info)
}

#[allow(clippy::too_many_arguments)]
async fn open_and_authenticate_connection(
    backend: &BackendHandle,
    slot_id: u64,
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
            backend
                .0
                .peers
                .store
                .lock()
                .unwrap()
                .commit_inbound_connect(slot_id, peer_id, conn_gen)?;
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
    slot_id: u64,
    initial_wire: ClientPeerWire,
    initial_gen: u64,
    shutdown: CancellationToken,
) {
    let mut current = Some((initial_wire, initial_gen));
    loop {
        if let Some((wire, conn_gen)) = current.take() {
            let ended_explicitly = run_single_inbound_connection(&backend, slot_id, wire, conn_gen, &shutdown).await;
            if ended_explicitly || shutdown.is_cancelled() {
                return;
            }
            // Transition to Offline and immediately kill remote-owned Shell subprocess trees.
            let Some(peer_id) = backend.0.peers.store.lock().unwrap().mark_inbound_offline(
                slot_id,
                conn_gen,
                backend.0.peers.timings.reconnect_window,
            ) else {
                return;
            };
            let _ = backend.0.shell.terminate_owner(&peer_id);
        }

        // Exponential backoff reconnect within B's independent 2m offline window.
        let mut backoff = Duration::from_secs(1);
        loop {
            let reconnect_params = {
                let store = backend.0.peers.store.lock().unwrap();
                let Some(inbound) = store.inbound.as_ref().filter(|i| i.slot_id == slot_id) else {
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
                    .close_inbound_assist_slot(&backend, Some(slot_id), "reconnect_timeout")
                    .await;
                return;
            };

            tokio::select! {
                _ = shutdown.cancelled() => return,
                _ = tokio::time::sleep(backoff) => {}
            }

            match open_and_authenticate_connection(
                &backend, slot_id, addr, &fp, &peer_id, &cred, &node_name, paused, rev,
            )
            .await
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
                        .close_inbound_assist_slot(&backend, Some(slot_id), "revoked_by_initiator")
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
    slot_id: u64,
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
                        let _ = backend
                            .0
                            .peers
                            .close_inbound_assist_slot(backend, Some(slot_id), reason)
                            .await;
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

async fn run_inbound_pid_rpc<Fut>(
    backend: &BackendHandle,
    conn_gen: u64,
    cap: &str,
    action: &str,
    pid: u32,
    work: Fut,
) -> Payload
where
    Fut: std::future::Future<Output = std::result::Result<Payload, Failure>>,
{
    let auth = backend
        .0
        .peers
        .store
        .lock()
        .unwrap()
        .authorize_inbound(conn_gen, &[cap], true);
    if let Err(failure) = auth {
        return Payload::Failure(failure);
    }
    let res = work.await;
    let mut store = backend.0.peers.store.lock().unwrap();
    store.finish_inbound_op(conn_gen, res.is_ok());
    store.record_activity(
        action,
        format!("pid:{pid}"),
        if res.is_ok() { "ok" } else { "failed" },
        format!("{action} local pid {pid}"),
    );
    res.unwrap_or_else(Payload::Failure)
}

async fn handle_incoming_rpc(
    backend: BackendHandle,
    channel: PeerChannel,
    conn_gen: u64,
    request_id: String,
    payload: Payload,
) {
    let reply = match payload {
        Payload::PeerListAppsRequest(req) => {
            let auth = backend
                .0
                .peers
                .store
                .lock()
                .unwrap()
                .authorize_inbound(conn_gen, &["apps"], false);
            match auth {
                Ok(_) => apps::list_local_node(&backend, req.host, false)
                    .await
                    .map(|apps| Payload::PeerListAppsResponse(PeerListAppsResponse { apps }))
                    .unwrap_or_else(Payload::Failure),
                Err(failure) => Payload::Failure(failure),
            }
        }
        Payload::PeerGetAppInfoRequest(req) => {
            let (cap, action) = if req.preview {
                ("preview", "preview")
            } else {
                ("apps", "info")
            };
            run_inbound_pid_rpc(&backend, conn_gen, cap, action, req.pid, async {
                apps::info_local(&backend, req.pid, req.preview)
                    .await
                    .map(|info| Payload::PeerGetAppInfoResponse(PeerGetAppInfoResponse { info: Some(info) }))
            })
            .await
        }
        Payload::PeerFocusAppRequest(req) => {
            run_inbound_pid_rpc(&backend, conn_gen, "apps", "focus", req.pid, async {
                apps::focus_local(&backend, req.pid)
                    .await
                    .map(|()| Payload::PeerFocusAppResponse(PeerFocusAppResponse {}))
            })
            .await
        }
        Payload::PeerAttachRequest(req) => {
            run_inbound_pid_rpc(&backend, conn_gen, "attach", "attach", req.pid, async {
                apps::attach_local(&backend, req.pid, req.host_kind, req.name)
                    .await
                    .map(|app| Payload::PeerAttachResponse(PeerAttachResponse { app: Some(app) }))
            })
            .await
        }
        Payload::PeerExecuteRequest(req) => {
            let caps: &[&str] = if req.instance_id == backend.0.shell.instance_id() {
                &["shell", "exec"]
            } else {
                &["exec"]
            };
            let auth = backend
                .0
                .peers
                .store
                .lock()
                .unwrap()
                .authorize_inbound(conn_gen, caps, true);
            let peer_id = match auth {
                Ok(id) => id,
                Err(failure) => {
                    let _ = channel.send_rpc(envelope(request_id, Payload::Failure(failure))).await;
                    return;
                }
            };

            let (tx, mut rx) = mpsc::unbounded_channel();
            let sink = executions::ExecutionSink::Peer { tx };
            let target_id = req.instance_id.clone();
            let dispatch_res =
                executions::dispatch_local(&backend, &req.instance_id, req.code, req.filename, Some(peer_id), sink);
            if let Err(failure) = dispatch_res {
                {
                    let mut store = backend.0.peers.store.lock().unwrap();
                    store.finish_inbound_op(conn_gen, false);
                    store.record_activity("exec", target_id, "rejected", failure.message.clone());
                }
                let _ = channel.send_rpc(envelope(request_id, Payload::Failure(failure))).await;
                return;
            }

            backend.0.peers.store.lock().unwrap().record_activity(
                "exec",
                &target_id,
                "started",
                format!("executing on {target_id}"),
            );

            let mut completed_run = false;
            while let Some(event) = rx.recv().await {
                let still_forwarding = backend.0.peers.store.lock().unwrap().is_inbound_forwarding(conn_gen);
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
                        completed_run = still_forwarding;
                        let succeeded = resp.status() == ExecutionStatus::Succeeded;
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
            backend
                .0
                .peers
                .store
                .lock()
                .unwrap()
                .finish_inbound_op(conn_gen, completed_run);
            return;
        }
        _ => Payload::Failure(Failure::new(FailureCode::UnknownRequest)),
    };
    let _ = channel.send_rpc(envelope(request_id, reply)).await;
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
    let (info, peer_id, channel, rev) = backend.0.peers.store.lock().unwrap().set_inbound_paused(paused)?;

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
