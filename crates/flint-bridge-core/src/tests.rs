use super::*;
use crate::claim::TestScope;
use crate::execution_binding::OwnedExecutionBinding;
use crate::execution_coordinator::fake::{Fake, Mode, write};
use crate::settings::ApplyResult;
use flint_contracts::protocol::{envelope::Payload, *};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    ffi::{CStr, CString, c_char},
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};
use tokio::sync::mpsc as async_mpsc;
use tokio_util::sync::CancellationToken;

const WAIT: Duration = Duration::from_secs(10);

pub(crate) fn join_thread(thread: thread::JoinHandle<()>, name: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while !thread.is_finished() {
        if Instant::now() >= deadline {
            if thread::panicking() {
                eprintln!("{name} did not finish within {timeout:?}");
                return;
            }
            panic!("{name} did not finish within {timeout:?}");
        }
        thread::sleep(Duration::from_millis(1));
    }
    if let Err(panic) = thread.join() {
        if thread::panicking() {
            eprintln!("{name} panicked during cleanup");
        } else {
            std::panic::resume_unwind(panic);
        }
    }
}

/// A core whose host runs posted steps on the test thread and holds each run.
pub(crate) struct Core {
    pointer: *mut BridgeCore,
    pub(crate) fake: Arc<Fake>,
    scope: Option<TestScope>,
}

impl Core {
    fn new(port: u16) -> Self {
        let options = serde_json::from_str(&config(port)).unwrap();
        let fake = Fake::new();
        *fake.run.lock().unwrap() = Mode::Hold;
        let scope = TestScope::new();
        let core = BridgeCore::new_for_test(
            options,
            OwnedExecutionBinding::new(fake.execution_binding()),
            scope.name(),
        )
        .unwrap();
        Self {
            pointer: Box::into_raw(Box::new(core)),
            fake,
            scope: Some(scope),
        }
    }
    fn connected(&self) -> bool {
        unsafe { flint_bridge_connected(self.pointer) }
    }
    pub(crate) fn busy(&self) -> bool {
        unsafe { flint_bridge_busy(self.pointer) }
    }
    fn status(&self) -> Value {
        serde_json::from_str(&unsafe { take(flint_bridge_status_json(self.pointer)) }.unwrap()).unwrap()
    }
    fn wait_request(&self, timeout: Duration) -> Option<Value> {
        let deadline = Instant::now() + timeout;
        loop {
            self.fake.run_posted(Duration::from_millis(1));
            if self.fake.held().is_some() {
                if let Some(request) = self.fake.take_request() {
                    return Some(request);
                }
            }
            if Instant::now() >= deadline {
                return None;
            }
        }
    }
    fn write(&self, stdout: &str, stderr: &str) -> bool {
        self.fake.held().is_some_and(|step| write(step, stdout, stderr))
    }
    fn finish(&self) -> bool {
        let Some(step) = self.fake.take_held() else {
            return false;
        };
        flint_step_succeed(step, 0);
        true
    }
    fn apply_settings(&self, settings: Value) -> u32 {
        let settings = CString::new(settings.to_string()).unwrap();
        unsafe { flint_bridge_apply_settings(self.pointer, settings.as_ptr()) }
    }
    fn reconnect(&self) {
        assert!(unsafe { flint_bridge_reconnect(self.pointer) });
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        let pointer = self.pointer as usize;
        let fake = self.fake.clone();
        let scope = self.scope.take();
        let cleanup = thread::spawn(move || {
            let _scope = scope;
            // This worker exclusively owns destruction and the test claim cleanup.
            unsafe {
                let pointer = pointer as *mut BridgeCore;
                flint_bridge_stop(pointer);
                flint_bridge_destroy(pointer);
            }
            if let Some(step) = fake.take_held() {
                flint_step_succeed(step, 0);
            }
        });
        join_thread(cleanup, "core cleanup", WAIT);
    }
}

unsafe fn take(value: *mut c_char) -> Option<String> {
    if value.is_null() {
        return None;
    }
    let text = CStr::from_ptr(value).to_str().unwrap().to_owned();
    flint_bridge_string_free(value);
    Some(text)
}

fn config(port: u16) -> String {
    json!({"host": "custom-editor", "runtime_version": "test", "settings": settings(port, "场景")}).to_string()
}

fn settings(port: u16, name: &str) -> Value {
    json!({"address":"127.0.0.1","port":port,"name":name,"token":"configured"})
}

