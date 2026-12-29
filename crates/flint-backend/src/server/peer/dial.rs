//! Pinned TLS 1.3 dialing, Happy Eyeballs candidate racing, TLS error classification,
//! and structured diagnostic event builders shared by helper and initiator peers.

use super::*;
use crate::store::now as iso_now;
use flint_contracts::{
    protocol::{
        AddressAttempt, DialStage, Failure, FailureCode, NetworkAddressKind, PeerPreflightRequest,
        PeerPreflightResponse, RemoteDiagnosticEvent,
    },
    remote::{
        InvitePayload, PEER_PREAUTH_MAX_FRAME_BYTES, PEER_PREAUTH_TIMEOUT, PEER_PROTOCOL_VERSION, PeerAddressError,
        classify_ip, default_capabilities, parse_peer_addr_checked,
    },
};
use rustls::AlertDescription;
use std::net::SocketAddr;
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;

/// Happy Eyeballs stagger between launching candidate address dials.
/// Fast failures (such as connection refused) launch the next candidate immediately.
const HAPPY_EYEBALLS_STAGGER: Duration = Duration::from_millis(250);

pub(super) struct DialError {
    pub(super) stage: DialStage,
    pub(super) failure: Failure,
    pub(super) elapsed_ms: u64,
}

impl DialError {
    pub(super) fn into_attempt(self, addr: SocketAddr) -> (AddressAttempt, Failure) {
        let attempt = AddressAttempt {
            address: addr.to_string(),
            kind: classify_ip(addr.ip()) as i32,
            stage: self.stage as i32,
            ok: false,
            elapsed_ms: self.elapsed_ms,
            error_code: Some(self.failure.code.clone()),
            error_message: Some(self.failure.message.clone()),
        };
        (attempt, self.failure)
    }
}

pub(super) struct PreflightOutcome {
    pub(super) addr: SocketAddr,
    pub(super) response: PeerPreflightResponse,
    pub(super) attempts: Vec<AddressAttempt>,
    pub(super) elapsed_ms: u64,
}

pub(super) struct PreflightFailure {
    pub(super) failure: Failure,
    pub(super) stage: DialStage,
    pub(super) attempts: Vec<AddressAttempt>,
    pub(super) elapsed_ms: u64,
}

struct ProbeError {
    attempt: AddressAttempt,
    failure: Failure,
    authoritative: bool,
}

