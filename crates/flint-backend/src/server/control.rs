use super::*;

pub(super) async fn connection(backend: BackendHandle, socket: TcpStream) -> Result<()> {
    let (mut wire, request) = first_message(socket, FIRST_MESSAGE_TIMEOUT).await?;
    let id = request.request_id;
    let payload = request.payload.unwrap();
    if matches!(payload, Payload::SubscribeStateRequest(_)) {
        return subscribe_state(backend, wire, id).await;
    }
    if let Payload::ExecuteRequest(request) = payload {
        let detach = request.detach;
        let timeout_ms = request.timeout_ms;
        let submitted = match executions::execute(&backend, request) {
            Ok(submitted) => submitted,
            Err(failure) => {
                wire.send(envelope(id, Payload::Failure(failure))).await?;
                return Ok(());
            }
        };
        if detach {
            wire.send(envelope(id, Payload::ExecuteResponse(submitted.running(false))))
                .await?;
            return Ok(());
        }
        if let Some(ms) = timeout_ms {
            let sleep = tokio::time::sleep(Duration::from_millis(ms));
            let running = submitted.running(true);
            tokio::select! {
                response = submitted.completion => {
                    let response = response.context("execution response was lost")?;
                    wire.send(envelope(id, Payload::ExecuteResponse(response))).await?;
                }
                _ = sleep => {
                    wire.send(envelope(id, Payload::ExecuteResponse(running))).await?;
                }
                _ = read_envelope(&mut wire) => {}
            }
            return Ok(());
        }
        tokio::select! {
            response = submitted.completion => {
                let response = response.context("execution response was lost")?;
                wire.send(envelope(id, Payload::ExecuteResponse(response))).await?;
            }
            _ = read_envelope(&mut wire) => {}
        }
        return Ok(());
    }
    let response = dispatch(&backend, payload).await.unwrap_or_else(Payload::Failure);
    let stop = matches!(response, Payload::StopBackendResponse(_));
    let sent = wire.send(envelope(id, response)).await;
    if stop {
        backend.0.shutdown.cancel();
    }
    sent?;
    Ok(())
}

