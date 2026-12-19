//! Supervision of Backend-owned Companion Bridge subprocesses and per-instance attach serialization.

use flint_contracts::{
    config::StateDir,
    host_settings::HostSettings,
    instance::TargetProcess,
    protocol::{Failure, FailureCode},
};
use flint_hosts::{CompanionAttach, CompanionError, CompanionProcess, ControlError};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Mutex as AsyncMutex;

#[derive(Default)]
pub(super) struct CompanionSupervisor {
    companions: Mutex<HashMap<String, Arc<Mutex<CompanionProcess>>>>,
    attach_locks: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
}

impl CompanionSupervisor {
    /// Returns a per-instance lock so concurrent attaches to the same target serialize cleanly.
    pub(super) fn lock_for(&self, instance_id: &str) -> Arc<AsyncMutex<()>> {
        let mut locks = self.attach_locks.lock().unwrap();
        locks
            .entry(instance_id.to_owned())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    /// Starts a new Companion Bridge or applies settings to the existing live one for `target`.
    pub(super) async fn start_or_configure(
        &self,
        companion: CompanionAttach,
        target: &TargetProcess,
        request_id: &str,
        state: &StateDir,
        settings: HostSettings,
        timeout: Duration,
    ) -> Result<Arc<Mutex<CompanionProcess>>, Failure> {
        let existing = self.companions.lock().unwrap().get(&target.instance_id).cloned();
        if let Some(handle) = existing {
            let req_id = request_id.to_owned();
            let retry_settings = settings.clone();
            let handle_for_call = handle.clone();
            let alive_result = tokio::task::spawn_blocking(move || {
                let mut proc = handle_for_call.lock().unwrap();
                if !proc.is_alive() {
                    return None;
                }
                Some(proc.apply_settings(&req_id, retry_settings, timeout))
            })
            .await
            .map_err(|error| Failure::caused_by(FailureCode::InternalError, &error))?;

            if let Some(result) = alive_result {
                return match result {
                    Ok(()) => Ok(handle),
                    Err(ControlError::Rejected(reason)) => {
                        // Clean refusal on a healthy channel (e.g. busy executing host code): keep process alive.
                        Err(Failure::with_message(FailureCode::AttachFailed, reason))
                    }
                    Err(ControlError::Broken(error)) => {
                        // Stream is unsynchronized and the process was already terminated: evict so next attach respawns.
                        self.companions.lock().unwrap().remove(&target.instance_id);
                        Err(Failure::caused_by(FailureCode::AttachFailed, error.as_ref()))
                    }
                };
            }
            // The previous companion exited (e.g. target or bridge stopped); remove the stale entry.
            self.companions.lock().unwrap().remove(&target.instance_id);
        }

        let target_owned = target.clone();
        let req_id = request_id.to_owned();
        let state = state.clone();
        let spawned =
            tokio::task::spawn_blocking(move || companion.spawn(&target_owned, &state, settings, &req_id, timeout))
                .await
                .map_err(|error| Failure::caused_by(FailureCode::InternalError, &error))?
                .map_err(|error| match error {
                    CompanionError::EnvNotPrepared(env_err) => {
                        Failure::with_message(FailureCode::AttachFailed, env_err.to_string())
                    }
                    CompanionError::Control(ControlError::Rejected(reason)) => {
                        Failure::with_message(FailureCode::AttachFailed, reason)
                    }
                    CompanionError::Control(ControlError::Broken(err)) | CompanionError::Other(err) => {
                        Failure::caused_by(FailureCode::AttachFailed, err.as_ref())
                    }
                })?;

        let handle = Arc::new(Mutex::new(spawned));
        self.companions
            .lock()
            .unwrap()
            .insert(target.instance_id.clone(), handle.clone());
        Ok(handle)
    }

    pub(super) fn evict(&self, instance_id: &str) {
        self.companions.lock().unwrap().remove(instance_id);
    }

    pub(super) fn sweep(&self) {
        let entries: Vec<(String, Arc<Mutex<CompanionProcess>>)> = self
            .companions
            .lock()
            .unwrap()
            .iter()
            .map(|(id, proc)| (id.clone(), proc.clone()))
            .collect();
        let mut dead = Vec::new();
        for (id, proc) in entries {
            if let Ok(mut guard) = proc.try_lock() {
                if !guard.is_alive() {
                    dead.push(id);
                }
            }
        }
        if !dead.is_empty() {
            let mut map = self.companions.lock().unwrap();
            for id in dead {
                map.remove(&id);
            }
        }
        let mut locks = self.attach_locks.lock().unwrap();
        locks.retain(|_, lock| Arc::strong_count(lock) > 1);
    }

    pub(super) fn shutdown_all(&self) {
        let drained: Vec<Arc<Mutex<CompanionProcess>>> =
            self.companions.lock().unwrap().drain().map(|(_, p)| p).collect();
        for proc in drained {
            if let Ok(mut guard) = proc.lock() {
                guard.shutdown(Duration::from_secs(3));
            }
        }
    }
}
