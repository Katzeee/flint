use super::*;
use flint_contracts::{
    config::StateDir,
    protocol::{
        ExecuteRequest, ExecutionStatus, FailureCode, JoinRemoteSessionRequest, PeerPairRequest, PeerPreflightRequest,
        PeerState, RegisterInstance,
    },
    remote::{LOCAL_NODE_ID, PEER_PROTOCOL_VERSION, decode_invite, default_capabilities},
};
use std::net::{Ipv4Addr, SocketAddr};
use tokio::net::{TcpListener, TcpStream};

struct TestBackend {
    handle: BackendHandle,
    bridge_addr: SocketAddr,
    task: tokio::task::JoinHandle<Result<()>>,
    _dir: tempfile::TempDir,
}

impl TestBackend {
    async fn start(timings: PeerTimings) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let control = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let bridge = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let bridge_addr = bridge.local_addr().unwrap();
        let state_dir = StateDir::new(dir.path().to_path_buf());
        let store = Store::open(state_dir.workflows()).unwrap();
        let hosts = Arc::new(flint_hosts::HostRegistry::load(&state_dir));
        let shell = LocalShell::new(state_dir.root().to_path_buf());
        let peers = PeerManager::with_timings(timings).unwrap();
        let shared = Arc::new(Shared {
            bound_bridge: bridge_addr,
            timeout: Duration::from_secs(10),
            state_dir,
            hosts,
            state: Mutex::new(State::default()),
            store,
            shell,
            companions: CompanionSupervisor::default(),
            peers,
            shutdown: CancellationToken::new(),
        });
        let handle = BackendHandle(shared);
        let backend_handle = handle.clone();
        let task = tokio::spawn(async move {
            let mut tasks = JoinSet::new();
            let mut sweep = tokio::time::interval(Duration::from_millis(200));
            loop {
                tokio::select! {
                    _ = backend_handle.0.shutdown.cancelled() => break,
                    accepted = bridge.accept() => {
                        let (socket, _) = accepted?;
                        let b = backend_handle.clone();
                        tasks.spawn(async move { let _ = bridge::connection(b, socket).await; });
                    }
                    accepted = control.accept() => {
                        let (socket, _) = accepted?;
                        let b = backend_handle.clone();
                        tasks.spawn(async move { let _ = control::connection(b, socket).await; });
                    }
                    _ = sweep.tick() => {
                        backend_handle.0.peers.sweep(&backend_handle).await;
                    }
                    _ = tasks.join_next(), if !tasks.is_empty() => {}
                }
            }
            backend_handle.0.peers.shutdown_all(&backend_handle).await;
            backend_handle.0.shell.terminate_all();
            tasks.abort_all();
            while tasks.join_next().await.is_some() {}
            Ok(())
        });
        Self {
            handle,
            bridge_addr,
            task,
            _dir: dir,
        }
    }

    async fn stop(self) {
        self.handle.0.shutdown.cancel();
        let _ = self.task.await;
    }
}

#[tokio::test]
async fn plaintext_peer_payload_is_rejected_on_the_bridge_port() {
    let a = TestBackend::start(PeerTimings::default()).await;
    let invite = a.handle.0.peers.create_invite(&a.handle, "A".into(), None).unwrap();
    let payload = decode_invite(&invite.invite).unwrap();

    let sock = TcpStream::connect(a.bridge_addr).await.unwrap();
    let mut wire = framed(sock);
    wire.send(envelope(
        "plain-1".into(),
        Payload::PeerPreflightRequest(PeerPreflightRequest {
            invite_secret: payload.secret,
            peer_protocol_version: PEER_PROTOCOL_VERSION,
            flint_version: "0.1.0".into(),
            supported_capabilities: default_capabilities(),
        }),
    ))
    .await
    .unwrap();
    let resp = read_envelope(&mut wire).await.unwrap();
    match resp.payload.unwrap() {
        Payload::Failure(f) => {
            assert!(f.is(FailureCode::RegistrationRejected), "{f}");
            assert!(f.message.contains("TLS"), "{f}");
        }
        other => panic!("expected plaintext peer rejection, got {other:?}"),
    }
    a.stop().await;
}

