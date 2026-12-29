//! Helper-side (B) single inbound session lifecycle, invite staging/approval, reconnect loop,
//! and incoming RPC dispatch.

use super::{commands::PeerCommand, dial, *};
use crate::store::now as iso_now;
use chrono::{DateTime, Utc};
use flint_contracts::{
    protocol::{
        AddressAttempt, DialStage, ExecutionOutputUpdate, Failure, FailureCode, InspectRemoteInviteResponse,
        JoinRemoteSessionRequest, PeerConnectRequest, PeerExecuteResponse, PeerHeartbeat, PeerPairRequest,
        PeerSessionInfo, PeerState, PeerStateUpdate, PendingInboundInvite, StateTopic, join_remote_session_request,
    },
    remote::{
        INVITE_TTL, InvitePayload, PEER_PREAUTH_MAX_FRAME_BYTES, PEER_PREAUTH_TIMEOUT, PEER_PROTOCOL_VERSION,
        classify_ip, decode_invite_envelope, default_capabilities, intersect_capabilities,
    },
};
use futures_util::StreamExt;
use std::net::SocketAddr;
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;

type ClientPeerWire = flint_contracts::protocol::framing::Wire<TlsStream<TcpStream>>;

fn deadline_from_expires_at(expires_at: &str, max_ttl: Duration) -> Instant {
    let remaining = DateTime::parse_from_rfc3339(expires_at)
        .ok()
        .and_then(|dt| (dt.with_timezone(&Utc) - Utc::now()).to_std().ok())
        .map_or(max_ttl, |dur| dur.min(max_ttl));
    Instant::now() + remaining
}

pub(crate) async fn inspect_invite(
    backend: &BackendHandle,
    invite_uri: &str,
) -> std::result::Result<InspectRemoteInviteResponse, Failure> {
    let payload = decode_invite_envelope(invite_uri).map_err(|e| {
        let failure = Failure::caused_by(FailureCode::InviteInvalid, e.as_ref());
        backend.0.peers.record_diagnostic(dial::diagnostic_event(
            "dial",
            None,
            None,
            DialStage::Filter,
            false,
            0,
            Some(failure.code.clone()),
            failure.message.clone(),
            Vec::new(),
        ));
        failure
    })?;

    match dial::preflight_over_candidates(&payload).await {
        Ok(outcome) => {
            let selected_address = outcome.addr.to_string();
            let info = PendingInboundInvite {
                peer_id: outcome.response.peer_id.clone(),
                initiator_name: outcome.response.initiator_name.clone(),
                initiator_flint_version: outcome.response.initiator_flint_version.clone(),
                expires_at: outcome.response.expires_at.clone(),
                capabilities: outcome.response.requested_capabilities.clone(),
                selected_address: selected_address.clone(),
                fingerprint: payload.fp.clone(),
                attempts: outcome.attempts.clone(),
                inspected_at: iso_now(),
            };
            let staged = StagedInboundInvite {
                invite_uri: invite_uri.trim().to_string(),
                selected_addr: outcome.addr,
                expires_deadline: deadline_from_expires_at(
                    &info.expires_at,
                    backend.0.peers.timings.invite_ttl.min(INVITE_TTL),
                ),
                info: info.clone(),
            };
            backend.0.peers.mutate(&[StateTopic::Peers], |store| {
                store.set_pending_inbound(staged);
                store.record_diagnostic(dial::diagnostic_event(
                    "dial",
                    Some(info.peer_id.clone()),
                    Some(selected_address.clone()),
                    DialStage::Auth,
                    true,
                    outcome.elapsed_ms,
                    None,
                    format!("preflight succeeded via {selected_address} ({}ms)", outcome.elapsed_ms),
                    outcome.attempts,
                ));
            });
            Ok(InspectRemoteInviteResponse { pending: Some(info) })
        }
        Err(err) => {
            backend.0.peers.record_diagnostic(dial::diagnostic_event(
                "dial",
                None,
                None,
                err.stage,
                false,
                err.elapsed_ms,
                Some(err.failure.code.clone()),
                err.failure.message.clone(),
                err.attempts,
            ));
            Err(err.failure)
        }
    }
}

struct VerifiedTarget {
    selected_addr: SocketAddr,
    peer_id: String,
    initiator_name: String,
    capabilities: Vec<String>,
    attempts: Vec<AddressAttempt>,
    elapsed_ms: u64,
    pre_verified: bool,
}

