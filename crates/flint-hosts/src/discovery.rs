//! Local host process discovery and process-tree filtering.
use crate::plugin::{HostPlugin, HostRegistry};
use std::ffi::OsStr;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

#[cfg(test)]
mod tests;

const MAX_ANCESTOR_DEPTH: usize = 16;

#[derive(Clone, Debug)]
pub struct HostCandidate {
    pub pid: u32,
    pub host: String,
    pub attachable: bool,
    pub executable: String,
}

struct ProcessSummary<'a> {
    pid: u32,
    parent: Option<u32>,
    start_time: u64,
    name: &'a OsStr,
}

trait ProcessTable {
    fn get(&self, pid: u32) -> Option<ProcessSummary<'_>>;
}

impl ProcessTable for System {
    fn get(&self, pid: u32) -> Option<ProcessSummary<'_>> {
        let process = self.process(Pid::from_u32(pid))?;
        Some(ProcessSummary {
            pid,
            parent: process.parent().map(Pid::as_u32),
            start_time: process.start_time(),
            name: process.name(),
        })
    }
}

/// Process discovery does not imply that a bridge is connected or injectable.
pub fn discover(registry: &HostRegistry) -> Vec<HostCandidate> {
    let mut system = System::new();
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    let mut matched: Vec<(u32, &HostPlugin)> = system
        .processes()
        .keys()
        .filter_map(|pid| {
            let pid = pid.as_u32();
            Some((pid, classify_host(registry, &system, pid)?))
        })
        .collect();
    matched.sort_by_key(|(pid, _)| *pid);
    if !matched.is_empty() {
        let pids: Vec<Pid> = matched.iter().map(|(pid, _)| Pid::from_u32(*pid)).collect();
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&pids),
            false,
            ProcessRefreshKind::nothing().with_exe(UpdateKind::OnlyIfNotSet),
        );
    }
    matched
        .into_iter()
        .map(|(pid, host)| HostCandidate {
            pid,
            host: host.id().to_owned(),
            attachable: host.capabilities().attachable,
            executable: executable_of(&system, pid),
        })
        .collect()
}

pub fn candidate(registry: &HostRegistry, pid: u32) -> Option<HostCandidate> {
    let mut system = System::new();
    let target = Pid::from_u32(pid);
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[target]), true, ProcessRefreshKind::nothing());
    let host = registry.classify_executable(system.process(target)?.name())?;
    if host.excludes_same_host_children() {
        load_ancestors(&mut system, target);
    }
    let host = classify_host(registry, &system, pid)?;
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[target]),
        false,
        ProcessRefreshKind::nothing().with_exe(UpdateKind::OnlyIfNotSet),
    );
    Some(HostCandidate {
        pid,
        host: host.id().to_owned(),
        attachable: host.capabilities().attachable,
        executable: executable_of(&system, pid),
    })
}

fn load_ancestors(system: &mut System, target: Pid) {
    let mut next_parent = system.process(target).and_then(|process| process.parent());
    for _ in 0..MAX_ANCESTOR_DEPTH {
        let Some(parent_pid) = next_parent else {
            break;
        };
        if system.process(parent_pid).is_some() {
            break;
        }
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[parent_pid]),
            false,
            ProcessRefreshKind::nothing(),
        );
        next_parent = system.process(parent_pid).and_then(|parent| parent.parent());
    }
}

fn classify_host<'a>(registry: &'a HostRegistry, table: &impl ProcessTable, pid: u32) -> Option<&'a HostPlugin> {
    let summary = table.get(pid)?;
    let host = registry.classify_executable(summary.name)?;
    if host.excludes_same_host_children() && has_same_host_ancestor(registry, table, summary, host.id()) {
        return None;
    }
    Some(host)
}

fn has_same_host_ancestor<'a>(
    registry: &HostRegistry,
    table: &'a impl ProcessTable,
    mut current: ProcessSummary<'a>,
    host_id: &str,
) -> bool {
    for _ in 0..MAX_ANCESTOR_DEPTH {
        let Some(parent_pid) = current.parent else {
            return false;
        };
        if parent_pid == current.pid {
            return false;
        }
        let Some(parent) = table.get(parent_pid) else {
            return false;
        };
        // A parent started after its child indicates OS PID reuse after the original parent exited.
        if parent.start_time > current.start_time {
            return false;
        }
        if registry
            .classify_executable(parent.name)
            .is_some_and(|p| p.id() == host_id)
        {
            return true;
        }
        current = parent;
    }
    false
}

/// Returns the full executable path for a running process, if readable.
pub fn process_executable(pid: u32) -> Option<String> {
    let mut system = System::new();
    let target = Pid::from_u32(pid);
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[target]),
        false,
        ProcessRefreshKind::nothing().with_exe(UpdateKind::OnlyIfNotSet),
    );
    let path = executable_of(&system, pid);
    (!path.is_empty()).then_some(path)
}

fn executable_of(system: &System, pid: u32) -> String {
    system
        .process(Pid::from_u32(pid))
        .and_then(|process| process.exe())
        .map(|path| path.display().to_string())
        .unwrap_or_default()
}
