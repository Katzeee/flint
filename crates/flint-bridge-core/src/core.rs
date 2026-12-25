use crate::{
    claim::{self, ClaimOutcome, ClaimOwner},
    connection,
    execution_binding::OwnedExecutionBinding,
    execution_coordinator::ExecutionCoordinator,
    settings::{ApplyResult, BridgeOptions, HostSettings, SettingsSnapshot},
    state::{BridgeState, ReportedSessionState},
};
use anyhow::Context;
use flint_contracts::{instance::TargetProcess, lock::FileLock};
use std::{
    io,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};
use tokio::sync::{Notify, watch};
use tokio_util::sync::CancellationToken;

pub(crate) type StopCallback = (usize, unsafe extern "C" fn(usize));

/// Why no Bridge core was created; each variant is one creation category of the C ABI.
#[derive(Debug, thiserror::Error)]
pub(crate) enum CreationError {
    #[error("invalid Bridge configuration")]
    InvalidConfiguration(#[source] anyhow::Error),
    #[error("another Bridge already owns this process{}", claimed_by(.0))]
    Claimed(Option<ClaimOwner>),
    #[error(transparent)]
    System(anyhow::Error),
}

fn claimed_by(owner: &Option<ClaimOwner>) -> String {
    owner.as_ref().map(|owner| format!(": {owner}")).unwrap_or_default()
}

pub struct BridgeCore {
    bridge_state: Arc<Mutex<BridgeState>>,
    execution_coordinator: Arc<ExecutionCoordinator>,
    dispatcher: Mutex<Option<thread::JoinHandle<()>>>,
    shutdown: CancellationToken,
    reconnect_notify: Arc<Notify>,
    settings_tx: watch::Sender<Arc<SettingsSnapshot>>,
    on_stop: Arc<Mutex<Option<StopCallback>>>,
    target_watcher: Mutex<Option<TargetWatcher>>,
    thread: Mutex<Option<thread::JoinHandle<()>>>,
    claim: Arc<Mutex<Option<FileLock>>>,
}

impl BridgeCore {
    pub(crate) fn new(options: BridgeOptions, execution_binding: OwnedExecutionBinding) -> Result<Self, CreationError> {
        Self::start(options, execution_binding, claim::acquire)
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(
        options: BridgeOptions,
        execution_binding: OwnedExecutionBinding,
        scope: &str,
    ) -> Result<Self, CreationError> {
        Self::start(options, execution_binding, |_, owner| {
            claim::acquire_for_test(scope, owner)
        })
    }

    fn start(
        options: BridgeOptions,
        execution_binding: OwnedExecutionBinding,
        acquire: impl FnOnce(u32, &ClaimOwner) -> io::Result<ClaimOutcome>,
    ) -> Result<Self, CreationError> {
        let (identity, settings) = options.into_parts().map_err(CreationError::InvalidConfiguration)?;
        let (instance_id, target_watch) = match &identity.target {
            Some(target) => {
                let resolved = TargetProcess::resolve(target.pid).map_err(CreationError::System)?;
                if resolved.instance_id != target.instance_id {
                    return Err(CreationError::InvalidConfiguration(anyhow::anyhow!(
                        "target process {} does not match expected instance_id",
                        target.pid
                    )));
                }
                let watch = if target.pid != std::process::id() {
                    Some(TargetWatchHandle::open(target).map_err(CreationError::System)?)
                } else {
                    None
                };
                (resolved.instance_id, watch)
            }
            None => (
                flint_contracts::instance::id_for_process(std::process::id()).map_err(CreationError::System)?,
                None,
            ),
        };
        let owner = ClaimOwner {
            host: identity.host.clone(),
            runtime_version: identity.runtime_version.clone(),
            bridge_version: env!("CARGO_PKG_VERSION").into(),
            bridge_pid: std::process::id(),
        };
        // Acquire before starting the thread so a second Bridge cannot register.
        let claim = match acquire(identity.pid, &owner)
            .context("cannot claim the process")
            .map_err(CreationError::System)?
        {
            ClaimOutcome::Acquired(claim) => claim,
            ClaimOutcome::Occupied(owner) => return Err(CreationError::Claimed(owner)),
        };
        let settings = Arc::new(SettingsSnapshot { revision: 0, settings });
        let state = Arc::new(Mutex::new(BridgeState::new(
            instance_id.clone(),
            identity.runtime_version.clone(),
            identity.initial_session_state,
            settings.clone(),
        )));
        let (settings_tx, settings_rx) = watch::channel(settings);
        let (execution_coordinator, schedule, dispatcher) =
            ExecutionCoordinator::start(execution_binding, state.clone())
                .context("cannot start the execution dispatcher")
                .map_err(CreationError::System)?;
        let shutdown = CancellationToken::new();
        let reconnect_notify = Arc::new(Notify::new());
        let on_stop: Arc<Mutex<Option<StopCallback>>> = Arc::new(Mutex::new(None));
        let claim = Arc::new(Mutex::new(Some(claim)));
        let thread_state = state.clone();
        let thread_coordinator = execution_coordinator.clone();
        let thread_shutdown = shutdown.clone();
        let thread_reconnect_notify = reconnect_notify.clone();
        let thread_on_stop = on_stop.clone();
        let thread_claim = claim.clone();
        let thread = thread::Builder::new().name("flint-bridge-core".into()).spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("Tokio runtime");
            let flush_state = thread_state.clone();
            runtime.block_on(async {
                tokio::select! {
                    _ = async {
                        let mut timer = tokio::time::interval(Duration::from_millis(20));
                        loop {
                            timer.tick().await;
                            flush_state.lock().unwrap().flush_output();
                        }
                    } => {},
                    _ = connection::run(
                        instance_id,
                        identity,
                        settings_rx,
                        thread_state,
                        thread_coordinator,
                        schedule,
                        thread_shutdown,
                        thread_reconnect_notify,
                        thread_on_stop,
                        thread_claim,
                    ) => {},
                }
            });
        });
        let thread = match thread {
            Ok(thread) => thread,
            Err(error) => {
                execution_coordinator.revoke();
                let _ = dispatcher.join();
                return Err(CreationError::System(
                    anyhow::Error::new(error).context("cannot start the Bridge thread"),
                ));
            }
        };
        let target_watcher = match target_watch
            .map(|handle| {
                handle.spawn(
                    state.clone(),
                    execution_coordinator.clone(),
                    shutdown.clone(),
                    on_stop.clone(),
                )
            })
            .transpose()
        {
            Ok(watcher) => watcher,
            Err(error) => {
                state.lock().unwrap().stop();
                shutdown.cancel();
                let _ = thread.join();
                execution_coordinator.revoke();
                let _ = dispatcher.join();
                return Err(CreationError::System(error));
            }
        };
        Ok(Self {
            bridge_state: state,
            execution_coordinator,
            dispatcher: Mutex::new(Some(dispatcher)),
            shutdown,
            reconnect_notify,
            settings_tx,
            on_stop,
            target_watcher: Mutex::new(target_watcher),
            thread: Mutex::new(Some(thread)),
            claim,
        })
    }

