use super::*;

struct Fixture<'a> {
    pid: u32,
    parent: Option<u32>,
    start_time: u64,
    name: &'a str,
    args: Vec<OsString>,
}

fn fixture<'a>(pid: u32, parent: Option<u32>, start_time: u64, name: &'a str, args: &[&str]) -> Fixture<'a> {
    Fixture {
        pid,
        parent,
        start_time,
        name,
        args: args.iter().map(OsString::from).collect(),
    }
}

fn discover_fixtures(fixtures: &[Fixture<'_>]) -> Vec<(u32, HostKind)> {
    let records: HashMap<u32, ProcessRecord<'_>> = fixtures
        .iter()
        .map(|item| {
            (
                item.pid,
                ProcessRecord {
                    pid: item.pid,
                    parent: item.parent,
                    start_time: item.start_time,
                    name: item.name.to_ascii_lowercase(),
                    command: &item.args,
                    executable: item.name.to_string(),
                },
            )
        })
        .collect();
    select_candidates(&records)
        .into_iter()
        .map(|candidate| (candidate.pid, candidate.host))
        .collect()
}

fn classify_single(name: &str, args: &[&str]) -> Option<HostKind> {
    let command: Vec<OsString> = args.iter().map(OsString::from).collect();
    let lower = name.to_ascii_lowercase();
    HostKind::iter().find(|host| host.matches_process(&lower, &command))
}

#[test]
fn unity_import_workers_and_unrelated_processes_are_excluded() {
    for worker in ["AssetImportWorker0", "AssetImportWorker1"] {
        assert_eq!(
            classify_single(
                "Unity.exe",
                &[
                    "Unity.exe",
                    "-adb2",
                    "-batchMode",
                    "-noUpm",
                    "-name",
                    worker,
                    "-projectPath",
                    "F:/Project",
                ],
            ),
            None
        );
    }
    assert_eq!(classify_single("Unity.exe", &["Unity.exe", "-assetImportWorker"]), None);
    assert_eq!(
        classify_single("Unity.exe", &["Unity.exe", "-NAME", "ASSETIMPORTWORKER2"]),
        None
    );
    // Regression: the worker `-name` check must never match a non-Unity process.
    assert_eq!(
        classify_single("helper.exe", &["helper.exe", "-name", "AssetImportWorker0"]),
        None
    );
}

#[test]
fn editors_remain_discoverable_without_a_window_or_command_line() {
    for args in [
        vec![],
        vec!["Unity.exe", "-projectPath", "F:/Project"],
        vec!["Unity.exe", "-adb2", "-batchMode", "-nographics"],
        vec!["Unity.exe", "-projectPath", "F:/AssetImportWorker0"],
    ] {
        assert_eq!(classify_single("Unity.exe", &args), Some(HostKind::Unity));
    }
    assert_eq!(classify_single("maya.exe", &[]), Some(HostKind::Maya));
    assert_eq!(
        classify_single("blender.exe", &["blender.exe", "--background"]),
        Some(HostKind::Blender)
    );
    assert_eq!(classify_single("3dsmax.exe", &[]), Some(HostKind::Max));
    assert_eq!(classify_single("UnityCrashHandler64.exe", &[]), None);
}

#[test]
fn unity_child_subprocesses_are_excluded_by_process_tree() {
    let fixtures = [
        fixture(100, None, 10, "Unity Hub.exe", &[]),
        fixture(200, Some(100), 20, "Unity.exe", &["Unity.exe", "-projectPath", "F:/A"]),
        // Child Unity.exe with no worker flags at all is still excluded as a subprocess.
        fixture(201, Some(200), 21, "Unity.exe", &["Unity.exe", "-customWorker"]),
        // Grandchild via an intermediate helper is also excluded.
        fixture(202, Some(200), 22, "cmd.exe", &[]),
        fixture(203, Some(202), 23, "Unity.exe", &["Unity.exe"]),
        // A second independent Editor under Unity Hub stays discoverable.
        fixture(300, Some(100), 25, "Unity.exe", &["Unity.exe", "-projectPath", "F:/B"]),
        // An orphaned worker whose parent exited is still caught by its flags.
        fixture(
            400,
            Some(999),
            26,
            "Unity.exe",
            &["Unity.exe", "-name", "AssetImportWorker0"],
        ),
    ];
    assert_eq!(
        discover_fixtures(&fixtures),
        vec![(200, HostKind::Unity), (300, HostKind::Unity)]
    );
}

#[test]
fn pid_reuse_by_a_newer_unity_process_does_not_hide_an_older_editor() {
    let fixtures = [
        // Older Editor whose original parent PID 500 exited and was later reused by another Unity.exe.
        fixture(600, Some(500), 100, "Unity.exe", &["Unity.exe", "-projectPath", "F:/A"]),
        fixture(500, None, 200, "Unity.exe", &["Unity.exe", "-projectPath", "F:/B"]),
    ];
    assert_eq!(
        discover_fixtures(&fixtures),
        vec![(500, HostKind::Unity), (600, HostKind::Unity)]
    );
}
