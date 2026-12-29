use super::*;
use flint_contracts::config::StateDir;

async fn connect(backend: &BackendHandle, request: Payload) -> (Wire, tokio::task::JoinHandle<Result<()>>, Payload) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut wire = framed(TcpStream::connect(listener.local_addr().unwrap()).await.unwrap());
    let socket = listener.accept().await.unwrap().0;
    let backend = backend.clone();
    let task = tokio::spawn(async move { connection(backend, socket).await });
    wire.send(envelope("register".into(), request)).await.unwrap();
    let response = read_envelope(&mut wire).await.unwrap();
    (wire, task, response.payload.unwrap())
}

fn registration(id: &str) -> Payload {
    Payload::RegisterInstance(RegisterInstance {
        pid: 42,
        instance_id: id.into(),
        name: "Editor".into(),
        host: "unity".into(),
        token: flint_contracts::config::bridge_token::load_or_create().unwrap(),
        session_state: SessionState::Ready as i32,
        ..Default::default()
    })
}

async fn register(backend: &BackendHandle, id: &str) -> (Wire, tokio::task::JoinHandle<Result<()>>, String) {
    let (wire, task, response) = connect(backend, registration(id)).await;
    let Payload::SessionRegistered(registered) = response else {
        panic!("registration refused: {response:?}");
    };
    (wire, task, registered.session_id)
}

async fn channel(backend: &BackendHandle, session_id: &str) -> (Wire, tokio::task::JoinHandle<Result<()>>) {
    let (wire, task, response) = connect(
        backend,
        Payload::RegisterExecutionChannel(RegisterExecutionChannel {
            session_id: session_id.into(),
        }),
    )
    .await;
    assert!(matches!(response, Payload::Ack(_)));
    (wire, task)
}

fn execute(
    backend: &BackendHandle,
    id: &str,
    workflow: &str,
) -> tokio::task::JoinHandle<std::result::Result<ExecuteResponse, Failure>> {
    let backend = backend.clone();
    let request = ExecuteRequest {
        instance_id: id.into(),
        workflow_id: workflow.into(),
        code: "return 1;".into(),
        ..Default::default()
    };
    tokio::spawn(async move {
        let submitted = executions::execute(&backend, request)?;
        Ok(submitted.completion.await.unwrap())
    })
}

#[tokio::test]
async fn stable_instances_share_pids_and_replacement_isolates_old_sessions_and_jobs() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let directory = tempfile::tempdir().unwrap();
        let events = Arc::new(StateNotifier::new());
        let bound_bridge: SocketAddr = (Ipv4Addr::LOCALHOST, 0).into();
        let backend = BackendHandle(Arc::new(Shared {
            bound_bridge,
            timeout: Duration::from_secs(5),
            state_dir: StateDir::new(directory.path().into()),
            hosts: Arc::new(flint_hosts::HostRegistry::builtin()),
            state: Mutex::new(State::new(events.clone())),
            store: Store::open_with_notifier(directory.path().into(), events.clone()).unwrap(),
            shell: LocalShell::new(directory.path().into()),
            companions: CompanionSupervisor::default(),
            peers: PeerManager::new(bound_bridge, events.clone()).unwrap(),
            events,
            shutdown: CancellationToken::new(),
        }));
        let workflow = backend.0.store.create("reload".into(), String::new()).unwrap();
        let id = "abcdefghijklmnop";
        let (_old_heartbeat, old_task, old_session) = register(&backend, id).await;
        let (_remote, remote_task, remote_session) = register(&backend, "ABCDEFGHIJKLMNOP").await;
        assert_eq!(
            backend.registered().len(),
            2,
            "equal PIDs on distinct machines must coexist"
        );
        let (mut old_channel, old_channel_task) = channel(&backend, &old_session).await;
        let interrupted = execute(&backend, id, &workflow);
        let old_request = read_envelope(&mut old_channel).await.unwrap();
        assert!(matches!(old_request.payload, Some(Payload::HostExecuteRequest(_))));

        let (_new_heartbeat, new_task, new_session) = register(&backend, id).await;
        assert_ne!(new_session, old_session);
        let failed = interrupted.await.unwrap().unwrap();
        assert_eq!(failed.error.unwrap().code, "execution_disconnected");
        let _ = old_task.await.unwrap();
        let _ = old_channel_task.await.unwrap();
        // Exercise delayed cleanup even if cancellation won the scheduling race.
        disconnect(&backend, &old_session);
        assert_eq!(backend.registered().len(), 2);

        let (mut current, current_task) = channel(&backend, &new_session).await;
        let next = execute(&backend, id, &workflow);
        let request = read_envelope(&mut current).await.unwrap();
        assert!(matches!(request.payload, Some(Payload::HostExecuteRequest(_))));
        let response = envelope(
            request.request_id.clone(),
            Payload::HostExecuteResponse(HostExecuteResponse {
                status: ExecutionStatus::Succeeded as i32,
                ..Default::default()
            }),
        );
        current.send(response).await.unwrap();
        assert_eq!(next.await.unwrap().unwrap().status(), ExecutionStatus::Succeeded);
        disconnect(&backend, &new_session);
        disconnect(&backend, &remote_session);
        let _ = new_task.await.unwrap();
        let _ = current_task.await.unwrap();
        let _ = remote_task.await.unwrap();
    })
    .await
    .unwrap();
}