    pub(crate) fn apply_settings(&self, settings: HostSettings) -> ApplyResult {
        self.bridge_state
            .lock()
            .unwrap()
            .apply_settings(settings, &self.settings_tx)
    }

    pub(crate) fn reconnect(&self) -> bool {
        if !self.bridge_state.lock().unwrap().reconnect() {
            return false;
        }
        self.reconnect_notify.notify_one();
        true
    }

    pub(crate) fn connected(&self) -> bool {
        self.bridge_state.lock().unwrap().connected()
    }

    pub(crate) fn busy(&self) -> bool {
        self.bridge_state.lock().unwrap().busy()
    }

    pub(crate) fn stopped(&self) -> bool {
        self.bridge_state.lock().unwrap().stopped()
    }

    pub(crate) fn set_stop_callback(&self, context: usize, callback: Option<unsafe extern "C" fn(usize)>) -> bool {
        let state = self.bridge_state.lock().unwrap();
        if state.stopped() && callback.is_some() {
            return false;
        }
        *self.on_stop.lock().unwrap() = callback.map(|cb| (context, cb));
        true
    }

    pub(crate) fn instance_id(&self) -> String {
        self.bridge_state.lock().unwrap().instance_id().to_owned()
    }

    pub(crate) fn status_json(&self) -> String {
        serde_json::to_string(&self.bridge_state.lock().unwrap().status()).unwrap()
    }