fn wait_until(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !condition() {
        assert!(Instant::now() < deadline, "condition timed out");
        thread::sleep(Duration::from_millis(10));
    }
}

fn accepted(request_id: String) -> Envelope {
    envelope(request_id, Payload::Ack(Ack {}))
}

pub(crate) fn execute(request_id: &str) -> Envelope {
    envelope(
        request_id.into(),
        Payload::HostExecuteRequest(HostExecuteRequest {
            code: format!("print('你好 {request_id}')"),
            filename: Some("scene.py".into()),
        }),
    )
}

/// Accepts bridges, acknowledges heartbeats, and identifies the session receiving each report.
pub(crate) struct Backend {
    port: u16,
    registered: mpsc::Receiver<(usize, RegisterInstance)>,
    requests: async_mpsc::UnboundedSender<Envelope>,
    received: mpsc::Receiver<(usize, Envelope)>,
    session: usize,
    shutdown: CancellationToken,
    thread: Option<thread::JoinHandle<()>>,
}

impl Backend {
    fn start() -> Self {
        Self::start_sessions(1)
    }

    pub(crate) fn start_sessions(sessions: usize) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (requests, mut pending) = async_mpsc::unbounded_channel::<Envelope>();
        let (registration_tx, registered) = mpsc::channel();
        let (forward, received) = mpsc::channel();
        let shutdown = CancellationToken::new();
        let cancelled = shutdown.clone();
        let thread = thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                tokio::select! {
                    biased;
                    _ = cancelled.cancelled() => {}
                    _ = async {
                        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                        for session in 0..sessions {
                            let (socket, _) = listener.accept().await.unwrap();
                            let mut heartbeat = framed(socket);
                            let register = heartbeat.next().await.unwrap().unwrap();
                            let Some(Payload::RegisterInstance(info)) = register.payload else {
                                panic!("expected instance registration");
                            };
                            registration_tx.send((session, info)).unwrap();
                            heartbeat.send(envelope(register.request_id, Payload::SessionRegistered(SessionRegistered {
                                session_id: format!("session-{session}"),
                            }))).await.unwrap();
                            tokio::spawn(async move {
                                while let Some(Ok(message)) = heartbeat.next().await {
                                    if heartbeat.send(accepted(message.request_id)).await.is_err() {
                                        break;
                                    }
                                }
                            });
                            let (socket, _) = listener.accept().await.unwrap();
                            let mut execution = framed(socket);
                            let register = execution.next().await.unwrap().unwrap();
                            let Some(Payload::RegisterExecutionChannel(channel)) = &register.payload else {
                                panic!("expected execution channel registration");
                            };
                            assert_eq!(channel.session_id, format!("session-{session}"));
                            execution.send(accepted(register.request_id)).await.unwrap();
                            loop {
                                tokio::select! {
                                    request = pending.recv() => match request {
                                        Some(request) => execution.send(request).await.unwrap(),
                                        None => break,
                                    },
                                    message = execution.next() => match message {
                                        Some(Ok(message)) => {
                                            if forward.send((session, message)).is_err() {
                                                break;
                                            }
                                        }
                                        _ => break,
                                    },
                                }
                            }
                        }
                    } => {}
                }
            });
        });
        Self {
            port,
            registered,
            requests,
            received,
            session: 0,
            shutdown,
            thread: Some(thread),
        }
    }
    pub(crate) fn send(&self, envelope: Envelope) {
        self.requests.send(envelope).unwrap();
    }
    fn registration(&mut self) -> RegisterInstance {
        let (session, registration) = self.registered.recv_timeout(WAIT).unwrap_or_else(|error| {
            self.propagate_panic();
            panic!("backend received no registration: {error}");
        });
        self.session = session;
        registration
    }
    fn receive(&mut self) -> Envelope {
        self.receive_before(Instant::now() + WAIT)
    }
    /// Reports observed on the most recently registered session, including any wrong request ID.
    fn receive_before(&mut self, deadline: Instant) -> Envelope {
        loop {
            self.propagate_panic();
            assert!(
                Instant::now() < deadline,
                "backend received nothing for session {}",
                self.session
            );
            match self.received.recv_timeout(Duration::from_millis(10)) {
                Ok((session, envelope)) if session == self.session => return envelope,
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.propagate_panic();
                    panic!("backend report channel closed");
                }
            }
        }
    }
    /// Every envelope through the next execution result, within one deadline.
    fn until_result(&mut self) -> Vec<Envelope> {
        let deadline = Instant::now() + WAIT;
        let mut received = vec![];
        loop {
            let envelope = self.receive_before(deadline);
            let done = matches!(envelope.payload, Some(Payload::HostExecuteResponse(_)));
            received.push(envelope);
            if done {
                return received;
            }
        }
    }
    fn propagate_panic(&mut self) {
        if self.thread.as_ref().is_some_and(|thread| thread.is_finished()) {
            join_thread(self.thread.take().unwrap(), "backend", WAIT);
        }
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        self.shutdown.cancel();
        if let Some(thread) = self.thread.take() {
            join_thread(thread, "backend cleanup", WAIT);
        }
    }
}