#[test]
fn only_the_exact_nonempty_token_matches() {
    assert!(token_matches("secret", "secret"));
    assert!(!token_matches("secret", "secreT"));
    assert!(!token_matches("secret", "secret2"));
    assert!(!token_matches("", ""));
}

#[tokio::test]
async fn session_state_controls_execution_ready_and_early_rejection() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let directory = tempfile::tempdir().unwrap();
        let events = Arc::new(StateNotifier::new());
        let bound_bridge: SocketAddr = (Ipv4Addr::LOCALHOST, 0).into();
        let backend = BackendHandle(Arc::new(Shared {
            bound_bridge,
            timeout: Duration::from_secs(5),
            state_dir: StateDir::new(directory.path().into()),
            hosts: Arc::new(flint_hosts::HostRegistry::builtin()),
            state: Mutex::new(State::new(events.clone())),
            store: Store::open_with_notifier(directory.path().into(), events.clone()).unwrap(),
            shell: LocalShell::new(directory.path().into()),
            companions: CompanionSupervisor::default(),
            peers: PeerManager::new(bound_bridge, events.clone()).unwrap(),
            events,
            shutdown: CancellationToken::new(),
        }));
        let workflow = backend.0.store.create("sessions".into(), String::new()).unwrap();
        let id = "sessionstate1234";

        // Register initially in Starting -> execution_ready is false and exec rejects early.
        let (_hb, hb_task, session_id) = {
            let (wire, task, response) = connect(
                &backend,
                Payload::RegisterInstance(RegisterInstance {
                    pid: 42,
                    instance_id: id.into(),
                    name: "Reaper".into(),
                    host: "reaper".into(),
                    token: flint_contracts::config::bridge_token::load_or_create().unwrap(),
                    session_state: SessionState::Starting as i32,
                    ..Default::default()
                }),
            )
            .await;
            let Payload::SessionRegistered(reg) = response else {
                panic!("registration refused: {response:?}");
            };
            (wire, task, reg.session_id)
        };
        let (mut ch, ch_task) = channel(&backend, &session_id).await;
        let app = backend.registered().into_iter().find(|a| a.instance_id == id).unwrap();
        let reg = app.registration.unwrap();
        assert!(!reg.execution_ready);
        assert_eq!(reg.session_state, SessionState::Starting as i32);
        let err = execute(&backend, id, &workflow).await.unwrap().unwrap_err();
        assert_eq!(err.code, "instance_offline");

        // Transition to Ready -> execution_ready is true.
        ch.send(envelope(
            "u1".into(),
            Payload::SessionStateUpdate(SessionStateUpdate {
                state: SessionState::Ready as i32,
                reason: None,
                runtime_version: Some("Lua 5.4".into()),
            }),
        ))
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        let reg = backend
            .registered()
            .into_iter()
            .find(|a| a.instance_id == id)
            .unwrap()
            .registration
            .unwrap();
        assert!(reg.execution_ready);
        assert_eq!(reg.session_state, SessionState::Ready as i32);
        assert_eq!(reg.runtime_version, "Lua 5.4");

        // Transition to Busy -> execution_ready stays true, exec rejects with instance_busy.
        ch.send(envelope(
            "u2".into(),
            Payload::SessionStateUpdate(SessionStateUpdate {
                state: SessionState::Busy as i32,
                reason: None,
                runtime_version: None,
            }),
        ))
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        let reg = backend
            .registered()
            .into_iter()
            .find(|a| a.instance_id == id)
            .unwrap()
            .registration
            .unwrap();
        assert!(reg.execution_ready);
        assert_eq!(reg.session_state, SessionState::Busy as i32);
        let err = execute(&backend, id, &workflow).await.unwrap().unwrap_err();
        assert_eq!(err.code, "instance_busy");

        // Transition to Lost -> execution_ready is false with reason, exec rejects with host_session_lost.
        ch.send(envelope(
            "u3".into(),
            Payload::SessionStateUpdate(SessionStateUpdate {
                state: SessionState::Lost as i32,
                reason: Some(Failure {
                    code: "reaper_lua_stopped".into(),
                    message: "lua loop exited".into(),
                }),
                runtime_version: None,
            }),
        ))
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        let reg = backend
            .registered()
            .into_iter()
            .find(|a| a.instance_id == id)
            .unwrap()
            .registration
            .unwrap();
        assert!(!reg.execution_ready);
        assert_eq!(reg.session_state, SessionState::Lost as i32);
        assert_eq!(reg.session_reason.as_ref().unwrap().code, "reaper_lua_stopped");
        let err = execute(&backend, id, &workflow).await.unwrap().unwrap_err();
        assert_eq!(err.code, "host_session_lost");
        assert!(err.message.contains("lua loop exited"));

        // Transition to Closed -> execution_ready is false, exec rejects with instance_offline.
        ch.send(envelope(
            "u4".into(),
            Payload::SessionStateUpdate(SessionStateUpdate {
                state: SessionState::Closed as i32,
                reason: None,
                runtime_version: None,
            }),
        ))
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        let reg = backend
            .registered()
            .into_iter()
            .find(|a| a.instance_id == id)
            .unwrap()
            .registration
            .unwrap();
        assert!(!reg.execution_ready);
        assert_eq!(reg.session_state, SessionState::Closed as i32);
        let err = execute(&backend, id, &workflow).await.unwrap().unwrap_err();
        assert_eq!(err.code, "instance_offline");

        disconnect(&backend, &session_id);
        let _ = hb_task.await.unwrap();
        let _ = ch_task.await.unwrap();
    })
    .await
    .unwrap();
}