    pub(crate) fn report_session_state(&self, reported: ReportedSessionState) -> bool {
        let effect = self.bridge_state.lock().unwrap().report_session_state(reported);
        let Some(effect) = effect else {
            return false;
        };
        self.execution_coordinator.apply_transition(effect);
        true
    }

    pub(crate) fn abandon(&self, reason: Option<String>) -> bool {
        let effect = self.bridge_state.lock().unwrap().abandon(reason);
        let Some(effect) = effect else {
            return false;
        };
        self.execution_coordinator.apply_transition(effect);
        true
    }

    /// Ends the connection and cancels code that has not started. Returns whether
    /// host code is no longer active, so destruction cannot outrun it.
    pub(crate) fn stop(&self) -> bool {
        {
            self.bridge_state.lock().unwrap().stop();
            self.on_stop.lock().unwrap().take();
        }
        self.shutdown.cancel();
        if let Some(watcher) = self.target_watcher.lock().unwrap().take() {
            watcher.stop();
        }
        if let Some(thread) = self.thread.lock().unwrap().take() {
            if thread.thread().id() != thread::current().id() {
                let _ = thread.join();
            }
        }
        self.execution_coordinator.cancel_unstarted();
        !self.busy()
    }
}

impl Drop for BridgeCore {
    fn drop(&mut self) {
        self.stop();
        self.execution_coordinator.revoke();
        if let Some(dispatcher) = self.dispatcher.lock().unwrap().take() {
            if dispatcher.thread().id() != thread::current().id() {
                let _ = dispatcher.join();
            }
        }
        self.execution_coordinator.forget_steps();
        self.claim.lock().unwrap().take();
    }
}

