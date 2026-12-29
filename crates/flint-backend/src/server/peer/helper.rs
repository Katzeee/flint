//! Helper-side (B) pinned TLS 1.3 Happy Eyeballs connector, single inbound session lifecycle,
//! structured per-address dial diagnostics, and incoming RPC dispatch.

use super::{commands::PeerCommand, *};
use crate::store::now as iso_now;
use flint_contracts::{
    protocol::{
        AddressAttempt, DialStage, ExecutionOutputUpdate, Failure, FailureCode, InspectRemoteInviteResponse,
        JoinRemoteSessionRequest, NetworkAddressKind, PeerConnectRequest, PeerExecuteResponse, PeerHeartbeat,
        PeerPairRequest, PeerPreflightRequest, PeerPreflightResponse, PeerSessionInfo, PeerState, PeerStateUpdate,
        RemoteDiagnosticEvent, StateTopic,
    },
    remote::{
        InvitePayload, PEER_PREAUTH_MAX_FRAME_BYTES, PEER_PREAUTH_TIMEOUT, PEER_PROTOCOL_VERSION, PeerAddressError,
        decode_invite_envelope, default_capabilities, intersect_capabilities, parse_peer_addr_checked,
    },
};
use futures_util::StreamExt;
use std::net::SocketAddr;
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;

type ClientPeerWire = flint_contracts::protocol::framing::Wire<TlsStream<TcpStream>>;

/// Happy Eyeballs stagger between launching candidate address dials.
/// Fast failures (such as connection refused) launch the next candidate immediately without waiting.
const HAPPY_EYEBALLS_STAGGER: Duration = Duration::from_millis(250);

struct DialError {
    stage: DialStage,
    failure: Failure,
    elapsed_ms: u64,
}

impl DialError {
    fn into_attempt(self, address: String, kind: NetworkAddressKind) -> (AddressAttempt, Failure) {
        let attempt = AddressAttempt {
            address,
            kind: kind as i32,
            stage: self.stage as i32,
            ok: false,
            elapsed_ms: self.elapsed_ms,
            error_code: Some(self.failure.code.clone()),
            error_message: Some(self.failure.message.clone()),
        };
        (attempt, self.failure)
    }
}

fn classify_tcp_error(addr: SocketAddr, err: &io::Error) -> Failure {
    match err.kind() {
        io::ErrorKind::ConnectionRefused => Failure::with_message(
            FailureCode::ConnectionRefused,
            format!("connection refused by {addr}; remote Flint may not be listening on this port"),
        ),
        io::ErrorKind::TimedOut => Failure::with_message(
            FailureCode::ConnectionTimeout,
            format!("TCP connection to {addr} timed out: {err}"),
        ),
        _ => Failure::with_message(
            FailureCode::ConnectionFailed,
            format!("TCP connection to {addr} failed: {err}"),
        ),
    }
}

fn classify_tls_client_error(addr: SocketAddr, err: &io::Error) -> (DialStage, Failure) {
    if let Some(tls_err) = err.get_ref().and_then(|e| e.downcast_ref::<rustls::Error>()) {
        match tls_err {
            rustls::Error::InvalidCertificate(rustls::CertificateError::Other(other)) => {
                if let Some(mismatch) = other.0.downcast_ref::<tls::FingerprintMismatchError>() {
                    return (
                        DialStage::Identity,
                        Failure::with_message(FailureCode::TlsIdentityMismatch, format!("{mismatch} on {addr}")),
                    );
                }
                return (
                    DialStage::Identity,
                    Failure::with_message(
                        FailureCode::TlsIdentityMismatch,
                        format!("TLS identity verification failed on {addr}: {err}"),
                    ),
                );
            }
            rustls::Error::InvalidCertificate(_) => {
                return (
                    DialStage::Identity,
                    Failure::with_message(
                        FailureCode::TlsIdentityMismatch,
                        format!("TLS certificate verification failed on {addr}: {err}"),
                    ),
                );
            }
            _ => {}
        }
    }
    (
        DialStage::Tls,
        Failure::with_message(
            FailureCode::TlsHandshakeFailed,
            format!("TLS handshake failed on {addr}: {err}"),
        ),
    )
}