/// Atomically claims B's unique inbound slot, runs Pair (reusing preflight when approving a
/// staged invite, falling back to full candidate racing if needed) -> initial PeerConnect,
/// and starts the background maintainer loop.
pub(crate) async fn join_session(
    backend: &BackendHandle,
    req: JoinRemoteSessionRequest,
) -> std::result::Result<PeerSessionInfo, Failure> {
    let (invite_uri, staged) = match req.target {
        Some(join_remote_session_request::Target::PendingPeerId(expected_peer_id)) => {
            let staged = backend.0.peers.mutate_if(|store| {
                let Some(pending) = store.pending_inbound.clone() else {
                    return (
                        Err(Failure::with_message(
                            FailureCode::InviteInvalid,
                            "no pending remote invite to approve; inspect an invite first",
                        )),
                        &[],
                    );
                };
                if Instant::now() >= pending.expires_deadline {
                    store.pending_inbound = None;
                    return (Err(Failure::new(FailureCode::InviteExpired)), &[StateTopic::Peers][..]);
                }
                if !expected_peer_id.is_empty() && expected_peer_id != pending.info.peer_id {
                    return (
                        Err(Failure::with_message(
                            FailureCode::IncompatiblePeer,
                            "pending invite changed; review the current invite before approving",
                        )),
                        &[],
                    );
                }
                (Ok(pending), &[])
            })?;
            (staged.invite_uri.clone(), Some(staged))
        }
        Some(join_remote_session_request::Target::Invite(invite)) => (invite, None),
        None => {
            return Err(Failure::with_message(
                FailureCode::InvalidArguments,
                "join request must specify an invite URI or pending peer ID",
            ));
        }
    };

    let payload = decode_invite_envelope(&invite_uri).map_err(|e| {
        let failure = Failure::caused_by(FailureCode::InviteInvalid, e.as_ref());
        backend.0.peers.record_diagnostic(dial::diagnostic_event(
            "dial",
            staged.as_ref().map(|s| s.info.peer_id.clone()),
            None,
            DialStage::Filter,
            false,
            0,
            Some(failure.code.clone()),
            failure.message.clone(),
            Vec::new(),
        ));
        failure
    })?;
    let helper_node_name = if req.node_name.trim().is_empty() {
        backend.0.shell.node_name().to_string()
    } else {
        req.node_name.trim().to_string()
    };

    // Atomically reserve B's single inbound slot BEFORE any network I/O to prevent concurrent double-join.
    let shutdown = CancellationToken::new();
    let slot_id = backend.0.peers.mutate_if(|store| {
        let res = store.reserve_inbound(
            payload.hint.clone().unwrap_or_default(),
            helper_node_name.clone(),
            payload.fp.clone(),
            shutdown.clone(),
        );
        let topics: &'static [StateTopic] = if res.is_ok() { &[StateTopic::Peers] } else { &[] };
        (res, topics)
    })?;

    let result = tokio::select! {
        biased;
        _ = shutdown.cancelled() => Err(Failure::new(FailureCode::PeerClosed)),
        res = join_inner(backend, slot_id, payload, staged, helper_node_name, shutdown.clone()) => res,
    };
    if result.is_err() {
        backend.0.peers.mutate(&[StateTopic::Peers], |store| {
            store.release_inbound_if_slot(slot_id);
        });
    }
    result
}

async fn resolve_target(
    backend: &BackendHandle,
    payload: &InvitePayload,
    staged: Option<StagedInboundInvite>,
) -> std::result::Result<VerifiedTarget, Failure> {
    if let Some(staged) = staged {
        let caps = intersect_capabilities(&staged.info.capabilities, &default_capabilities());
        return Ok(VerifiedTarget {
            selected_addr: staged.selected_addr,
            peer_id: staged.info.peer_id,
            initiator_name: staged.info.initiator_name,
            capabilities: caps,
            attempts: staged.info.attempts,
            elapsed_ms: 0,
            pre_verified: true,
        });
    }
    let outcome = dial::preflight_over_candidates(payload).await.map_err(|err| {
        backend.0.peers.record_diagnostic(dial::diagnostic_event(
            "dial",
            None,
            None,
            err.stage,
            false,
            err.elapsed_ms,
            Some(err.failure.code.clone()),
            err.failure.message.clone(),
            err.attempts,
        ));
        err.failure
    })?;
    let caps = intersect_capabilities(&outcome.response.requested_capabilities, &default_capabilities());
    Ok(VerifiedTarget {
        selected_addr: outcome.addr,
        peer_id: outcome.response.peer_id,
        initiator_name: outcome.response.initiator_name,
        capabilities: caps,
        attempts: outcome.attempts,
        elapsed_ms: outcome.elapsed_ms,
        pre_verified: false,
    })
}