#[cfg(windows)]
mod target_watch {
    use super::*;
    use std::ptr::null;
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0},
        System::Threading::{
            CreateEventW, INFINITE, OpenProcess, PROCESS_SYNCHRONIZE, SetEvent, WaitForMultipleObjects,
        },
    };

    struct OwnedHandle(HANDLE);
    unsafe impl Send for OwnedHandle {}
    unsafe impl Sync for OwnedHandle {}
    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    pub(super) struct TargetWatchHandle {
        process: OwnedHandle,
        cancel_event: Arc<OwnedHandle>,
    }

    pub(super) struct TargetWatcher {
        cancel_event: Arc<OwnedHandle>,
        thread: Option<thread::JoinHandle<()>>,
    }

    impl TargetWatchHandle {
        pub(super) fn open(target: &TargetProcess) -> anyhow::Result<Self> {
            let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, target.pid) };
            if handle.is_null() {
                return Err(io::Error::last_os_error())
                    .with_context(|| format!("cannot watch target process {}", target.pid));
            }
            let process = OwnedHandle(handle);
            // Re-verify identity while holding the kernel handle so PID reuse cannot slip between checks.
            let current = TargetProcess::resolve(target.pid)?;
            anyhow::ensure!(
                current.instance_id == target.instance_id,
                "target process {} exited or changed before watch started",
                target.pid
            );
            let cancel_event = unsafe { CreateEventW(null(), 1, 0, null()) };
            if cancel_event.is_null() {
                return Err(io::Error::last_os_error()).context("cannot create target watcher event");
            }
            Ok(Self {
                process,
                cancel_event: Arc::new(OwnedHandle(cancel_event)),
            })
        }

        pub(super) fn spawn(
            self,
            state: Arc<Mutex<BridgeState>>,
            coordinator: Arc<ExecutionCoordinator>,
            shutdown: CancellationToken,
            on_stop: Arc<Mutex<Option<StopCallback>>>,
        ) -> anyhow::Result<TargetWatcher> {
            let cancel_event = self.cancel_event.clone();
            let thread = thread::Builder::new()
                .name("flint-bridge-target-watch".into())
                .spawn(move || {
                    let handles = [self.process.0, self.cancel_event.0];
                    let result = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
                    if result == WAIT_OBJECT_0 {
                        if let Some(effect) = state.lock().unwrap().abandon(Some("target process exited".into())) {
                            coordinator.apply_transition(effect);
                        }
                        let callback = {
                            state.lock().unwrap().stop();
                            on_stop.lock().unwrap().take()
                        };
                        shutdown.cancel();
                        if let Some((context, cb)) = callback {
                            unsafe { cb(context) };
                        }
                    }
                    drop(self);
                })
                .context("cannot start target process watcher")?;
            Ok(TargetWatcher {
                cancel_event,
                thread: Some(thread),
            })
        }
    }

    impl TargetWatcher {
        pub(super) fn stop(mut self) {
            unsafe { SetEvent(self.cancel_event.0) };
            if let Some(thread) = self.thread.take() {
                if thread.thread().id() != thread::current().id() {
                    let _ = thread.join();
                }
            }
        }
    }
}

#[cfg(not(windows))]
mod target_watch {
    use super::*;

    pub(super) struct TargetWatchHandle {
        target: TargetProcess,
    }

    pub(super) struct TargetWatcher {
        thread: Option<thread::JoinHandle<()>>,
    }

    impl TargetWatchHandle {
        pub(super) fn open(target: &TargetProcess) -> anyhow::Result<Self> {
            let current = TargetProcess::resolve(target.pid)?;
            anyhow::ensure!(
                current.instance_id == target.instance_id,
                "target process {} exited or changed before watch started",
                target.pid
            );
            Ok(Self { target: target.clone() })
        }

        pub(super) fn spawn(
            self,
            state: Arc<Mutex<BridgeState>>,
            coordinator: Arc<ExecutionCoordinator>,
            shutdown: CancellationToken,
            on_stop: Arc<Mutex<Option<StopCallback>>>,
        ) -> anyhow::Result<TargetWatcher> {
            let thread = thread::Builder::new()
                .name("flint-bridge-target-watch".into())
                .spawn(move || {
                    while !shutdown.is_cancelled() {
                        if TargetProcess::resolve(self.target.pid).ok().as_ref() != Some(&self.target) {
                            if let Some(effect) = state.lock().unwrap().abandon(Some("target process exited".into())) {
                                coordinator.apply_transition(effect);
                            }
                            let callback = {
                                state.lock().unwrap().stop();
                                on_stop.lock().unwrap().take()
                            };
                            shutdown.cancel();
                            if let Some((context, cb)) = callback {
                                unsafe { cb(context) };
                            }
                            break;
                        }
                        thread::sleep(Duration::from_millis(150));
                    }
                })
                .context("cannot start target process watcher")?;
            Ok(TargetWatcher { thread: Some(thread) })
        }
    }

    impl TargetWatcher {
        pub(super) fn stop(mut self) {
            if let Some(thread) = self.thread.take() {
                if thread.thread().id() != thread::current().id() {
                    let _ = thread.join();
                }
            }
        }
    }
}

use target_watch::{TargetWatchHandle, TargetWatcher};