pub(super) fn stage_label(stage: DialStage) -> &'static str {
    match stage {
        DialStage::Filter => "filter",
        DialStage::Tcp => "tcp",
        DialStage::Tls => "tls",
        DialStage::Identity => "identity",
        DialStage::Auth => "auth",
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn diagnostic_event(
    operation: &str,
    peer_id: Option<String>,
    remote_address: Option<String>,
    stage: DialStage,
    ok: bool,
    elapsed_ms: u64,
    error_code: Option<String>,
    summary: impl Into<String>,
    attempts: Vec<AddressAttempt>,
) -> RemoteDiagnosticEvent {
    RemoteDiagnosticEvent {
        timestamp: iso_now(),
        operation: operation.into(),
        peer_id,
        remote_address,
        stage: stage as i32,
        ok,
        elapsed_ms,
        error_code,
        summary: summary.into(),
        attempts,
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
    if let Some(rustls::Error::InvalidCertificate(cert_err)) =
        err.get_ref().and_then(|e| e.downcast_ref::<rustls::Error>())
    {
        if let rustls::CertificateError::Other(other) = cert_err {
            if let Some(mismatch) = other.0.downcast_ref::<tls::FingerprintMismatchError>() {
                return (
                    DialStage::Identity,
                    Failure::with_message(FailureCode::TlsIdentityMismatch, format!("{mismatch} on {addr}")),
                );
            }
        }
        return (
            DialStage::Identity,
            Failure::with_message(
                FailureCode::TlsIdentityMismatch,
                format!("TLS certificate verification failed on {addr}: {err}"),
            ),
        );
    }
    (
        DialStage::Tls,
        Failure::with_message(
            FailureCode::TlsHandshakeFailed,
            format!("TLS handshake failed on {addr}: {err}"),
        ),
    )
}

pub(super) fn classify_inbound_tls_error(err: &io::Error) -> (DialStage, FailureCode, String) {
    if let Some(rustls::Error::AlertReceived(
        AlertDescription::BadCertificate | AlertDescription::UnknownCA | AlertDescription::CertificateUnknown,
    )) = err.get_ref().and_then(|e| e.downcast_ref::<rustls::Error>())
    {
        return (
            DialStage::Identity,
            FailureCode::TlsIdentityMismatch,
            "remote peer rejected this machine's TLS fingerprint (stale or mismatched invite)".into(),
        );
    }
    (
        DialStage::Tls,
        FailureCode::TlsHandshakeFailed,
        format!("inbound TLS handshake failed: {err}"),
    )
}

pub(super) async fn connect_pinned_tls(
    addr: SocketAddr,
    fingerprint: &str,
) -> std::result::Result<(TlsStream<TcpStream>, u64), DialError> {
    let started = Instant::now();
    let elapsed = || started.elapsed().as_millis() as u64;
    let connector = tls::connector_for_fingerprint(fingerprint.to_string()).map_err(|e| DialError {
        stage: DialStage::Tls,
        failure: Failure::caused_by(FailureCode::TlsHandshakeFailed, e.as_ref()),
        elapsed_ms: elapsed(),
    })?;

    let tcp = tokio::time::timeout(PEER_PREAUTH_TIMEOUT, TcpStream::connect(addr))
        .await
        .map_err(|_| DialError {
            stage: DialStage::Tcp,
            failure: Failure::with_message(
                FailureCode::ConnectionTimeout,
                format!("TCP connection to {addr} timed out"),
            ),
            elapsed_ms: elapsed(),
        })?
        .map_err(|e| DialError {
            stage: DialStage::Tcp,
            failure: classify_tcp_error(addr, &e),
            elapsed_ms: elapsed(),
        })?;

    let tls_stream = tokio::time::timeout(PEER_PREAUTH_TIMEOUT, connector.connect(tls::server_name(), tcp))
        .await
        .map_err(|_| DialError {
            stage: DialStage::Tls,
            failure: Failure::with_message(
                FailureCode::ConnectionTimeout,
                format!("TLS handshake with {addr} timed out"),
            ),
            elapsed_ms: elapsed(),
        })?
        .map_err(|e| {
            let (stage, failure) = classify_tls_client_error(addr, &e);
            DialError {
                stage,
                failure,
                elapsed_ms: elapsed(),
            }
        })?;

    Ok((tls_stream, elapsed()))
}

fn auth_attempt(
    address: String,
    kind: NetworkAddressKind,
    elapsed_ms: u64,
    failure: Option<&Failure>,
) -> AddressAttempt {
    AddressAttempt {
        address,
        kind: kind as i32,
        stage: DialStage::Auth as i32,
        ok: failure.is_none(),
        elapsed_ms,
        error_code: failure.map(|f| f.code.clone()),
        error_message: failure.map(|f| f.message.clone()),
    }
}

async fn probe_candidate(
    addr: SocketAddr,
    fp: String,
    secret: String,
    supported: Vec<String>,
) -> std::result::Result<(SocketAddr, PeerPreflightResponse, AddressAttempt), ProbeError> {
    let started = Instant::now();
    let kind = classify_ip(addr.ip());
    let address = addr.to_string();

    let (tls_stream, _) = match connect_pinned_tls(addr, &fp).await {
        Ok(ok) => ok,
        Err(err) => {
            let (attempt, failure) = err.into_attempt(addr);
            return Err(ProbeError {
                attempt,
                failure,
                authoritative: false,
            });
        }
    };

    let mut wire = framed_with_limit(tls_stream, PEER_PREAUTH_MAX_FRAME_BYTES);
    let request = PeerPreflightRequest {
        invite_secret: secret,
        peer_protocol_version: PEER_PROTOCOL_VERSION,
        flint_version: env!("CARGO_PKG_VERSION").to_string(),
        supported_capabilities: supported,
    };
    let fail = |failure: Failure, authoritative: bool| ProbeError {
        attempt: auth_attempt(
            address.clone(),
            kind,
            started.elapsed().as_millis() as u64,
            Some(&failure),
        ),
        failure,
        authoritative,
    };

    if let Err(err) = wire
        .send(envelope(
            Uuid::new_v4().simple().to_string(),
            Payload::PeerPreflightRequest(request),
        ))
        .await
    {
        return Err(fail(
            Failure::with_message(
                FailureCode::ConnectionFailed,
                format!("failed sending preflight to {address}: {err}"),
            ),
            false,
        ));
    }

    let resp = match tokio::time::timeout(PEER_PREAUTH_TIMEOUT, read_envelope(&mut wire)).await {
        Ok(Ok(env)) => env,
        Ok(Err(err)) => {
            return Err(fail(
                Failure::with_message(
                    FailureCode::ConnectionFailed,
                    format!("failed reading preflight response from {address}: {err}"),
                ),
                false,
            ));
        }
        Err(_) => {
            return Err(fail(
                Failure::with_message(
                    FailureCode::ConnectionTimeout,
                    format!("preflight timed out on {address}"),
                ),
                false,
            ));
        }
    };

    match resp.payload.unwrap() {
        Payload::PeerPreflightResponse(ok) => Ok((
            addr,
            ok,
            auth_attempt(address, kind, started.elapsed().as_millis() as u64, None),
        )),
        Payload::Failure(failure) => Err(fail(failure, true)),
        _ => Err(fail(
            Failure::with_message(FailureCode::InternalError, "unexpected preflight response"),
            true,
        )),
    }
}

fn format_attempts_summary(attempts: &[AddressAttempt]) -> String {
    attempts
        .iter()
        .map(|attempt| {
            let stage = stage_label(attempt.stage());
            let status = if attempt.ok {
                "ok"
            } else {
                attempt.error_code.as_deref().unwrap_or("error")
            };
            format!("{} [{stage}, {}ms]: {status}", attempt.address, attempt.elapsed_ms)
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Races allowed candidate addresses in Happy Eyeballs style, recording structured per-address
/// stages, latency, and fine-grained error codes.
pub(super) async fn preflight_over_candidates(
    payload: &InvitePayload,
) -> std::result::Result<PreflightOutcome, PreflightFailure> {
    let started = Instant::now();
    let supported = default_capabilities();
    let mut attempt_slots: Vec<Option<AddressAttempt>> = vec![None; payload.addrs.len()];
    let mut dial_queue: VecDeque<(usize, SocketAddr)> = VecDeque::new();
    let mut best_failure: Option<(u8, DialStage, Failure)> = None;

    let mut consider_failure = |stage: DialStage, failure: Failure| {
        let rank = failure.known_code().map_or(u8::MAX, FailureCode::dial_signal_rank);
        if best_failure.as_ref().is_none_or(|(best_rank, _, _)| rank < *best_rank) {
            best_failure = Some((rank, stage, failure));
        }
    };

    for (idx, raw) in payload.addrs.iter().enumerate() {
        match parse_peer_addr_checked(raw) {
            Ok(addr) => dial_queue.push_back((idx, addr)),
            Err(err) => {
                let (kind, failure) = match err {
                    PeerAddressError::PolicyBlocked { ip } => (
                        classify_ip(ip),
                        Failure::with_message(
                            FailureCode::AddressPolicyBlocked,
                            format!("{raw} is outside allowed private or Tailscale network ranges"),
                        ),
                    ),
                    other => (
                        NetworkAddressKind::Unknown,
                        Failure::with_message(FailureCode::InviteInvalid, other.to_string()),
                    ),
                };
                attempt_slots[idx] = Some(AddressAttempt {
                    address: raw.clone(),
                    kind: kind as i32,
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

    let mut in_flight = JoinSet::new();
    let launch_next = |queue: &mut VecDeque<(usize, SocketAddr)>, set: &mut JoinSet<_>| -> bool {
        let Some((idx, addr)) = queue.pop_front() else {
            return false;
        };
        let (fp, secret, caps) = (payload.fp.clone(), payload.secret.clone(), supported.clone());
        set.spawn(async move { (idx, probe_candidate(addr, fp, secret, caps).await) });
        true
    };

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
                match joined {
                    Some(Ok((idx, Ok((addr, response, attempt))))) => {
                        attempt_slots[idx] = Some(attempt);
                        in_flight.abort_all();
                        return Ok(PreflightOutcome {
                            addr,
                            response,
                            attempts: attempt_slots.into_iter().flatten().collect(),
                            elapsed_ms: started.elapsed().as_millis() as u64,
                        });
                    }
                    Some(Ok((idx, Err(probe_err)))) => {
                        let stage = probe_err.attempt.stage();
                        attempt_slots[idx] = Some(probe_err.attempt);
                        if probe_err.authoritative {
                            in_flight.abort_all();
                            return Err(PreflightFailure {
                                failure: probe_err.failure,
                                stage,
                                attempts: attempt_slots.into_iter().flatten().collect(),
                                elapsed_ms: started.elapsed().as_millis() as u64,
                            });
                        }
                        consider_failure(stage, probe_err.failure);
                        if launch_next(&mut dial_queue, &mut in_flight) {
                            stagger.as_mut().reset(Instant::now() + HAPPY_EYEBALLS_STAGGER);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    let attempts: Vec<AddressAttempt> = attempt_slots.into_iter().flatten().collect();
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
