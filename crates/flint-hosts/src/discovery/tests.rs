use super::*;
use std::collections::HashMap;
use std::ffi::OsString;

struct Fixture {
    pid: u32,
    parent: Option<u32>,
    start_time: u64,
    name: OsString,
}

struct MockProcesses(HashMap<u32, Fixture>);

impl ProcessTable for MockProcesses {
    fn get(&self, pid: u32) -> Option<ProcessSummary<'_>> {
        let item = self.0.get(&pid)?;
        Some(ProcessSummary {
            pid: item.pid,
            parent: item.parent,
            start_time: item.start_time,
            name: &item.name,
        })
    }
}

fn fixture(pid: u32, parent: Option<u32>, start_time: u64, name: &str) -> Fixture {
    Fixture {
        pid,
        parent,
        start_time,
        name: OsString::from(name),
    }
}

fn discover_fixtures(fixtures: Vec<Fixture>) -> Vec<(u32, HostKind)> {
    let table = MockProcesses(fixtures.into_iter().map(|item| (item.pid, item)).collect());
    let mut found: Vec<_> = table
        .0
        .keys()
        .filter_map(|&pid| Some((pid, classify_host(&table, pid)?)))
        .collect();
    found.sort_by_key(|(pid, _)| *pid);
    found
}

#[test]
fn executable_names_map_to_expected_hosts() {
    assert_eq!(
        HostKind::from_executable(OsStr::new("Unity.exe")),
        Some(HostKind::Unity)
    );
    assert_eq!(
        HostKind::from_executable(OsStr::new("unity.exe")),
        Some(HostKind::Unity)
    );
    assert_eq!(HostKind::from_executable(OsStr::new("maya.exe")), Some(HostKind::Maya));
    assert_eq!(
        HostKind::from_executable(OsStr::new("blender.exe")),
        Some(HostKind::Blender)
    );
    assert_eq!(HostKind::from_executable(OsStr::new("3dsmax.exe")), Some(HostKind::Max));
    assert_eq!(
        HostKind::from_executable(OsStr::new("houdinifx.exe")),
        Some(HostKind::Houdini)
    );
    assert_eq!(
        HostKind::from_executable(OsStr::new("UnrealEditor.exe")),
        Some(HostKind::Unreal)
    );
    assert_eq!(
        HostKind::from_executable(OsStr::new("UnrealEditor-Win64-DebugGame.exe")),
        Some(HostKind::Unreal)
    );
    assert_eq!(
        HostKind::from_executable(OsStr::new("UE4Editor.exe")),
        Some(HostKind::Unreal)
    );
    assert_eq!(HostKind::from_executable(OsStr::new("UnrealEditor-Cmd.exe")), None);
    assert_eq!(HostKind::from_executable(OsStr::new("UnityCrashHandler64.exe")), None);
    assert_eq!(HostKind::from_executable(OsStr::new("helper.exe")), None);
}

#[test]
fn unreal_child_subprocesses_are_excluded_by_process_tree() {
    let fixtures = vec![
        fixture(100, None, 10, "EpicGamesLauncher.exe"),
        fixture(200, Some(100), 20, "UnrealEditor.exe"),
        fixture(201, Some(200), 21, "UnrealEditor.exe"),
        fixture(300, Some(100), 25, "UnrealEditor.exe"),
    ];
    assert_eq!(
        discover_fixtures(fixtures),
        vec![(200, HostKind::Unreal), (300, HostKind::Unreal)]
    );
}

#[test]
fn unity_child_subprocesses_are_excluded_by_process_tree() {
    let fixtures = vec![
        fixture(100, None, 10, "Unity Hub.exe"),
        fixture(200, Some(100), 20, "Unity.exe"),
        // Direct child Unity.exe (e.g. AssetImportWorker or any internal worker) is excluded.
        fixture(201, Some(200), 21, "Unity.exe"),
        // Grandchild Unity.exe via an intermediate helper is also excluded.
        fixture(202, Some(200), 22, "cmd.exe"),
        fixture(203, Some(202), 23, "Unity.exe"),
        // A second independent Editor under Unity Hub stays discoverable.
        fixture(300, Some(100), 25, "Unity.exe"),
    ];
    assert_eq!(
        discover_fixtures(fixtures),
        vec![(200, HostKind::Unity), (300, HostKind::Unity)]
    );
}

#[test]
fn pid_reuse_by_a_newer_unity_process_does_not_hide_an_older_editor() {
    let fixtures = vec![
        // Older Editor whose original parent PID 500 exited and was later reused by another Unity.exe.
        fixture(600, Some(500), 100, "Unity.exe"),
        fixture(500, None, 200, "Unity.exe"),
    ];
    assert_eq!(
        discover_fixtures(fixtures),
        vec![(500, HostKind::Unity), (600, HostKind::Unity)]
    );
}

#[test]
fn minimal_process_refresh_populates_name_parent_and_start_time() {
    let mut system = System::new();
    let current = std::process::id();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[Pid::from_u32(current)]),
        true,
        ProcessRefreshKind::nothing(),
    );
    let summary = system.get(current).expect("current process missing from sysinfo");
    assert!(!summary.name.is_empty());
    assert!(summary.parent.is_some());
    assert!(summary.start_time > 0);
}