async fn connect_pinned_tls(
    addr: SocketAddr,
    fingerprint: &str,
) -> std::result::Result<(TlsStream<TcpStream>, u64), DialError> {
    let started = Instant::now();
    let connector = tls::connector_for_fingerprint(fingerprint.to_string()).map_err(|e| DialError {
        stage: DialStage::Tls,
        failure: Failure::caused_by(FailureCode::TlsHandshakeFailed, e.as_ref()),
        elapsed_ms: started.elapsed().as_millis() as u64,
    })?;

    let tcp = tokio::time::timeout(PEER_PREAUTH_TIMEOUT, TcpStream::connect(addr))
        .await
        .map_err(|_| DialError {
            stage: DialStage::Tcp,
            failure: Failure::with_message(
                FailureCode::ConnectionTimeout,
                format!("TCP connection to {addr} timed out"),
            ),
            elapsed_ms: started.elapsed().as_millis() as u64,
        })?
        .map_err(|e| DialError {
            stage: DialStage::Tcp,
            failure: classify_tcp_error(addr, &e),
            elapsed_ms: started.elapsed().as_millis() as u64,
        })?;

    let tls_stream = tokio::time::timeout(PEER_PREAUTH_TIMEOUT, connector.connect(tls::server_name(), tcp))
        .await
        .map_err(|_| DialError {
            stage: DialStage::Tls,
            failure: Failure::with_message(
                FailureCode::ConnectionTimeout,
                format!("TLS handshake with {addr} timed out"),
            ),
            elapsed_ms: started.elapsed().as_millis() as u64,
        })?
        .map_err(|e| {
            let (stage, failure) = classify_tls_client_error(addr, &e);
            DialError {
                stage,
                failure,
                elapsed_ms: started.elapsed().as_millis() as u64,
            }
        })?;

    Ok((tls_stream, started.elapsed().as_millis() as u64))
}

struct PreflightProbeError {
    attempt: AddressAttempt,
    failure: Failure,
    /// Authoritative protocol rejection returned by the fingerprint-verified initiator.
    authoritative: bool,
}

struct PreflightOutcome {
    addr: SocketAddr,
    response: PeerPreflightResponse,
    attempts: Vec<AddressAttempt>,
    elapsed_ms: u64,
}

struct PreflightFailure {
    failure: Failure,
    stage: DialStage,
    attempts: Vec<AddressAttempt>,
    elapsed_ms: u64,
}