async fn dispatch(backend: &BackendHandle, request: Payload) -> Result<Payload, Failure> {
    if backend.0.state.lock().unwrap().stopping && !matches!(request, Payload::PingRequest(_)) {
        return Err(Failure::new(FailureCode::BackendStopping));
    }
    Ok(match request {
        Payload::PingRequest(_) => Payload::PingResponse(backend.status()),
        Payload::StopBackendRequest(_) => {
            backend.begin_stop()?;
            Payload::StopBackendResponse(StopBackendResponse {})
        }
        Payload::GetBridgeTokenRequest(_) => Payload::GetBridgeTokenResponse(GetBridgeTokenResponse {
            token: flint_contracts::config::bridge_token::load_or_create()
                .map_err(|error| Failure::caused_by(FailureCode::InternalError, &error))?,
        }),
        Payload::ListAppsRequest(req) => Payload::ListAppsResponse(ListAppsResponse {
            apps: apps::list(backend, req.host, req.node_id).await?,
        }),
        Payload::GetAppInfoRequest(req) => Payload::GetAppInfoResponse(apps::info(backend, req).await?),
        Payload::FocusAppRequest(req) => {
            apps::focus(backend, req).await?;
            Payload::FocusAppResponse(FocusAppResponse {})
        }
        Payload::AttachRequest(req) => Payload::AttachResponse(AttachResponse {
            app: Some(apps::attach(backend, req).await?),
        }),
        Payload::DetachRequest(req) => Payload::DetachResponse(apps::detach(backend, req).await?),
        Payload::StartWorkflowRequest(req) => {
            let workflow_id = backend.0.store.create(req.name, req.description)?;
            backend.notify(&[StateTopic::Workflows]);
            Payload::StartWorkflowResponse(StartWorkflowResponse { workflow_id })
        }
        Payload::ListWorkflowsRequest(_) => Payload::ListWorkflowsResponse(ListWorkflowsResponse {
            workflows: backend.0.store.list()?,
        }),
        Payload::GetWorkflowRequest(req) => Payload::GetWorkflowResponse(GetWorkflowResponse {
            workflow: Some(backend.0.store.load(&req.workflow_id)?),
        }),
        Payload::GetExecutionRequest(req) => {
            let mut execution = backend.0.store.execution(&req.workflow_id, &req.execution_id)?;
            if req.view() == ExecutionView::Summary {
                execution.code = None;
            }
            Payload::GetExecutionResponse(GetExecutionResponse {
                execution: Some(execution),
            })
        }
        Payload::ListNodesRequest(_) => Payload::ListNodesResponse(ListNodesResponse {
            nodes: backend.0.peers.list_nodes(backend),
        }),
        Payload::CreateRemoteInviteRequest(req) => {
            Payload::CreateRemoteInviteResponse(backend.0.peers.create_invite(backend, req.name, req.ttl_ms)?)
        }
        Payload::WaitForPeerRequest(req) => Payload::WaitForPeerResponse(WaitForPeerResponse {
            peer: Some(backend.0.peers.wait_for_peer(req.peer_id, req.timeout_ms).await?),
        }),
        Payload::ListPeersRequest(_) => Payload::ListPeersResponse(Box::new(backend.0.peers.list_peers(backend))),
        Payload::RevokePeerRequest(req) => Payload::RevokePeerResponse(RevokePeerResponse {
            peer: Some(
                backend
                    .0
                    .peers
                    .close_outbound_peer(backend, &req.peer_id, "revoked_by_initiator")
                    .await?,
            ),
        }),
        Payload::InspectRemoteInviteRequest(req) => {
            Payload::InspectRemoteInviteResponse(peer::helper::inspect_invite(backend, &req.invite).await?)
        }
        Payload::CancelPendingInboundRequest(_) => {
            Payload::CancelPendingInboundResponse(CancelPendingInboundResponse {
                cancelled: backend.0.peers.cancel_pending_inbound(backend),
            })
        }
        Payload::JoinRemoteSessionRequest(req) => Payload::JoinRemoteSessionResponse(JoinRemoteSessionResponse {
            session: Some(peer::helper::join_session(backend, req).await?),
        }),
        Payload::SetInboundAssistPausedRequest(req) => {
            Payload::SetInboundAssistPausedResponse(SetInboundAssistPausedResponse {
                session: Some(peer::helper::set_paused(backend, req.paused).await?),
            })
        }
        Payload::LeaveInboundAssistRequest(_) => Payload::LeaveInboundAssistResponse(LeaveInboundAssistResponse {
            session: Some(
                backend
                    .0
                    .peers
                    .close_inbound_assist(backend, "revoked_by_helper")
                    .await?,
            ),
        }),
        Payload::GetInboundActivityRequest(req) => Payload::GetInboundActivityResponse(GetInboundActivityResponse {
            entries: backend.0.peers.inbound_activity(req.limit),
        }),
        _ => return Err(Failure::new(FailureCode::UnknownRequest)),
    })
}

async fn subscribe_state(backend: BackendHandle, mut wire: Wire, request_id: String) -> Result<()> {
    let (initial_revision, mut rx) = backend.0.events.subscribe();
    wire.send(envelope(
        request_id.clone(),
        Payload::StateChangedEvent(StateChangedEvent {
            revision: initial_revision,
            topics: vec![StateTopic::All as i32],
        }),
    ))
    .await?;

    loop {
        tokio::select! {
            _ = backend.0.shutdown.cancelled() => break,
            recv = rx.recv() => {
                let event = match recv {
                    Ok(event) => event,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => StateChangedEvent {
                        revision: backend.0.events.current_revision(),
                        topics: vec![StateTopic::All as i32],
                    },
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                };
                if wire
                    .send(envelope(request_id.clone(), Payload::StateChangedEvent(event)))
                    .await
                    .is_err()
                {
                    break;
                }
            }
            _ = read_envelope(&mut wire) => break,
        }
    }
    Ok(())
}
