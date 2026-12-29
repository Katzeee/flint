use super::*;
use flint_contracts::{config::bridge_token, remote::PEER_PREAUTH_TIMEOUT};
use std::time::Instant;

/// Classifies connections on the Bridge port before reading frames:
/// - TLS 1.3 ClientHello (`[0x16, 0x03, _]`) -> Peer protocol (pinned TLS 1.3 only).
/// - Plaintext length-prefixed Protobuf (`first byte 0x00..=0x06`) -> Legacy Bridge only;
///   every Peer* payload is strictly rejected on plaintext connections.
pub(super) async fn connection(backend: BackendHandle, socket: TcpStream) -> Result<()> {
    let mut header = [0u8; 3];
    let peeked = tokio::time::timeout(PEER_PREAUTH_TIMEOUT, socket.peek(&mut header))
        .await
        .context("timed out waiting for connection header")??;
    if peeked >= 2 && header[0] == 0x16 && header[1] == 0x03 {
        return peer::initiator::handle_tls_connection(backend, socket).await;
    }
    let (wire, first) = first_message(socket, FIRST_MESSAGE_TIMEOUT).await?;
    dispatch(backend, wire, first).await
}

async fn dispatch(backend: BackendHandle, wire: Wire, first: Envelope) -> Result<()> {
    match first.payload.unwrap() {
        Payload::RegisterInstance(req) => heartbeat_connection(backend, wire, first.request_id, req).await,
        Payload::RegisterExecutionChannel(req) => execution_connection(backend, wire, first.request_id, req).await,
        Payload::PeerPreflightRequest(_)
        | Payload::PeerPairRequest(_)
        | Payload::PeerConnectRequest(_)
        | Payload::PeerHeartbeat(_)
        | Payload::PeerStateUpdate(_)
        | Payload::PeerGoodbye(_)
        | Payload::PeerListAppsRequest(_)
        | Payload::PeerGetAppInfoRequest(_)
        | Payload::PeerFocusAppRequest(_)
        | Payload::PeerAttachRequest(_)
        | Payload::PeerDetachRequest(_)
        | Payload::PeerExecuteRequest(_) => reject(wire, first.request_id, "peer protocol requires TLS 1.3").await,
        _ => anyhow::bail!("expected a Bridge registration"),
    }
}

/// Tells the Bridge why its registration was refused before closing the connection.
async fn reject(mut wire: Wire, request_id: String, reason: &str) -> Result<()> {
    let failure = Failure::with_message(FailureCode::RegistrationRejected, reason);
    wire.send(envelope(request_id, Payload::Failure(failure.clone())))
        .await?;
    Err(failure.into())
}

// Compares in constant time so response timing does not reveal the token.
fn token_matches(expected: &str, presented: &str) -> bool {
    !expected.is_empty()
        && expected.len() == presented.len()
        && expected
            .bytes()
            .zip(presented.bytes())
            .fold(0, |difference, (a, b)| difference | (a ^ b))
            == 0
}

async fn heartbeat_connection(
    backend: BackendHandle,
    mut wire: Wire,
    request_id: String,
    req: RegisterInstance,
) -> Result<()> {
    let token = match bridge_token::load_or_create() {
        Ok(token) => token,
        Err(error) => {
            return reject(
                wire,
                request_id,
                &format!("the backend cannot read its Bridge token: {error}"),
            )
            .await;
        }
    };
    if !token_matches(&token, &req.token) {
        return reject(wire, request_id, "the Bridge token does not match this backend").await;
    }
    let (session_id, cancel, superseded) = backend.0.state.lock().unwrap().register(req);
    executions::fail_disconnected(superseded);
    backend.notify(&[StateTopic::Apps]);
    let result: Result<()> = async {
        wire.send(envelope(request_id, Payload::SessionRegistered(SessionRegistered { session_id: session_id.clone() }))).await?;
        loop {
            let message = tokio::select! {
                _ = cancel.cancelled() => break,
                msg = tokio::time::timeout(HEARTBEAT_IDLE_TIMEOUT, read_envelope(&mut wire)) => msg.context("heartbeat timed out")??,
            };
            anyhow::ensure!(matches!(message.payload, Some(Payload::Heartbeat(_))), "invalid heartbeat");
            {
                let mut state = backend.0.state.lock().unwrap();
                let Some(session) = state.sessions.get_mut(&session_id) else { break; };
                session.heartbeat = Instant::now();
            }
            wire.send(envelope(message.request_id, Payload::Ack(Ack {}))).await?;
        }
        Ok(())
    }.await;
    disconnect(&backend, &session_id);
    result
}

async fn execution_connection(
    backend: BackendHandle,
    mut wire: Wire,
    request_id: String,
    req: RegisterExecutionChannel,
) -> Result<()> {
    let (sender, mut receiver) = mpsc::channel(16);
    let admitted = {
        let mut state = backend.0.state.lock().unwrap();
        match state.sessions.get_mut(&req.session_id) {
            None => Err("the session is not registered"),
            Some(session) if session.sender.is_some() => Err("the execution channel is already connected"),
            Some(session) => {
                session.sender = Some(sender);
                Ok(session.cancel.clone())
            }
        }
    };
    let cancel = match admitted {
        Ok(cancel) => cancel,
        Err(reason) => return reject(wire, request_id, reason).await,
    };
    let result: Result<()> = async {
        wire.send(envelope(request_id, Payload::Ack(Ack {}))).await?;
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                next = receiver.recv() => { if let Some(message) = next { wire.send(message).await?; } else { break; } },
                next = read_envelope(&mut wire) => {
                    let message = next.context("execution channel closed")?;
                    match message.payload {
                        Some(Payload::SessionStateUpdate(update)) => {
                            let (next_state, reason, orphaned) = backend
                                .0
                                .state
                                .lock()
                                .unwrap()
                                .update_session_state(&req.session_id, update);
                            if !orphaned.is_empty() {
                                if next_state == SessionState::Lost {
                                    executions::fail_session_lost(orphaned, reason);
                                } else {
                                    executions::fail_disconnected(orphaned);
                                }
                            }
                            backend.notify(&[StateTopic::Apps]);
                        }
                        Some(Payload::Ack(_)) => {}
                        _ => executions::receive(&backend, &req.session_id, message)?,
                    }
                }
            }
        }
        Ok(())
    }.await;
    disconnect(&backend, &req.session_id);
    result
}

#[cfg(test)]
mod tests;