pub(crate) fn connected(backend: &mut Backend) -> Core {
    let core = Core::new(backend.port);
    wait_until(|| {
        backend.propagate_panic();
        core.connected()
    });
    core
}

#[test]
fn applying_settings_re_registers_on_the_new_endpoint_with_the_new_name() {
    let mut first = Backend::start();
    let core = connected(&mut first);
    let original = first.registration();
    assert_eq!(original.name, "场景");
    assert_eq!(original.host, "custom-editor");
    assert_eq!(original.token, "configured");

    first.send(execute("active"));
    assert_eq!(core.wait_request(WAIT).unwrap()["code"], "print('你好 active')");
    let mut second = Backend::start();
    let replacement = settings(second.port, "新场景");
    assert_eq!(core.apply_settings(replacement.clone()), ApplyResult::Busy as u32);
    assert!(core.connected());
    assert_eq!(core.status()["settings"]["name"], "场景");
    assert!(core.finish());
    let completed = first.until_result();
    assert!(completed.iter().all(|message| message.request_id == "active"));
    let Some(Payload::HostExecuteResponse(result)) = &completed.last().unwrap().payload else {
        panic!("expected the active execution result on the original connection");
    };
    assert_eq!(result.status, ExecutionStatus::Succeeded as i32);

    assert_eq!(core.apply_settings(replacement), ApplyResult::Applied as u32);
    wait_until(|| {
        second.propagate_panic();
        core.connected()
    });
    let updated = second.registration();
    assert_eq!(updated.name, "新场景");
    assert_eq!(updated.instance_id, original.instance_id);
    assert_eq!(updated.host, original.host);
    let status = core.status();
    assert_eq!(status["connection"], json!({"state": "connected"}));
    assert_eq!(status["instance_id"], original.instance_id);
    assert_eq!(status["settings"]["name"], "新场景");
}

#[test]
fn reconnect_does_not_forward_previous_executions_to_the_new_channel() {
    let mut backend = Backend::start_sessions(2);
    let core = connected(&mut backend);
    backend.registration();
    backend.send(execute("old"));
    assert_eq!(core.wait_request(WAIT).unwrap()["code"], "print('你好 old')");

    core.reconnect();
    wait_until(|| {
        backend.propagate_panic();
        core.connected()
    });
    backend.registration();
    assert!(core.busy());
    backend.send(execute("overlap"));
    let rejected = backend.receive();
    assert_eq!(rejected.request_id, "overlap");
    let Some(Payload::HostExecuteResponse(result)) = rejected.payload else {
        panic!("expected a refusal for the overlapping execution");
    };
    assert_eq!(result.status, ExecutionStatus::Failed as i32);
    assert_eq!(
        result.error.as_ref().map(|failure| failure.code.as_str()),
        Some("instance_busy")
    );
    assert!(core.busy());

    assert!(core.write("late", ""));
    assert!(core.finish());
    assert!(!core.busy());
    backend.send(execute("new"));
    assert_eq!(
        core.wait_request(WAIT).unwrap()["code"],
        "print('你好 new')",
        "the refused execution must not run after the old execution finishes"
    );
    assert!(core.finish());
    let received = backend.until_result();
    assert!(received.iter().all(|envelope| envelope.request_id == "new"));
    let Some(Payload::HostExecuteResponse(result)) = &received.last().unwrap().payload else {
        panic!("expected the new execution result");
    };
    assert_eq!(result.status, ExecutionStatus::Succeeded as i32);
}