async fn probe_candidate(
    addr: SocketAddr,
    fp: String,
    secret: String,
    supported: Vec<String>,
) -> std::result::Result<(SocketAddr, PeerPreflightResponse, AddressAttempt), PreflightProbeError> {
    let started = Instant::now();
    let kind = network::classify_ip(addr.ip());
    let address = addr.to_string();

    let (tls_stream, _) = match connect_pinned_tls(addr, &fp).await {
        Ok(ok) => ok,
        Err(err) => {
            let (attempt, failure) = err.into_attempt(address, kind);
            return Err(PreflightProbeError {
                attempt,
                failure,
                authoritative: false,
            });
        }
    };

    let mut wire = framed_with_limit(tls_stream, PEER_PREAUTH_MAX_FRAME_BYTES);
    let req_id = Uuid::new_v4().simple().to_string();
    let request = PeerPreflightRequest {
        invite_secret: secret,
        peer_protocol_version: PEER_PROTOCOL_VERSION,
        flint_version: env!("CARGO_PKG_VERSION").to_string(),
        supported_capabilities: supported,
    };
    if let Err(err) = wire
        .send(envelope(req_id, Payload::PeerPreflightRequest(request)))
        .await
    {
        let failure = Failure::with_message(
            FailureCode::ConnectionFailed,
            format!("failed sending preflight to {address}: {err}"),
        );
        return Err(PreflightProbeError {
            attempt: AddressAttempt {
                address,
                kind: kind as i32,
                stage: DialStage::Auth as i32,
                ok: false,
                elapsed_ms: started.elapsed().as_millis() as u64,
                error_code: Some(failure.code.clone()),
                error_message: Some(failure.message.clone()),
            },
            failure,
            authoritative: false,
        });
    }

    let resp = match tokio::time::timeout(PEER_PREAUTH_TIMEOUT, read_envelope(&mut wire)).await {
        Ok(Ok(env)) => env,
        Ok(Err(err)) => {
            let failure = Failure::with_message(
                FailureCode::ConnectionFailed,
                format!("failed reading preflight response from {address}: {err}"),
            );
            return Err(PreflightProbeError {
                attempt: AddressAttempt {
                    address,
                    kind: kind as i32,
                    stage: DialStage::Auth as i32,
                    ok: false,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    error_code: Some(failure.code.clone()),
                    error_message: Some(failure.message.clone()),
                },
                failure,
                authoritative: false,
            });
        }
        Err(_) => {
            let failure = Failure::with_message(
                FailureCode::ConnectionTimeout,
                format!("preflight timed out on {address}"),
            );
            return Err(PreflightProbeError {
                attempt: AddressAttempt {
                    address,
                    kind: kind as i32,
                    stage: DialStage::Auth as i32,
                    ok: false,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    error_code: Some(failure.code.clone()),
                    error_message: Some(failure.message.clone()),
                },
                failure,
                authoritative: false,
            });
        }
    };

    let elapsed_ms = started.elapsed().as_millis() as u64;
    match resp.payload.unwrap() {
        Payload::PeerPreflightResponse(ok) => Ok((
            addr,
            ok,
            AddressAttempt {
                address,
                kind: kind as i32,
                stage: DialStage::Auth as i32,
                ok: true,
                elapsed_ms,
                error_code: None,
                error_message: None,
            },
        )),
        Payload::Failure(failure) => Err(PreflightProbeError {
            attempt: AddressAttempt {
                address,
                kind: kind as i32,
                stage: DialStage::Auth as i32,
                ok: false,
                elapsed_ms,
                error_code: Some(failure.code.clone()),
                error_message: Some(failure.message.clone()),
            },
            failure,
            authoritative: true,
        }),
        _ => {
            let failure = Failure::with_message(FailureCode::InternalError, "unexpected preflight response");
            Err(PreflightProbeError {
                attempt: AddressAttempt {
                    address,
                    kind: kind as i32,
                    stage: DialStage::Auth as i32,
                    ok: false,
                    elapsed_ms,
                    error_code: Some(failure.code.clone()),
                    error_message: Some(failure.message.clone()),
                },
                failure,
                authoritative: true,
            })
        }
    }
}

fn failure_signal_rank(code: &str) -> u8 {
    match code {
        "invite_invalid" | "invite_expired" | "incompatible_peer" => 0,
        "tls_identity_mismatch" => 1,
        "tls_handshake_failed" => 2,
        "connection_refused" => 3,
        "connection_timeout" => 4,
        "address_policy_blocked" => 5,
        "connection_failed" => 6,
        _ => 7,
    }
}

fn stage_label(stage: DialStage) -> &'static str {
    match stage {
        DialStage::Filter => "filter",
        DialStage::Tcp => "tcp",
        DialStage::Tls => "tls",
        DialStage::Identity => "identity",
        DialStage::Auth => "auth",
    }
}

