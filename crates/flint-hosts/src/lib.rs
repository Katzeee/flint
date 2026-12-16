mod host;
pub use host::HostKind;
use std::collections::HashMap;
use std::ffi::OsString;
use strum::IntoEnumIterator;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

mod attach;
mod bridge;
mod layout;
mod platform;
pub mod shell;
#[cfg(test)]
mod tests;
mod window;
pub use attach::{Unsupported, attach_outcome, attachment};
pub use bridge::Attach;
pub use bridge::{ExportTarget, export};
pub use platform::Platform;
pub use window::{CandidateInfo, WindowInfo, WindowPreview, allow_focus, candidate_info, focus_application};

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[error("process {0} is not a recognized host")]
    NotAHost(u32),
    #[error(transparent)]
    Platform(#[from] anyhow::Error),
}

pub struct HostCandidate {
    pub pid: u32,
    pub host: HostKind,
    pub executable: String,
}

struct ProcessRecord<'a> {
    pid: u32,
    parent: Option<u32>,
    start_time: u64,
    name: String,
    command: &'a [OsString],
    executable: String,
}

fn process_refresh_kind() -> ProcessRefreshKind {
    ProcessRefreshKind::nothing()
        .with_exe(UpdateKind::OnlyIfNotSet)
        .with_cmd(UpdateKind::OnlyIfNotSet)
}

/// Process discovery does not imply that a bridge is connected or injectable.
pub fn discover() -> Vec<HostCandidate> {
    let mut system = System::new();
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, process_refresh_kind());
    let records = system_records(&system);
    select_candidates(&records)
}

pub fn candidate(pid: u32) -> Option<HostCandidate> {
    let mut system = System::new();
    let target = Pid::from_u32(pid);
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[target]), true, process_refresh_kind());
    let process = system.process(target)?;
    let name = process.name().to_string_lossy().to_ascii_lowercase();
    let host = HostKind::iter().find(|host| host.matches_process(&name, process.cmd()))?;
    if host.excludes_same_host_children() {
        // Populate ancestors for single-PID lookups so child filtering matches full discovery.
        let mut next_parent = process.parent();
        let mut depth = 0;
        while let Some(parent_pid) = next_parent {
            if depth >= 16 || system.process(parent_pid).is_some() {
                break;
            }
            depth += 1;
            system.refresh_processes_specifics(ProcessesToUpdate::Some(&[parent_pid]), false, process_refresh_kind());
            next_parent = system.process(parent_pid).and_then(|parent| parent.parent());
        }
        let records = system_records(&system);
        return classify_candidate(records.get(&pid)?, &records);
    }
    Some(HostCandidate {
        pid,
        host,
        executable: process.exe().map(|p| p.display().to_string()).unwrap_or_default(),
    })
}

fn system_records(system: &System) -> HashMap<u32, ProcessRecord<'_>> {
    system
        .processes()
        .iter()
        .map(|(pid, process)| {
            let pid = pid.as_u32();
            (
                pid,
                ProcessRecord {
                    pid,
                    parent: process.parent().map(Pid::as_u32),
                    start_time: process.start_time(),
                    name: process.name().to_string_lossy().to_ascii_lowercase(),
                    command: process.cmd(),
                    executable: process.exe().map(|p| p.display().to_string()).unwrap_or_default(),
                },
            )
        })
        .collect()
}

fn select_candidates(records: &HashMap<u32, ProcessRecord<'_>>) -> Vec<HostCandidate> {
    let mut found: Vec<_> = records
        .values()
        .filter_map(|record| classify_candidate(record, records))
        .collect();
    found.sort_by_key(|p| p.pid);
    found
}

fn classify_candidate(record: &ProcessRecord<'_>, records: &HashMap<u32, ProcessRecord<'_>>) -> Option<HostCandidate> {
    let host = HostKind::iter().find(|host| host.matches_process(&record.name, record.command))?;
    if host.excludes_same_host_children() && has_same_host_ancestor(record, host, records) {
        return None;
    }
    Some(HostCandidate {
        pid: record.pid,
        host,
        executable: record.executable.clone(),
    })
}

fn has_same_host_ancestor(
    record: &ProcessRecord<'_>,
    host: HostKind,
    records: &HashMap<u32, ProcessRecord<'_>>,
) -> bool {
    let mut current = record;
    for _ in 0..16 {
        let Some(parent_pid) = current.parent else {
            return false;
        };
        if parent_pid == current.pid {
            return false;
        }
        let Some(parent) = records.get(&parent_pid) else {
            return false;
        };
        // A parent started after its child indicates OS PID reuse after the original parent exited.
        if parent.start_time > current.start_time {
            return false;
        }
        if host.matches_executable(&parent.name) {
            return true;
        }
        current = parent;
    }
    false
}