#[test]
fn a_refused_registration_reports_the_backend_reason() {
    struct RefusingBackend {
        shutdown: CancellationToken,
        thread: Option<thread::JoinHandle<()>>,
    }
    impl Drop for RefusingBackend {
        fn drop(&mut self) {
            self.shutdown.cancel();
            if let Some(thread) = self.thread.take() {
                join_thread(thread, "refusing backend", WAIT);
            }
        }
    }
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let shutdown = CancellationToken::new();
    let cancelled = shutdown.clone();
    let backend = thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            tokio::select! {
                _ = cancelled.cancelled() => {},
                _ = async {
                    loop {
                        let (socket, _) = listener.accept().await.unwrap();
                        let mut wire = framed(socket);
                        let Some(Ok(register)) = wire.next().await else {
                            continue;
                        };
                        let refusal = Failure::with_message(FailureCode::RegistrationRejected, "检测原因");
                        let _ = wire
                            .send(envelope(register.request_id, Payload::Failure(refusal)))
                            .await;
                    }
                } => {},
            }
        });
    });
    let _backend = RefusingBackend {
        shutdown,
        thread: Some(backend),
    };
    let core = Core::new(port);
    wait_until(|| core.status()["connection"]["state"] == "retrying");
    let obstacle = &core.status()["connection"]["obstacle"];
    assert_eq!(obstacle["kind"], "registration");
    let message = obstacle["message"].as_str().unwrap();
    assert!(
        message.contains("registration_rejected") && message.contains("检测原因"),
        "{message}"
    );
    drop(core);
}

#[test]
fn target_pid_registers_under_target_identity_and_stops_when_target_exits() {
    let mut child = {
        #[cfg(windows)]
        let mut cmd = {
            let mut c = std::process::Command::new(std::env::var_os("ComSpec").expect("ComSpec"));
            c.args(["/d", "/c", "set /p FLINT_CORE_TEST_WAIT="]);
            c
        };
        #[cfg(not(windows))]
        let mut cmd = {
            let mut c = std::process::Command::new("sh");
            c.args(["-c", "read _"]);
            c
        };
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap()
    };
    let target_pid = child.id();
    let target_id = flint_contracts::instance::id_for_process(target_pid).unwrap();

    // Mismatched target.instance_id must be rejected before starting.
    let bad_options = serde_json::from_value(json!({
        "host": "companion-test",
        "runtime_version": "test",
        "settings": settings(1, "bad"),
        "target": {
            "pid": target_pid,
            "instance_id": "wrong-instance-id"
        }
    }))
    .unwrap();
    let bad_scope = TestScope::new();
    let bad_fake = Fake::new();
    assert!(matches!(
        BridgeCore::new_for_test(
            bad_options,
            OwnedExecutionBinding::new(bad_fake.execution_binding()),
            bad_scope.name(),
        ),
        Err(crate::core::CreationError::InvalidConfiguration(_))
    ));

    let mut backend = Backend::start();
    let options = serde_json::from_value(json!({
        "host": "companion-test",
        "runtime_version": "test",
        "settings": settings(backend.port, "Companion"),
        "target": {
            "pid": target_pid,
            "instance_id": target_id
        }
    }))
    .unwrap();
    let fake = Fake::new();
    *fake.run.lock().unwrap() = Mode::Hold;
    let scope = TestScope::new();
    let core = Core {
        pointer: Box::into_raw(Box::new(
            BridgeCore::new_for_test(
                options,
                OwnedExecutionBinding::new(fake.execution_binding()),
                scope.name(),
            )
            .unwrap(),
        )),
        fake,
        scope: Some(scope),
    };
    wait_until(|| {
        backend.propagate_panic();
        core.connected()
    });
    let registration = backend.registration();
    assert_eq!(registration.pid, target_pid);
    assert_eq!(registration.instance_id, target_id);
    assert!(!unsafe { flint_bridge_stopped(core.pointer) });

    let notified = Box::into_raw(Box::new(std::sync::atomic::AtomicBool::new(false)));
    unsafe extern "C" fn on_stop(ctx: usize) {
        let flag = &*(ctx as *const std::sync::atomic::AtomicBool);
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    assert!(unsafe { flint_bridge_set_stop_callback(core.pointer, notified as usize, Some(on_stop)) });

    let _ = child.kill();
    let _ = child.wait();
    wait_until(|| unsafe { (&*notified).load(std::sync::atomic::Ordering::SeqCst) });
    assert!(unsafe { flint_bridge_stopped(core.pointer) });
    drop(core);
    drop(unsafe { Box::from_raw(notified) });
}