fn format_attempts_summary(attempts: &[AddressAttempt]) -> String {
    attempts
        .iter()
        .map(|attempt| {
            let stage = stage_label(attempt.stage());
            if attempt.ok {
                format!("{} [{stage}, {}ms]: ok", attempt.address, attempt.elapsed_ms)
            } else {
                let code = attempt.error_code.as_deref().unwrap_or("error");
                format!("{} [{stage}, {}ms]: {code}", attempt.address, attempt.elapsed_ms)
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn collect_ordered_attempts(slots: Vec<Option<AddressAttempt>>) -> Vec<AddressAttempt> {
    slots.into_iter().flatten().collect()
}

/// Races all allowed candidate addresses in Happy Eyeballs style, recording structured per-address
/// attempt stages, latency, and fine-grained error codes instead of retaining only the last error.
async fn preflight_over_candidates(payload: &InvitePayload) -> std::result::Result<PreflightOutcome, PreflightFailure> {
    let started = Instant::now();
    let supported = default_capabilities();
    let mut attempt_slots: Vec<Option<AddressAttempt>> = vec![None; payload.addrs.len()];
    let mut dial_queue: VecDeque<(usize, SocketAddr)> = VecDeque::new();
    let mut best_failure: Option<(u8, DialStage, Failure)> = None;

    let mut consider_failure = |stage: DialStage, failure: Failure| {
        let rank = failure_signal_rank(&failure.code);
        if best_failure.as_ref().is_none_or(|(best_rank, _, _)| rank < *best_rank) {
            best_failure = Some((rank, stage, failure));
        }
    };

    for (idx, raw) in payload.addrs.iter().enumerate() {
        match parse_peer_addr_checked(raw) {
            Ok(addr) => dial_queue.push_back((idx, addr)),
            Err(PeerAddressError::PolicyBlocked { ip }) => {
                let failure = Failure::with_message(
                    FailureCode::AddressPolicyBlocked,
                    format!("{raw} is outside allowed private or Tailscale network ranges"),
                );
                attempt_slots[idx] = Some(AddressAttempt {
                    address: raw.clone(),
                    kind: network::classify_ip(ip) as i32,
                    stage: DialStage::Filter as i32,
                    ok: false,
                    elapsed_ms: 0,
                    error_code: Some(failure.code.clone()),
                    error_message: Some(failure.message.clone()),
                });
                consider_failure(DialStage::Filter, failure);
            }
            Err(err) => {
                let failure = Failure::with_message(FailureCode::InviteInvalid, err.to_string());
                attempt_slots[idx] = Some(AddressAttempt {
                    address: raw.clone(),
                    kind: NetworkAddressKind::Unknown as i32,
                    stage: DialStage::Filter as i32,
                    ok: false,
                    elapsed_ms: 0,
                    error_code: Some(failure.code.clone()),
                    error_message: Some(failure.message.clone()),
                });
                consider_failure(DialStage::Filter, failure);
            }
        }
    }

    if dial_queue.is_empty() {
        let attempts = collect_ordered_attempts(attempt_slots);
        let (_, stage, primary) = best_failure.unwrap_or_else(|| {
            (
                u8::MAX,
                DialStage::Filter,
                Failure::with_message(FailureCode::ConnectionFailed, "no candidate addresses in invite"),
            )
        });
        let failure = Failure {
            code: primary.code,
            message: format!("{} ({})", primary.message, format_attempts_summary(&attempts)),
        };
        return Err(PreflightFailure {
            failure,
            stage,
            attempts,
            elapsed_ms: started.elapsed().as_millis() as u64,
        });
    }

    let mut in_flight = JoinSet::new();
    let launch_next = |queue: &mut VecDeque<(usize, SocketAddr)>, set: &mut JoinSet<_>| -> bool {
        if let Some((idx, addr)) = queue.pop_front() {
            let fp = payload.fp.clone();
            let secret = payload.secret.clone();
            let caps = supported.clone();
            set.spawn(async move { (idx, probe_candidate(addr, fp, secret, caps).await) });
            true
        } else {
            false
        }
    };

    // Launch the highest-priority candidate immediately.
    launch_next(&mut dial_queue, &mut in_flight);
    let stagger = tokio::time::sleep(HAPPY_EYEBALLS_STAGGER);
    tokio::pin!(stagger);

    while !in_flight.is_empty() || !dial_queue.is_empty() {
        let has_more = !dial_queue.is_empty();
        tokio::select! {
            _ = &mut stagger, if has_more => {
                launch_next(&mut dial_queue, &mut in_flight);
                stagger.as_mut().reset(Instant::now() + HAPPY_EYEBALLS_STAGGER);
            }
            joined = in_flight.join_next(), if !in_flight.is_empty() => {
                let Some(joined) = joined else {
                    break;
                };
                match joined {
                    Ok((idx, Ok((addr, response, attempt)))) => {
                        attempt_slots[idx] = Some(attempt);
                        in_flight.abort_all();
                        let attempts = collect_ordered_attempts(attempt_slots);
                        return Ok(PreflightOutcome {
                            addr,
                            response,
                            attempts,
                            elapsed_ms: started.elapsed().as_millis() as u64,
                        });
                    }
                    Ok((idx, Err(probe_err))) => {
                        let stage = probe_err.attempt.stage();
                        attempt_slots[idx] = Some(probe_err.attempt);
                        if probe_err.authoritative {
                            in_flight.abort_all();
                            let attempts = collect_ordered_attempts(attempt_slots);
                            return Err(PreflightFailure {
                                failure: probe_err.failure,
                                stage,
                                attempts,
                                elapsed_ms: started.elapsed().as_millis() as u64,
                            });
                        }
                        consider_failure(stage, probe_err.failure);
                        // Fast failure: immediately launch the next queued candidate instead of waiting.
                        if launch_next(&mut dial_queue, &mut in_flight) {
                            stagger.as_mut().reset(Instant::now() + HAPPY_EYEBALLS_STAGGER);
                        }
                    }
                    Err(_) => {}
                }
            }
        }
    }

    let attempts = collect_ordered_attempts(attempt_slots);
    let (_, stage, primary) = best_failure.unwrap_or_else(|| {
        (
            u8::MAX,
            DialStage::Tcp,
            Failure::with_message(FailureCode::ConnectionFailed, "cannot reach any invite address"),
        )
    });
    let summary = format_attempts_summary(&attempts);
    let message = if attempts.len() > 1 {
        format!("all {} addresses failed: {summary}", attempts.len())
    } else if !summary.is_empty() {
        format!("{} ({summary})", primary.message)
    } else {
        primary.message
    };
    Err(PreflightFailure {
        failure: Failure {
            code: primary.code,
            message,
        },
        stage,
        attempts,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

pub(crate) async fn inspect_invite(
    backend: &BackendHandle,
    invite_uri: &str,
) -> std::result::Result<InspectRemoteInviteResponse, Failure> {
    let payload = decode_invite_envelope(invite_uri).map_err(|e| {
        let failure = Failure::caused_by(FailureCode::InviteInvalid, e.as_ref());
        backend.0.peers.record_diagnostic(
            backend,
            RemoteDiagnosticEvent {
                timestamp: iso_now(),
                operation: "dial".into(),
                peer_id: None,
                remote_address: None,
                stage: DialStage::Filter as i32,
                ok: false,
                elapsed_ms: 0,
                error_code: Some(failure.code.clone()),
                summary: failure.message.clone(),
                attempts: Vec::new(),
            },
        );
        failure
    })?;

    match preflight_over_candidates(&payload).await {
        Ok(outcome) => {
            let selected_address = outcome.addr.to_string();
            let pending = PendingInboundInvite {
                invite_uri: invite_uri.trim().to_string(),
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
            {
                let mut store = backend.0.peers.store.lock().unwrap();
                store.set_pending_inbound(pending);
                store.record_diagnostic(RemoteDiagnosticEvent {
                    timestamp: iso_now(),
                    operation: "dial".into(),
                    peer_id: Some(outcome.response.peer_id.clone()),
                    remote_address: Some(selected_address.clone()),
                    stage: DialStage::Auth as i32,
                    ok: true,
                    elapsed_ms: outcome.elapsed_ms,
                    error_code: None,
                    summary: format!("preflight succeeded via {selected_address} ({}ms)", outcome.elapsed_ms),
                    attempts: outcome.attempts.clone(),
                });
            }
            backend.notify(&[StateTopic::Peers]);

            Ok(InspectRemoteInviteResponse {
                peer_id: outcome.response.peer_id,
                initiator_name: outcome.response.initiator_name,
                initiator_flint_version: outcome.response.initiator_flint_version,
                expires_at: outcome.response.expires_at,
                capabilities: outcome.response.requested_capabilities,
                selected_address,
                fingerprint: payload.fp,
                attempts: outcome.attempts,
            })
        }
        Err(err) => {
            backend.0.peers.record_diagnostic(
                backend,
                RemoteDiagnosticEvent {
                    timestamp: iso_now(),
                    operation: "dial".into(),
                    peer_id: None,
                    remote_address: None,
                    stage: err.stage as i32,
                    ok: false,
                    elapsed_ms: err.elapsed_ms,
                    error_code: Some(err.failure.code.clone()),
                    summary: err.failure.message.clone(),
                    attempts: err.attempts,
                },
            );
            Err(err.failure)
        }
    }
}

/// Atomically claims B's unique inbound slot, runs Preflight -> Pair on a single selected address ->
/// initial PeerConnect, and starts the background maintainer loop.
/// When `req.invite` is empty, joins the backend-held `pending_inbound` invite.
pub(crate) async fn join_session(
    backend: &BackendHandle,
    req: JoinRemoteSessionRequest,
) -> std::result::Result<PeerSessionInfo, Failure> {
    let (invite_uri, expected_peer_id, accepted_capabilities) = if req.invite.trim().is_empty() {
        let pending = backend
            .0
            .peers
            .store
            .lock()
            .unwrap()
            .pending_inbound
            .clone()
            .ok_or_else(|| {
                Failure::with_message(
                    FailureCode::InviteInvalid,
                    "no pending remote invite to approve; inspect an invite first",
                )
            })?;
        if let Some(expected) = req.expected_peer_id.as_deref().filter(|id| !id.is_empty()) {
            if expected != pending.peer_id {
                return Err(Failure::with_message(
                    FailureCode::IncompatiblePeer,
                    "pending invite changed; review the current invite before approving",
                ));
            }
        }
        let caps = if req.accepted_capabilities.is_empty() {
            pending.capabilities
        } else {
            req.accepted_capabilities
        };
        (pending.invite_uri, Some(pending.peer_id), caps)
    } else {
        (req.invite, req.expected_peer_id, req.accepted_capabilities)
    };

    let payload = decode_invite_envelope(&invite_uri).map_err(|e| {
        let failure = Failure::caused_by(FailureCode::InviteInvalid, e.as_ref());
        backend.0.peers.record_diagnostic(
            backend,
            RemoteDiagnosticEvent {
                timestamp: iso_now(),
                operation: "dial".into(),
                peer_id: expected_peer_id.clone(),
                remote_address: None,
                stage: DialStage::Filter as i32,
                ok: false,
                elapsed_ms: 0,
                error_code: Some(failure.code.clone()),
                summary: failure.message.clone(),
                attempts: Vec::new(),
            },
        );
        failure
    })?;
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
    backend.notify(&[StateTopic::Peers]);

    let result = tokio::select! {
        biased;
        _ = shutdown.cancelled() => Err(Failure::new(FailureCode::PeerClosed)),
        res = join_inner(
            backend,
            slot_id,
            payload,
            helper_node_name,
            expected_peer_id,
            accepted_capabilities,
            shutdown.clone(),
        ) => res,
    };
    if result.is_err() {
        // Release ONLY our own reservation slot on any failure (including Pair-succeeded / Connect-failed).
        backend.0.peers.store.lock().unwrap().release_inbound_if_slot(slot_id);
        backend.notify(&[StateTopic::Peers]);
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
    let outcome = match preflight_over_candidates(&payload).await {
        Ok(outcome) => outcome,
        Err(err) => {
            backend.0.peers.record_diagnostic(
                backend,
                RemoteDiagnosticEvent {
                    timestamp: iso_now(),
                    operation: "dial".into(),
                    peer_id: expected_peer_id,
                    remote_address: None,
                    stage: err.stage as i32,
                    ok: false,
                    elapsed_ms: err.elapsed_ms,
                    error_code: Some(err.failure.code.clone()),
                    summary: err.failure.message.clone(),
                    attempts: err.attempts,
                },
            );
            return Err(err.failure);
        }
    };
    let selected_addr = outcome.addr;
    let preflight = outcome.response;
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
    let pair_started = Instant::now();
    let (pair_stream, _) = match connect_pinned_tls(selected_addr, &payload.fp).await {
        Ok(ok) => ok,
        Err(err) => {
            let (attempt, failure) =
                err.into_attempt(selected_addr.to_string(), network::classify_ip(selected_addr.ip()));
            backend.0.peers.record_diagnostic(
                backend,
                RemoteDiagnosticEvent {
                    timestamp: iso_now(),
                    operation: "dial".into(),
                    peer_id: Some(preflight.peer_id.clone()),
                    remote_address: Some(selected_addr.to_string()),
                    stage: attempt.stage,
                    ok: false,
                    elapsed_ms: attempt.elapsed_ms,
                    error_code: Some(failure.code.clone()),
                    summary: format!("pairing dial failed: {}", failure.message),
                    attempts: vec![attempt],
                },
            );
            return Err(failure);
        }
    };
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
        .map_err(|_| Failure::with_message(FailureCode::ConnectionTimeout, "pairing timed out"))?
        .map_err(|e| Failure::caused_by(FailureCode::ConnectionFailed, &e))?;
    let pair_resp = match pair_env.payload.unwrap() {
        Payload::PeerPairResponse(resp) => resp,
        Payload::Failure(failure) => {
            backend.0.peers.record_diagnostic(
                backend,
                RemoteDiagnosticEvent {
                    timestamp: iso_now(),
                    operation: "dial".into(),
                    peer_id: Some(preflight.peer_id.clone()),
                    remote_address: Some(selected_addr.to_string()),
                    stage: DialStage::Auth as i32,
                    ok: false,
                    elapsed_ms: pair_started.elapsed().as_millis() as u64,
                    error_code: Some(failure.code.clone()),
                    summary: format!("pairing rejected: {}", failure.message),
                    attempts: outcome.attempts,
                },
            );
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
    let (wire, conn_gen, connect_ms) = match open_and_authenticate_connection(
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
    .await
    {
        Ok(ok) => ok,
        Err(err) => {
            let (attempt, failure) =
                err.into_attempt(selected_addr.to_string(), network::classify_ip(selected_addr.ip()));
            backend.0.peers.record_diagnostic(
                backend,
                RemoteDiagnosticEvent {
                    timestamp: iso_now(),
                    operation: "dial".into(),
                    peer_id: Some(pair_resp.peer_id.clone()),
                    remote_address: Some(selected_addr.to_string()),
                    stage: attempt.stage,
                    ok: false,
                    elapsed_ms: attempt.elapsed_ms,
                    error_code: Some(failure.code.clone()),
                    summary: format!("initial connect failed: {}", failure.message),
                    attempts: vec![attempt],
                },
            );
            return Err(failure);
        }
    };

    backend.0.peers.record_diagnostic(
        backend,
        RemoteDiagnosticEvent {
            timestamp: iso_now(),
            operation: "dial".into(),
            peer_id: Some(pair_resp.peer_id.clone()),
            remote_address: Some(selected_addr.to_string()),
            stage: DialStage::Auth as i32,
            ok: true,
            elapsed_ms: outcome.elapsed_ms + connect_ms,
            error_code: None,
            summary: format!("connected to {} via {selected_addr}", preflight.initiator_name),
            attempts: outcome.attempts,
        },
    );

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
) -> std::result::Result<(ClientPeerWire, u64, u64), DialError> {
    let started = Instant::now();
    let (tls_stream, _) = connect_pinned_tls(addr, fingerprint).await?;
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
    .map_err(|e| DialError {
        stage: DialStage::Auth,
        failure: Failure::caused_by(FailureCode::ConnectionFailed, &e),
        elapsed_ms: started.elapsed().as_millis() as u64,
    })?;

    let resp = tokio::time::timeout(PEER_PREAUTH_TIMEOUT, read_envelope(&mut wire))
        .await
        .map_err(|_| DialError {
            stage: DialStage::Auth,
            failure: Failure::with_message(FailureCode::ConnectionTimeout, "peer connect timed out"),
            elapsed_ms: started.elapsed().as_millis() as u64,
        })?
        .map_err(|e| DialError {
            stage: DialStage::Auth,
            failure: Failure::caused_by(FailureCode::ConnectionFailed, &e),
            elapsed_ms: started.elapsed().as_millis() as u64,
        })?;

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
                .commit_inbound_connect(slot_id, peer_id, conn_gen)
                .map_err(|failure| DialError {
                    stage: DialStage::Auth,
                    failure,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                })?;
            Ok((wire, conn_gen, started.elapsed().as_millis() as u64))
        }
        Payload::Failure(failure) => Err(DialError {
            stage: DialStage::Auth,
            failure,
            elapsed_ms: started.elapsed().as_millis() as u64,
        }),
        _ => Err(DialError {
            stage: DialStage::Auth,
            failure: Failure::with_message(FailureCode::InternalError, "unexpected peer connect response"),
            elapsed_ms: started.elapsed().as_millis() as u64,
        }),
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
            backend.notify(&[StateTopic::Peers]);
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
                Ok((wire, conn_gen, elapsed_ms)) => {
                    let kind = network::classify_ip(addr.ip());
                    {
                        let mut store = backend.0.peers.store.lock().unwrap();
                        store.record_activity("session", &peer_id, "reconnected", format!("reconnected to {addr}"));
                        store.record_diagnostic(RemoteDiagnosticEvent {
                            timestamp: iso_now(),
                            operation: "reconnect".into(),
                            peer_id: Some(peer_id.clone()),
                            remote_address: Some(addr.to_string()),
                            stage: DialStage::Auth as i32,
                            ok: true,
                            elapsed_ms,
                            error_code: None,
                            summary: format!("reconnected to {addr} ({elapsed_ms}ms)"),
                            attempts: vec![AddressAttempt {
                                address: addr.to_string(),
                                kind: kind as i32,
                                stage: DialStage::Auth as i32,
                                ok: true,
                                elapsed_ms,
                                error_code: None,
                                error_message: None,
                            }],
                        });
                    }
                    backend.notify(&[StateTopic::Peers]);
                    current = Some((wire, conn_gen));
                    break;
                }
                Err(err)
                    if err.failure.is(FailureCode::PeerClosed)
                        || err.failure.is(FailureCode::PeerCredentialInvalid) =>
                {
                    let (attempt, failure) = err.into_attempt(addr.to_string(), network::classify_ip(addr.ip()));
                    backend.0.peers.record_diagnostic(
                        &backend,
                        RemoteDiagnosticEvent {
                            timestamp: iso_now(),
                            operation: "reconnect".into(),
                            peer_id: Some(peer_id.clone()),
                            remote_address: Some(addr.to_string()),
                            stage: attempt.stage,
                            ok: false,
                            elapsed_ms: attempt.elapsed_ms,
                            error_code: Some(failure.code.clone()),
                            summary: format!("reconnect rejected by initiator: {}", failure.message),
                            attempts: vec![attempt],
                        },
                    );
                    // Authenticated revocation from pinned A: stop immediately without waiting 2m.
                    let _ = backend
                        .0
                        .peers
                        .close_inbound_assist_slot(&backend, Some(slot_id), "revoked_by_initiator")
                        .await;
                    return;
                }
                Err(err) => {
                    // Record every reconnect failure so diagnostics remain visible instead of swallowing errors.
                    let (attempt, failure) = err.into_attempt(addr.to_string(), network::classify_ip(addr.ip()));
                    {
                        let mut store = backend.0.peers.store.lock().unwrap();
                        store.record_activity(
                            "reconnect",
                            &peer_id,
                            &failure.code,
                            format!(
                                "reconnect to {addr} failed at {} ({}ms): {}",
                                stage_label(attempt.stage()),
                                attempt.elapsed_ms,
                                failure.message
                            ),
                        );
                        store.record_diagnostic(RemoteDiagnosticEvent {
                            timestamp: iso_now(),
                            operation: "reconnect".into(),
                            peer_id: Some(peer_id.clone()),
                            remote_address: Some(addr.to_string()),
                            stage: attempt.stage,
                            ok: false,
                            elapsed_ms: attempt.elapsed_ms,
                            error_code: Some(failure.code.clone()),
                            summary: format!(
                                "reconnect failed at {}: {}",
                                stage_label(attempt.stage()),
                                failure.message
                            ),
                            attempts: vec![attempt],
                        });
                    }
                    backend.notify(&[StateTopic::Peers]);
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
            let auth = backend
                .0
                .peers
                .store
                .lock()
                .unwrap()
                .authorize_inbound(conn_gen, &[cap], counts_as_activity);
            let reply = match auth {
                Ok(_) => {
                    let res = command.execute_local(&backend).await;
                    let recorded_audit = audit.is_some();
                    if counts_as_activity || recorded_audit {
                        let mut store = backend.0.peers.store.lock().unwrap();
                        if counts_as_activity {
                            store.finish_inbound_op(conn_gen, res.is_ok());
                        }
                        if let Some((action, target, detail)) = audit {
                            store.record_activity(action, target, if res.is_ok() { "ok" } else { "failed" }, detail);
                        }
                    }
                    if recorded_audit {
                        backend.notify(&[StateTopic::Peers]);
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
                backend.notify(&[StateTopic::Peers]);
                let _ = channel.send_rpc(envelope(request_id, Payload::Failure(failure))).await;
                return;
            }

            backend.0.peers.store.lock().unwrap().record_activity(
                "exec",
                &target_id,
                "started",
                format!("executing on {target_id}"),
            );
            backend.notify(&[StateTopic::Peers]);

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
                        backend.notify(&[StateTopic::Peers]);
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
    backend.notify(&[StateTopic::Peers]);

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