async fn join_inner(
    backend: &BackendHandle,
    slot_id: u64,
    payload: InvitePayload,
    staged: Option<StagedInboundInvite>,
    helper_node_name: String,
    shutdown: CancellationToken,
) -> std::result::Result<PeerSessionInfo, Failure> {
    let mut target = resolve_target(backend, &payload, staged).await?;

    // Connect for pairing; if a staged address became unreachable since inspect, fall back once to full race.
    let pair_started = Instant::now();
    let pair_stream = match dial::connect_pinned_tls(target.selected_addr, &payload.fp).await {
        Ok((stream, _)) => stream,
        Err(first_err) if target.pre_verified => {
            target = resolve_target(backend, &payload, None).await?;
            match dial::connect_pinned_tls(target.selected_addr, &payload.fp).await {
                Ok((stream, _)) => stream,
                Err(_) => {
                    let (attempt, failure) = first_err.into_attempt(target.selected_addr);
                    backend.0.peers.record_diagnostic(dial::diagnostic_event(
                        "dial",
                        Some(target.peer_id.clone()),
                        Some(target.selected_addr.to_string()),
                        attempt.stage(),
                        false,
                        attempt.elapsed_ms,
                        Some(failure.code.clone()),
                        format!("pairing dial failed: {}", failure.message),
                        vec![attempt],
                    ));
                    return Err(failure);
                }
            }
        }
        Err(err) => {
            let (attempt, failure) = err.into_attempt(target.selected_addr);
            backend.0.peers.record_diagnostic(dial::diagnostic_event(
                "dial",
                Some(target.peer_id.clone()),
                Some(target.selected_addr.to_string()),
                attempt.stage(),
                false,
                attempt.elapsed_ms,
                Some(failure.code.clone()),
                format!("pairing dial failed: {}", failure.message),
                vec![attempt],
            ));
            return Err(failure);
        }
    };

    let mut pair_wire = framed_with_limit(pair_stream, PEER_PREAUTH_MAX_FRAME_BYTES);
    pair_wire
        .send(envelope(
            Uuid::new_v4().simple().to_string(),
            Payload::PeerPairRequest(PeerPairRequest {
                invite_secret: payload.secret,
                peer_id: target.peer_id.clone(),
                peer_protocol_version: PEER_PROTOCOL_VERSION,
                helper_node_name: helper_node_name.clone(),
                accepted_capabilities: target.capabilities.clone(),
            }),
        ))
        .await
        .map_err(|e| Failure::caused_by(FailureCode::ConnectionFailed, &e))?;
    let pair_env = tokio::time::timeout(PEER_PREAUTH_TIMEOUT, read_envelope(&mut pair_wire))
        .await
        .map_err(|_| Failure::with_message(FailureCode::ConnectionTimeout, "pairing timed out"))?
        .map_err(|e| Failure::caused_by(FailureCode::ConnectionFailed, &e))?;
    let pair_resp = match pair_env.payload.unwrap() {
        Payload::PeerPairResponse(resp) => resp,
        Payload::Failure(failure) => {
            backend.0.peers.record_diagnostic(dial::diagnostic_event(
                "dial",
                Some(target.peer_id.clone()),
                Some(target.selected_addr.to_string()),
                DialStage::Auth,
                false,
                pair_started.elapsed().as_millis() as u64,
                Some(failure.code.clone()),
                format!("pairing rejected: {}", failure.message),
                target.attempts,
            ));
            return Err(failure);
        }
        _ => {
            return Err(Failure::with_message(
                FailureCode::InternalError,
                "unexpected pair response",
            ));
        }
    };
    drop(pair_wire);

    let mut negotiated_sorted = pair_resp.negotiated_capabilities.clone();
    negotiated_sorted.sort();
    negotiated_sorted.dedup();
    if pair_resp.peer_id != target.peer_id || negotiated_sorted != target.capabilities {
        return Err(Failure::with_message(
            FailureCode::IncompatiblePeer,
            "pair response peer_id or capabilities did not match approved invite",
        ));
    }

    backend.0.peers.mutate(&[StateTopic::Peers], |store| {
        store.commit_inbound_pair(
            slot_id,
            pair_resp.peer_id.clone(),
            target.initiator_name.clone(),
            target.selected_addr,
            pair_resp.peer_credential.clone(),
            pair_resp.negotiated_capabilities.clone(),
        )
    })?;

    let (wire, conn_gen, connect_ms) = match open_and_authenticate_connection(
        backend,
        slot_id,
        target.selected_addr,
        &payload.fp,
        &pair_resp.peer_id,
        &pair_resp.peer_credential,
        &helper_node_name,
        false,
        0,
    )
    .await
    {
        Ok(ok) => ok,
        Err(err) => {
            let (attempt, failure) = err.into_attempt(target.selected_addr);
            backend.0.peers.record_diagnostic(dial::diagnostic_event(
                "dial",
                Some(pair_resp.peer_id.clone()),
                Some(target.selected_addr.to_string()),
                attempt.stage(),
                false,
                attempt.elapsed_ms,
                Some(failure.code.clone()),
                format!("initial connect failed: {}", failure.message),
                vec![attempt],
            ));
            return Err(failure);
        }
    };

    let info = backend.0.peers.mutate(&[StateTopic::Peers], |store| {
        store.record_diagnostic(dial::diagnostic_event(
            "dial",
            Some(pair_resp.peer_id.clone()),
            Some(target.selected_addr.to_string()),
            DialStage::Auth,
            true,
            target.elapsed_ms + connect_ms,
            None,
            format!("connected to {} via {}", target.initiator_name, target.selected_addr),
            target.attempts,
        ));
        store
            .inbound
            .as_ref()
            .filter(|i| i.slot_id == slot_id && i.allow_reconnect)
            .map(InboundAssist::to_info)
            .ok_or_else(|| Failure::new(FailureCode::PeerClosed))
    })?;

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
) -> std::result::Result<(ClientPeerWire, u64, u64), dial::DialError> {
    let started = Instant::now();
    let elapsed = || started.elapsed().as_millis() as u64;
    let auth_err = |failure: Failure| dial::DialError {
        stage: DialStage::Auth,
        failure,
        elapsed_ms: elapsed(),
    };

    let (tls_stream, _) = dial::connect_pinned_tls(addr, fingerprint).await?;
    let mut wire = framed_with_limit(tls_stream, PEER_PREAUTH_MAX_FRAME_BYTES);
    wire.send(envelope(
        Uuid::new_v4().simple().to_string(),
        Payload::PeerConnectRequest(PeerConnectRequest {
            peer_id: peer_id.to_string(),
            peer_credential: credential.to_string(),
            paused,
            pause_revision,
            helper_node_name: helper_node_name.to_string(),
        }),
    ))
    .await
    .map_err(|e| auth_err(Failure::caused_by(FailureCode::ConnectionFailed, &e)))?;

    let resp = tokio::time::timeout(PEER_PREAUTH_TIMEOUT, read_envelope(&mut wire))
        .await
        .map_err(|_| {
            auth_err(Failure::with_message(
                FailureCode::ConnectionTimeout,
                "peer connect timed out",
            ))
        })?
        .map_err(|e| auth_err(Failure::caused_by(FailureCode::ConnectionFailed, &e)))?;

    match resp.payload.unwrap() {
        Payload::PeerConnected(_) => {
            wire.codec_mut().set_max_frame_bytes(MAX_FRAME_BYTES);
            let conn_gen = next_conn_gen();
            backend
                .0
                .peers
                .mutate(&[StateTopic::Peers], |store| {
                    store.commit_inbound_connect(slot_id, peer_id, conn_gen)
                })
                .map_err(auth_err)?;
            Ok((wire, conn_gen, elapsed()))
        }
        Payload::Failure(failure) => Err(auth_err(failure)),
        _ => Err(auth_err(Failure::with_message(
            FailureCode::InternalError,
            "unexpected peer connect response",
        ))),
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
            let Some(peer_id) = backend.0.peers.mutate_if(|store| {
                let res = store.mark_inbound_offline(slot_id, conn_gen, backend.0.peers.timings.reconnect_window);
                let topics: &'static [StateTopic] = if res.is_some() { &[StateTopic::Peers] } else { &[] };
                (res, topics)
            }) else {
                return;
            };
            let _ = backend.0.shell.terminate_owner(&peer_id);
        }

        let mut backoff = Duration::from_secs(1);
        loop {
            let reconnect_params = backend.0.peers.read(|store| {
                let inbound = store.inbound.as_ref().filter(|i| i.slot_id == slot_id)?;
                if !inbound.allow_reconnect || inbound.state != PeerState::Offline {
                    return Some(None);
                }
                if inbound.offline_deadline.is_some_and(|d| Instant::now() >= d) {
                    return Some(Some(None));
                }
                Some(Some(Some((
                    inbound.remote_addr,
                    inbound.fingerprint.clone(),
                    inbound.peer_id.clone(),
                    inbound.credential.clone(),
                    inbound.helper_node_name.clone(),
                    inbound.local_paused,
                    inbound.pause_revision,
                ))))
            });
            let Some(Some(active_params)) = reconnect_params else {
                return;
            };
            let Some((Some(addr), fp, peer_id, Some(cred), node_name, paused, rev)) = active_params else {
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
                Ok((wire, conn_gen, elapsed_ms)) => {
                    backend.0.peers.mutate(&[StateTopic::Peers], |store| {
                        store.record_activity("session", &peer_id, "reconnected", format!("reconnected to {addr}"));
                        store.record_diagnostic(dial::diagnostic_event(
                            "reconnect",
                            Some(peer_id.clone()),
                            Some(addr.to_string()),
                            DialStage::Auth,
                            true,
                            elapsed_ms,
                            None,
                            format!("reconnected to {addr} ({elapsed_ms}ms)"),
                            vec![AddressAttempt {
                                address: addr.to_string(),
                                kind: classify_ip(addr.ip()) as i32,
                                stage: DialStage::Auth as i32,
                                ok: true,
                                elapsed_ms,
                                error_code: None,
                                error_message: None,
                            }],
                        ));
                    });
                    current = Some((wire, conn_gen));
                    break;
                }
                Err(err)
                    if err.failure.is(FailureCode::PeerClosed)
                        || err.failure.is(FailureCode::PeerCredentialInvalid) =>
                {
                    let (attempt, failure) = err.into_attempt(addr);
                    backend.0.peers.record_diagnostic(dial::diagnostic_event(
                        "reconnect",
                        Some(peer_id.clone()),
                        Some(addr.to_string()),
                        attempt.stage(),
                        false,
                        attempt.elapsed_ms,
                        Some(failure.code.clone()),
                        format!("reconnect rejected by initiator: {}", failure.message),
                        vec![attempt],
                    ));
                    let _ = backend
                        .0
                        .peers
                        .close_inbound_assist_slot(&backend, Some(slot_id), "revoked_by_initiator")
                        .await;
                    return;
                }
                Err(err) => {
                    let (attempt, failure) = err.into_attempt(addr);
                    let stage_name = dial::stage_label(attempt.stage());
                    backend.0.peers.mutate(&[StateTopic::Peers], |store| {
                        store.record_activity(
                            "reconnect",
                            &peer_id,
                            &failure.code,
                            format!(
                                "reconnect to {addr} failed at {stage_name} ({}ms): {}",
                                attempt.elapsed_ms, failure.message
                            ),
                        );
                        store.record_diagnostic(dial::diagnostic_event(
                            "reconnect",
                            Some(peer_id.clone()),
                            Some(addr.to_string()),
                            attempt.stage(),
                            false,
                            attempt.elapsed_ms,
                            Some(failure.code.clone()),
                            format!("reconnect failed at {stage_name}: {}", failure.message),
                            vec![attempt],
                        ));
                    });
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

    let attached = backend.0.peers.mutate(&[], |store| {
        let Some(inbound) = store.inbound.as_mut() else {
            return false;
        };
        if inbound.conn_gen != conn_gen || !inbound.allow_reconnect {
            return false;
        }
        inbound.channel = Some(channel.clone());
        true
    });
    if !attached {
        return true;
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
            _ = cancel.cancelled() => break,
            _ = hb_interval.tick() => {
                if last_ack.elapsed() >= HEARTBEAT_IDLE_TIMEOUT {
                    break;
                }
                let hb = backend.0.peers.read(|store| {
                    store.inbound.as_ref().filter(|i| i.conn_gen == conn_gen).map(|i| PeerHeartbeat {
                        paused: i.local_paused,
                        pause_revision: i.pause_revision,
                    })
                });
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
                    Payload::PeerHeartbeatAck(_) => last_ack = Instant::now(),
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

async fn handle_incoming_rpc(
    backend: BackendHandle,
    channel: PeerChannel,
    conn_gen: u64,
    request_id: String,
    payload: Payload,
) {
    let payload = match PeerCommand::from_payload(payload) {
        Ok(command) => {
            let cap = command.required_capability();
            let counts_as_activity = command.counts_as_activity();
            let audit = command.audit_target();
            let auth = backend.0.peers.mutate(&[], |store| {
                store.authorize_inbound(conn_gen, &[cap], counts_as_activity)
            });
            let reply = match auth {
                Ok(_) => {
                    let res = command.execute_local(&backend).await;
                    if counts_as_activity || audit.is_some() {
                        backend.0.peers.mutate(&[StateTopic::Peers], |store| {
                            if counts_as_activity {
                                store.finish_inbound_op(conn_gen, res.is_ok());
                            }
                            if let Some((action, target, detail)) = audit {
                                store.record_activity(
                                    action,
                                    target,
                                    if res.is_ok() { "ok" } else { "failed" },
                                    detail,
                                );
                            }
                        });
                    }
                    res.unwrap_or_else(Payload::Failure)
                }
                Err(failure) => Payload::Failure(failure),
            };
            let _ = channel.send_rpc(envelope(request_id, reply)).await;
            return;
        }
        Err(other) => *other,
    };

    let reply = match payload {
        Payload::PeerExecuteRequest(req) => {
            let caps: &[&str] = if req.instance_id == backend.0.shell.instance_id() {
                &["shell", "exec"]
            } else {
                &["exec"]
            };
            let peer_id = match backend
                .0
                .peers
                .mutate(&[], |store| store.authorize_inbound(conn_gen, caps, true))
            {
                Ok(id) => id,
                Err(failure) => {
                    let _ = channel.send_rpc(envelope(request_id, Payload::Failure(failure))).await;
                    return;
                }
            };

            let (tx, mut rx) = mpsc::unbounded_channel();
            let sink = executions::ExecutionSink::Peer { tx };
            let target_id = req.instance_id.clone();
            if let Err(failure) =
                executions::dispatch_local(&backend, &req.instance_id, req.code, req.filename, Some(peer_id), sink)
            {
                backend.0.peers.mutate(&[StateTopic::Peers], |store| {
                    store.finish_inbound_op(conn_gen, false);
                    store.record_activity("exec", target_id, "rejected", failure.message.clone());
                });
                let _ = channel.send_rpc(envelope(request_id, Payload::Failure(failure))).await;
                return;
            }

            backend.0.peers.mutate(&[StateTopic::Peers], |store| {
                store.record_activity("exec", &target_id, "started", format!("executing on {target_id}"));
            });

            let mut completed_run = false;
            while let Some(event) = rx.recv().await {
                let still_forwarding = backend.0.peers.read(|store| store.is_inbound_forwarding(conn_gen));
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
                        backend.0.peers.mutate(&[StateTopic::Peers], |store| {
                            store.record_activity(
                                "exec",
                                &target_id,
                                if succeeded { "succeeded" } else { "failed" },
                                resp.error
                                    .as_ref()
                                    .map(|e| e.message.clone())
                                    .unwrap_or_else(|| "completed".into()),
                            );
                        });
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
            backend.0.peers.mutate(&[StateTopic::Peers], |store| {
                store.finish_inbound_op(conn_gen, completed_run);
            });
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
    let (info, peer_id, channel, rev) = backend.0.peers.mutate_if(|store| {
        let res = store.set_inbound_paused(paused);
        let topics: &'static [StateTopic] = if res.is_ok() { &[StateTopic::Peers] } else { &[] };
        (res, topics)
    })?;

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