#[tokio::test]
async fn full_tls_peer_lifecycle_pause_kills_shell_and_resume_restores() {
    let a = TestBackend::start(PeerTimings::default()).await;
    let b = TestBackend::start(PeerTimings::default()).await;

    let invite = a
        .handle
        .0
        .peers
        .create_invite(&a.handle, "Initiator-A".into(), None)
        .unwrap();

    // 1. Inspect twice (must NOT consume invite)
    let insp1 = helper::inspect_invite(&invite.invite).await.unwrap();
    let insp2 = helper::inspect_invite(&invite.invite).await.unwrap();
    assert_eq!(insp1.peer_id, invite.peer_id);
    assert_eq!(insp1.peer_id, insp2.peer_id);
    assert_eq!(insp1.initiator_name, "Initiator-A");

    // 2. Join from B
    let session = helper::join_session(
        &b.handle,
        JoinRemoteSessionRequest {
            invite: invite.invite.clone(),
            node_name: "Helper-B".into(),
            expected_peer_id: Some(insp1.peer_id.clone()),
            accepted_capabilities: insp1.capabilities.clone(),
        },
    )
    .await
    .unwrap();
    assert_eq!(session.state(), PeerState::Connected);

    // 3. Second concurrent/duplicate join on B must be rejected with RemoteSessionConflict
    let dup = helper::join_session(
        &b.handle,
        JoinRemoteSessionRequest {
            invite: invite.invite.clone(),
            node_name: "Helper-B".into(),
            expected_peer_id: None,
            accepted_capabilities: vec![],
        },
    )
    .await
    .unwrap_err();
    assert!(dup.is(FailureCode::RemoteSessionConflict), "{dup}");

    // 4. A lists apps across nodes and executes on B's built-in shell
    let remote_apps = apps::list(&a.handle, None, Some(invite.peer_id.clone())).await.unwrap();
    let b_shell = remote_apps
        .iter()
        .find(|app| app.host == "shell")
        .expect("remote shell visible");
    assert_eq!(b_shell.node_id, invite.peer_id);
    assert!(!b_shell.local);

    let wf = a.handle.0.store.create("remote-test".into(), String::new()).unwrap();
    let submitted = executions::execute(
        &a.handle,
        ExecuteRequest {
            instance_id: b_shell.instance_id.clone(),
            workflow_id: wf.clone(),
            code: "Write-Output 'HELLO_FROM_B'".into(),
            name: "echo".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let res = submitted.completion.await.unwrap();
    assert_eq!(res.status(), ExecutionStatus::Succeeded, "{res:?}");
    let record = a.handle.0.store.execution(&wf, &submitted.execution_id).unwrap();
    assert!(record.stdout.contains("HELLO_FROM_B"), "{record:?}");

    // 5. Start a long-running Shell on B, then Pause on B -> Shell is terminated & A gets disconnected,
    //    and new RPCs return PeerPaused.
    let long_done = executions::execute(
        &a.handle,
        ExecuteRequest {
            instance_id: b_shell.instance_id.clone(),
            workflow_id: wf.clone(),
            code: "Start-Sleep -Seconds 30".into(),
            name: "sleep".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .completion;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let paused = helper::set_paused(&b.handle, true).await.unwrap();
    assert_eq!(paused.state(), PeerState::Paused);

    let long_res = tokio::time::timeout(Duration::from_secs(5), long_done)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(long_res.status(), ExecutionStatus::Failed);
    assert_eq!(long_res.error.as_ref().unwrap().code, "execution_disconnected");
    // B's remote Shell count drops to 0 promptly.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(b.handle.0.shell.active_count_for_owner(&invite.peer_id), 0);

    // New RPCs while paused return PeerPaused (including omitted-node exec using retained route).
    let err = apps::list(&a.handle, None, Some(invite.peer_id.clone()))
        .await
        .unwrap_err();
    assert!(err.is(FailureCode::PeerPaused), "{err}");
    let paused_exec = executions::execute(
        &a.handle,
        ExecuteRequest {
            instance_id: b_shell.instance_id.clone(),
            workflow_id: wf.clone(),
            code: "Write-Output 'SHOULD_BE_PAUSED'".into(),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(paused_exec.is(FailureCode::PeerPaused), "{paused_exec}");

    // 6. Resume -> omitted-node exec works IMMEDIATELY without re-listing apps.
    let resumed = helper::set_paused(&b.handle, false).await.unwrap();
    assert_eq!(resumed.state(), PeerState::Connected);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let resumed_done = executions::execute(
        &a.handle,
        ExecuteRequest {
            instance_id: b_shell.instance_id.clone(),
            workflow_id: wf.clone(),
            code: "Write-Output 'RESUMED_OK'".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .completion;
    assert_eq!(resumed_done.await.unwrap().status(), ExecutionStatus::Succeeded);
    let after_resume = apps::list(&a.handle, None, Some(invite.peer_id.clone())).await.unwrap();
    assert!(after_resume.iter().any(|app| app.host == "shell"));

    // 7. B has recorded audit activity
    let activity = b.handle.0.peers.inbound_activity(20);
    assert!(!activity.is_empty());

    // 8. Leave on B -> A cleans up too
    let left = b
        .handle
        .0
        .peers
        .close_inbound_assist(&b.handle, "revoked_by_helper")
        .await
        .unwrap();
    assert_eq!(left.state(), PeerState::Ended);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(a.handle.0.peers.list_peers().outbound.is_empty());

    b.stop().await;
    a.stop().await;
}

#[tokio::test]
async fn lost_pair_response_does_not_restore_invite_and_expires_orphan_in_handshake_window() {
    let timings = PeerTimings {
        invite_ttl: Duration::from_secs(60),
        handshake_timeout: Duration::from_millis(400),
        reconnect_window: Duration::from_secs(5),
        idle_timeout: Duration::from_secs(60),
    };
    let a = TestBackend::start(timings).await;
    let invite = a.handle.0.peers.create_invite(&a.handle, "A".into(), None).unwrap();
    let payload = decode_invite(&invite.invite).unwrap();

    // Send PeerPairRequest directly over pinned TLS and immediately drop the reply (simulating lost reply).
    let connector = tls::connector_for_fingerprint(payload.fp.clone()).unwrap();
    let tls_stream = connector
        .connect(tls::server_name(), TcpStream::connect(a.bridge_addr).await.unwrap())
        .await
        .unwrap();
    let mut wire = framed(tls_stream);
    wire.send(envelope(
        "pair-1".into(),
        Payload::PeerPairRequest(PeerPairRequest {
            invite_secret: payload.secret.clone(),
            peer_id: invite.peer_id.clone(),
            peer_protocol_version: PEER_PROTOCOL_VERSION,
            helper_node_name: "B".into(),
            accepted_capabilities: default_capabilities(),
        }),
    ))
    .await
    .unwrap();
    let _resp = read_envelope(&mut wire).await.unwrap();
    drop(wire);

    // Attempting to reuse the invite MUST fail (never restored).
    let reuse = helper::inspect_invite(&invite.invite).await.unwrap_err();
    assert!(reuse.is(FailureCode::InviteInvalid), "{reuse}");

    // Wait past handshake_timeout -> sweep must clean up the orphaned Connecting session.
    tokio::time::sleep(Duration::from_millis(700)).await;
    let peers = a.handle.0.peers.list_peers();
    assert!(peers.outbound.is_empty());
    assert_eq!(
        peers.recent_ended.first().and_then(|p| p.end_reason.as_deref()),
        Some("handshake_timeout")
    );
    a.stop().await;
}

#[tokio::test]
async fn expired_invite_is_rejected_under_lock_before_sweep_and_stale_conn_gen_is_ignored() {
    let timings = PeerTimings {
        invite_ttl: Duration::from_millis(120),
        handshake_timeout: Duration::from_secs(5),
        reconnect_window: Duration::from_secs(5),
        idle_timeout: Duration::from_secs(60),
    };
    let a = TestBackend::start(timings).await;
    let invite = a.handle.0.peers.create_invite(&a.handle, "A".into(), None).unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    let err = helper::inspect_invite(&invite.invite).await.unwrap_err();
    assert!(
        err.is(FailureCode::InviteExpired) || err.is(FailureCode::InviteInvalid),
        "{err}"
    );
    a.stop().await;

    // Test stale conn_gen isolation during reconnect
    let a = TestBackend::start(PeerTimings::default()).await;
    let b = TestBackend::start(PeerTimings::default()).await;
    let invite = a.handle.0.peers.create_invite(&a.handle, "A".into(), None).unwrap();
    let _ = helper::join_session(
        &b.handle,
        JoinRemoteSessionRequest {
            invite: invite.invite.clone(),
            node_name: "B".into(),
            expected_peer_id: None,
            accepted_capabilities: vec![],
        },
    )
    .await
    .unwrap();
    let current_gen = a
        .handle
        .0
        .peers
        .store
        .lock()
        .unwrap()
        .outbound
        .get(&invite.peer_id)
        .unwrap()
        .conn_gen;
    // Simulate a delayed Offline callback from an older connection generation.
    a.handle.0.peers.mark_outbound_offline(&invite.peer_id, current_gen - 1);
    assert_eq!(
        a.handle
            .0
            .peers
            .store
            .lock()
            .unwrap()
            .outbound
            .get(&invite.peer_id)
            .unwrap()
            .state,
        PeerState::Connected
    );
    b.stop().await;
    a.stop().await;
}

#[tokio::test]
async fn missed_goodbye_triggers_immediate_cleanup_on_authenticated_revocation() {
    let a = TestBackend::start(PeerTimings::default()).await;
    let b = TestBackend::start(PeerTimings::default()).await;
    let invite = a.handle.0.peers.create_invite(&a.handle, "A".into(), None).unwrap();
    let _ = helper::join_session(
        &b.handle,
        JoinRemoteSessionRequest {
            invite: invite.invite.clone(),
            node_name: "B".into(),
            expected_peer_id: None,
            accepted_capabilities: vec![],
        },
    )
    .await
    .unwrap();

    // Simulate A revoking the peer WITHOUT delivering Goodbye (e.g. abrupt drop on wire):
    // cancel A's socket directly after removing peer from A's outbound map.
    let ch = {
        let mut store = a.handle.0.peers.store.lock().unwrap();
        let peer = store.outbound.remove(&invite.peer_id).unwrap();
        peer.channel
    };
    if let Some(ch) = ch {
        ch.cancel.cancel();
    }

    // B should reconnect after 1s, receive authenticated PeerClosed from pinned A, and exit immediately
    // (well before the 2-minute reconnect window).
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if b.handle.0.peers.list_peers().inbound.is_none() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "B did not terminate after authenticated revocation"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let ended = b.handle.0.peers.list_peers().recent_ended;
    assert_eq!(
        ended.first().and_then(|p| p.end_reason.as_deref()),
        Some("revoked_by_initiator")
    );
    b.stop().await;
    a.stop().await;
}

#[tokio::test]
async fn dual_route_instance_requires_explicit_node_and_never_falls_back_after_revocation() {
    let a = TestBackend::start(PeerTimings::default()).await;
    let b = TestBackend::start(PeerTimings::default()).await;
    let invite = a.handle.0.peers.create_invite(&a.handle, "A".into(), None).unwrap();
    let _ = helper::join_session(
        &b.handle,
        JoinRemoteSessionRequest {
            invite: invite.invite.clone(),
            node_name: "B".into(),
            expected_peer_id: None,
            accepted_capabilities: vec![],
        },
    )
    .await
    .unwrap();

    let remote_apps = apps::list(&a.handle, None, Some(invite.peer_id.clone())).await.unwrap();
    let b_shell_id = remote_apps
        .iter()
        .find(|app| app.host == "shell")
        .unwrap()
        .instance_id
        .clone();

    // Register a direct Bridge session on A using the exact same instance_id to simulate dual visibility.
    {
        let mut state = a.handle.0.state.lock().unwrap();
        let (sid, _cancel, _) = state.register(RegisterInstance {
            pid: 9999,
            name: "DirectDual".into(),
            host: "maya".into(),
            instance_id: b_shell_id.clone(),
            runtime_version: "3.11".into(),
            bridge_version: "0.1.0".into(),
            token: String::new(),
            session_state: SessionState::Ready as i32,
            session_reason: None,
        });
        let (tx, _rx) = mpsc::channel(4);
        state.sessions.get_mut(&sid).unwrap().sender = Some(tx);
    }

    let wf = a.handle.0.store.create("dual".into(), String::new()).unwrap();

    // 1. Omitting --node MUST reject with InvalidArguments (disambiguation required).
    let ambiguous = executions::execute(
        &a.handle,
        ExecuteRequest {
            instance_id: b_shell_id.clone(),
            workflow_id: wf.clone(),
            code: "Write-Output 'ambiguous'".into(),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(ambiguous.is(FailureCode::InvalidArguments), "{ambiguous}");

    // 2. Explicit --node <peer_id> routes strictly to Peer B and succeeds.
    let done = executions::execute(
        &a.handle,
        ExecuteRequest {
            instance_id: b_shell_id.clone(),
            workflow_id: wf.clone(),
            code: "Write-Output 'VIA_PEER'".into(),
            node_id: Some(invite.peer_id.clone()),
            ..Default::default()
        },
    )
    .unwrap()
    .completion;
    assert_eq!(done.await.unwrap().status(), ExecutionStatus::Succeeded);

    // 3. Revoke Peer B -> explicit --node <peer_id> MUST fail with NodeNotFound, NEVER falling back
    //    to the direct Bridge session!
    a.handle
        .0
        .peers
        .close_outbound_peer(&invite.peer_id, "revoked_by_initiator")
        .await
        .unwrap();
    let after_revoke = executions::execute(
        &a.handle,
        ExecuteRequest {
            instance_id: b_shell_id,
            workflow_id: wf,
            code: "Write-Output 'MUST_FAIL'".into(),
            node_id: Some(invite.peer_id.clone()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(after_revoke.is(FailureCode::NodeNotFound), "{after_revoke}");
    assert_ne!(LOCAL_NODE_ID, invite.peer_id);

    b.stop().await;
    a.stop().await;
}

#[tokio::test]
async fn filtered_list_apps_preserves_existing_peer_routes_and_dual_route_disambiguation() {
    let a = TestBackend::start(PeerTimings::default()).await;
    let b = TestBackend::start(PeerTimings::default()).await;
    let invite = a.handle.0.peers.create_invite(&a.handle, "A".into(), None).unwrap();
    let _ = helper::join_session(
        &b.handle,
        JoinRemoteSessionRequest {
            invite: invite.invite.clone(),
            node_name: "B".into(),
            expected_peer_id: None,
            accepted_capabilities: vec![],
        },
    )
    .await
    .unwrap();

    // Full snapshot populates B's shell route.
    let all_apps = apps::list(&a.handle, None, Some(invite.peer_id.clone())).await.unwrap();
    let b_shell_id = all_apps
        .iter()
        .find(|app| app.host == "shell")
        .unwrap()
        .instance_id
        .clone();

    // Filtered query for another host must NOT erase B's shell route.
    let filtered = apps::list(&a.handle, Some("maya".into()), Some(invite.peer_id.clone()))
        .await
        .unwrap();
    assert!(
        filtered
            .iter()
            .all(|app| app.instance_id != b_shell_id && app.host == "maya")
    );

    let wf = a.handle.0.store.create("filtered-route".into(), String::new()).unwrap();
    let done = executions::execute(
        &a.handle,
        ExecuteRequest {
            instance_id: b_shell_id.clone(),
            workflow_id: wf.clone(),
            code: "Write-Output 'STILL_ROUTED'".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .completion;
    assert_eq!(done.await.unwrap().status(), ExecutionStatus::Succeeded);

    // With a same-ID direct Bridge present, filtered list must STILL preserve dual-route ambiguity.
    let (tx, mut direct_rx) = mpsc::channel(4);
    {
        let mut state = a.handle.0.state.lock().unwrap();
        let (sid, _cancel, _) = state.register(RegisterInstance {
            pid: 8888,
            name: "DirectDual".into(),
            host: "maya".into(),
            instance_id: b_shell_id.clone(),
            runtime_version: "3.11".into(),
            bridge_version: "0.1.0".into(),
            token: String::new(),
            session_state: SessionState::Ready as i32,
            session_reason: None,
        });
        state.sessions.get_mut(&sid).unwrap().sender = Some(tx);
    }
    let _ = apps::list(&a.handle, Some("houdini".into()), Some(invite.peer_id.clone()))
        .await
        .unwrap();
    let ambiguous = executions::execute(
        &a.handle,
        ExecuteRequest {
            instance_id: b_shell_id.clone(),
            workflow_id: wf.clone(),
            code: "Write-Output 'AMBIGUOUS'".into(),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(ambiguous.is(FailureCode::InvalidArguments), "{ambiguous}");
    assert!(direct_rx.try_recv().is_err());

    // Pausing Peer B must NOT silently fail over omitted-node exec to the direct Bridge:
    // omitted --node remains ambiguous, explicit --node <peer> returns PeerPaused, and
    // explicit --node local targets the direct Bridge.
    helper::set_paused(&b.handle, true).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while a.handle.0.peers.store.lock().unwrap().outbound[&invite.peer_id].state != PeerState::Paused {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let paused_ambiguous = executions::execute(
        &a.handle,
        ExecuteRequest {
            instance_id: b_shell_id.clone(),
            workflow_id: wf.clone(),
            code: "Write-Output 'STILL_AMBIGUOUS'".into(),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(paused_ambiguous.is(FailureCode::InvalidArguments), "{paused_ambiguous}");
    assert!(direct_rx.try_recv().is_err());

    let paused_explicit_peer = executions::execute(
        &a.handle,
        ExecuteRequest {
            instance_id: b_shell_id.clone(),
            workflow_id: wf.clone(),
            code: "Write-Output 'PEER_PAUSED'".into(),
            node_id: Some(invite.peer_id.clone()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        paused_explicit_peer.is(FailureCode::PeerPaused),
        "{paused_explicit_peer}"
    );
    assert!(direct_rx.try_recv().is_err());

    let _direct_submitted = executions::execute(
        &a.handle,
        ExecuteRequest {
            instance_id: b_shell_id,
            workflow_id: wf,
            code: "Write-Output 'DIRECT_ONLY'".into(),
            node_id: Some(flint_contracts::remote::LOCAL_NODE_ID.into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(matches!(
        direct_rx.try_recv().unwrap().payload,
        Some(Payload::HostExecuteRequest(_))
    ));

    b.stop().await;
    a.stop().await;
}

#[tokio::test]
async fn pair_succeeded_but_first_connect_failed_releases_helper_slot() {
    use flint_contracts::{
        protocol::{PeerPairResponse, PeerPreflightResponse},
        remote::{InvitePayload, encode_invite, generate_secret_256},
    };

    // Stand up a fake pinned-TLS initiator that answers Preflight and Pair, then closes the
    // listener before Connect so the first PeerConnect deterministically fails.
    let identity = tls::PeerTlsIdentity::generate().unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let secret = generate_secret_256().unwrap();
    let peer_id = "pair-drop-peer".to_string();
    let invite_uri = encode_invite(&InvitePayload {
        v: 1,
        addrs: vec![addr.to_string()],
        fp: identity.fingerprint().to_string(),
        secret,
        hint: Some("DropAfterPair".into()),
    })
    .unwrap();

    let fake_server = tokio::spawn(async move {
        // 1. Preflight
        let (sock, _) = listener.accept().await.unwrap();
        let tls = identity.acceptor().accept(sock).await.unwrap();
        let (mut wire, first) = first_message(tls, Duration::from_secs(5)).await.unwrap();
        assert!(matches!(first.payload, Some(Payload::PeerPreflightRequest(_))));
        wire.send(envelope(
            first.request_id,
            Payload::PeerPreflightResponse(PeerPreflightResponse {
                peer_id: peer_id.clone(),
                initiator_name: "DropAfterPair".into(),
                initiator_flint_version: "0.1.0".into(),
                expires_at: "2099-01-01T00:00:00Z".into(),
                requested_capabilities: default_capabilities(),
                peer_protocol_version: PEER_PROTOCOL_VERSION,
            }),
        ))
        .await
        .unwrap();
        drop(wire);

        // 2. Pair
        let (sock, _) = listener.accept().await.unwrap();
        let tls = identity.acceptor().accept(sock).await.unwrap();
        let (mut wire, first) = first_message(tls, Duration::from_secs(5)).await.unwrap();
        assert!(matches!(first.payload, Some(Payload::PeerPairRequest(_))));
        wire.send(envelope(
            first.request_id,
            Payload::PeerPairResponse(PeerPairResponse {
                peer_id,
                peer_credential: generate_secret_256().unwrap(),
                negotiated_capabilities: default_capabilities(),
            }),
        ))
        .await
        .unwrap();
        drop(wire);
        // Drop listener before Connect arrives!
        drop(listener);
    });

    let b = TestBackend::start(PeerTimings::default()).await;
    let err = helper::join_session(
        &b.handle,
        JoinRemoteSessionRequest {
            invite: invite_uri,
            node_name: "B".into(),
            expected_peer_id: None,
            accepted_capabilities: vec![],
        },
    )
    .await
    .unwrap_err();
    assert!(err.is(FailureCode::ConnectionFailed), "{err}");
    fake_server.await.unwrap();

    // B's inbound slot MUST be released so a subsequent valid join succeeds without conflict.
    assert!(b.handle.0.peers.list_peers().inbound.is_none());

    let a = TestBackend::start(PeerTimings::default()).await;
    let valid_invite = a
        .handle
        .0
        .peers
        .create_invite(&a.handle, "Valid-A".into(), None)
        .unwrap();
    let joined = helper::join_session(
        &b.handle,
        JoinRemoteSessionRequest {
            invite: valid_invite.invite,
            node_name: "B".into(),
            expected_peer_id: None,
            accepted_capabilities: vec![],
        },
    )
    .await
    .unwrap();
    assert_eq!(joined.state(), PeerState::Connected);

    b.stop().await;
    a.stop().await;
}

#[tokio::test]
async fn idle_timer_starts_at_first_connect_not_invite_creation() {
    let timings = PeerTimings {
        invite_ttl: Duration::from_secs(3),
        handshake_timeout: Duration::from_secs(3),
        reconnect_window: Duration::from_secs(3),
        idle_timeout: Duration::from_millis(900),
    };
    let a = TestBackend::start(timings).await;
    let b = TestBackend::start(timings).await;

    let invite = a.handle.0.peers.create_invite(&a.handle, "A".into(), None).unwrap();
    // Wait longer than idle_timeout BEFORE joining (still well within invite_ttl).
    tokio::time::sleep(Duration::from_millis(1100)).await;

    let joined = helper::join_session(
        &b.handle,
        JoinRemoteSessionRequest {
            invite: invite.invite,
            node_name: "B".into(),
            expected_peer_id: None,
            accepted_capabilities: vec![],
        },
    )
    .await
    .unwrap();
    assert_eq!(joined.state(), PeerState::Connected);

    // 450ms after first connect: must still be Connected (not immediately swept as idle).
    tokio::time::sleep(Duration::from_millis(450)).await;
    assert_eq!(
        a.handle
            .0
            .peers
            .store
            .lock()
            .unwrap()
            .outbound
            .get(&invite.peer_id)
            .map(|p| p.state),
        Some(PeerState::Connected)
    );

    // After another 700ms (total > 900ms since first connect with no active ops): idle_timeout fires.
    tokio::time::sleep(Duration::from_millis(750)).await;
    let peers = a.handle.0.peers.list_peers();
    assert!(peers.outbound.is_empty());
    assert_eq!(
        peers.recent_ended.first().and_then(|p| p.end_reason.as_deref()),
        Some("idle_timeout")
    );

    b.stop().await;
    a.stop().await;
}

#[tokio::test]
async fn offline_inbound_session_rejects_authorization() {
    let a = TestBackend::start(PeerTimings::default()).await;
    let b = TestBackend::start(PeerTimings::default()).await;
    let invite = a.handle.0.peers.create_invite(&a.handle, "A".into(), None).unwrap();
    let _ = helper::join_session(
        &b.handle,
        JoinRemoteSessionRequest {
            invite: invite.invite,
            node_name: "B".into(),
            expected_peer_id: None,
            accepted_capabilities: vec![],
        },
    )
    .await
    .unwrap();

    let conn_gen = {
        let mut store = b.handle.0.peers.store.lock().unwrap();
        let inbound = store.inbound.as_mut().unwrap();
        inbound.state = PeerState::Offline;
        inbound.conn_gen
    };

    let err = b
        .handle
        .0
        .peers
        .store
        .lock()
        .unwrap()
        .authorize_inbound(conn_gen, &["apps"], false)
        .unwrap_err();
    assert!(err.is(FailureCode::PeerOffline), "{err}");

    b.stop().await;
    a.stop().await;
}

#[tokio::test]
async fn app_info_discovers_peer_route_for_implicit_execution() {
    let a = TestBackend::start(PeerTimings::default()).await;
    let b = TestBackend::start(PeerTimings::default()).await;
    let invite = a.handle.0.peers.create_invite(&a.handle, "A".into(), None).unwrap();
    let _ = helper::join_session(
        &b.handle,
        JoinRemoteSessionRequest {
            invite: invite.invite,
            node_name: "B".into(),
            expected_peer_id: None,
            accepted_capabilities: vec![],
        },
    )
    .await
    .unwrap();

    // Query app_info directly without calling apps::list first.
    let info = initiator::app_info(&a.handle, &invite.peer_id, b.handle.0.shell.pid(), false)
        .await
        .unwrap();
    let app = info.app.unwrap();
    assert_eq!(app.node_id, invite.peer_id);
    assert_eq!(app.node_name, "B");
    assert!(app.registration.unwrap().execution_ready);

    // Omitted --node exec must route immediately via the instance observed by app_info.
    let wf = a.handle.0.store.create("info-route".into(), String::new()).unwrap();
    let done = executions::execute(
        &a.handle,
        ExecuteRequest {
            instance_id: app.instance_id.clone(),
            workflow_id: wf,
            code: "Write-Output 'FROM_INFO_ROUTE'".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .completion;
    assert_eq!(done.await.unwrap().status(), ExecutionStatus::Succeeded);

    // Empty node_id on apps::list must normalize identically to omitted node_id.
    let via_empty_node = apps::list(&a.handle, None, Some(String::new())).await.unwrap();
    assert!(via_empty_node.iter().any(|entry| entry.instance_id == app.instance_id));

    b.stop().await;
    a.stop().await;
}

#[tokio::test]
async fn leave_during_blocked_preflight_aborts_join_without_consuming_invite() {
    let a = TestBackend::start(PeerTimings::default()).await;
    let b = TestBackend::start(PeerTimings::default()).await;

    let gate = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let invite = a.handle.0.peers.create_invite(&a.handle, "A".into(), None).unwrap();
    let mut decoded = decode_invite(&invite.invite).unwrap();
    decoded.addrs = vec![gate.local_addr().unwrap().to_string()];
    let gated_uri = flint_contracts::remote::encode_invite(&decoded).unwrap();

    let b_handle = b.handle.clone();
    let stalled_join = tokio::spawn(async move {
        helper::join_session(
            &b_handle,
            JoinRemoteSessionRequest {
                invite: gated_uri,
                node_name: "B".into(),
                expected_peer_id: None,
                accepted_capabilities: vec![],
            },
        )
        .await
    });

    // Wait until B opens TCP to the stalled endpoint, then Leave on B.
    let (_held_sock, _) = gate.accept().await.unwrap();
    b.handle.0.peers.close_inbound_assist(&b.handle, "leave").await.unwrap();

    // Join must abort promptly via shutdown cancellation (not wait for preflight timeout).
    let join_err = tokio::time::timeout(Duration::from_secs(2), stalled_join)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(join_err.is(FailureCode::PeerClosed), "{join_err}");

    // A's original invite must remain Pending and unconsumed (still inspectable).
    {
        let store = a.handle.0.peers.store.lock().unwrap();
        let peer = &store.outbound[&invite.peer_id];
        assert_eq!(peer.state, PeerState::Pending);
        assert!(peer.invite_secret_hash.is_some());
    }
    let inspected = helper::inspect_invite(&invite.invite).await.unwrap();
    assert_eq!(inspected.peer_id, invite.peer_id);

    // B can immediately join another invite cleanly.
    let fresh = a.handle.0.peers.create_invite(&a.handle, "A2".into(), None).unwrap();
    let joined = helper::join_session(
        &b.handle,
        JoinRemoteSessionRequest {
            invite: fresh.invite,
            node_name: "B".into(),
            expected_peer_id: None,
            accepted_capabilities: vec![],
        },
    )
    .await
    .unwrap();
    assert_eq!(joined.state(), PeerState::Connected);

    b.stop().await;
    a.stop().await;
}
