use crate::support::*;
use anyhow::{Context, Result};
use serde_json::Value;
use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

fn call_reaper(app: &App, py: &Path, name: &str, args: &[&str], expected: i32, timeout: Duration) -> Result<Value> {
    let mut cmd = app.command(name);
    cmd.args(args).env("FLINT_PYTHON", py);
    let output = run(&mut cmd, timeout, None)?;
    anyhow::ensure!(
        output.status.code() == Some(expected),
        "{name} {args:?}: expected exit {expected}, got {}\nstdout: {}\nstderr: {}",
        output.status,
        output.stdout,
        output.stderr
    );
    serde_json::from_str(&output.stdout).with_context(|| format!("invalid JSON: {}", output.stdout))
}

fn spawn_reaper(reaper_exe: &Path, project_path: &Path) -> Result<OwnedProcess> {
    let mut cmd = Command::new(reaper_exe);
    cmd.args(["-newinst", "-nosplash"])
        .arg(project_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(OwnedProcess(cmd.spawn()?))
}

#[cfg(windows)]
#[test]
#[ignore = "real host: set FLINT_REAPER_EXE to reaper.exe"]
fn attaches_two_reaper_instances_executes_isolated_lua_and_cleans_up() -> Result<()> {
    let reaper_exe = super::host_executable("FLINT_REAPER_EXE")?;
    let app = App::evidence("attach-reaper-multi");
    let py = base_python()?;

    let proj_a = app.directory.join("ProjectA.RPP");
    let proj_b = app.directory.join("ProjectB.RPP");
    let empty_rpp = "<REAPER_PROJECT 0.1 \"7.86\"\n>\n";
    fs::write(&proj_a, empty_rpp)?;
    fs::write(&proj_b, empty_rpp)?;

    let mut proc_a = spawn_reaper(&reaper_exe, &proj_a)?;
    let mut proc_b = spawn_reaper(&reaper_exe, &proj_b)?;
    let pid_a = proc_a.0.id();
    let pid_b = proc_b.0.id();

    call_reaper(&app, &py, "start", &[], 0, Duration::from_secs(30))?;

    // Wait until both REAPER instances are discovered and have created their main windows.
    wait_until(Duration::from_secs(30), || {
        anyhow::ensure!(proc_a.0.try_wait()?.is_none(), "REAPER A exited early");
        anyhow::ensure!(proc_b.0.try_wait()?.is_none(), "REAPER B exited early");
        let apps = call_reaper(&app, &py, "apps", &["--host", "reaper"], 0, Duration::from_secs(15))?;
        let list = apps["apps"].as_array().cloned().unwrap_or_default();
        let has_a = list
            .iter()
            .any(|e| e["pid"].as_u64() == Some(u64::from(pid_a)) && e["candidate"]["attachable"] == true);
        let has_b = list
            .iter()
            .any(|e| e["pid"].as_u64() == Some(u64::from(pid_b)) && e["candidate"]["attachable"] == true);
        if !has_a || !has_b {
            return Ok(false);
        }
        let info_a = call_reaper(
            &app,
            &py,
            "apps",
            &["info", "--pid", &pid_a.to_string()],
            0,
            Duration::from_secs(15),
        )?;
        let info_b = call_reaper(
            &app,
            &py,
            "apps",
            &["info", "--pid", &pid_b.to_string()],
            0,
            Duration::from_secs(15),
        )?;
        Ok(info_a["window"].is_object() && info_b["window"].is_object())
    })?;
    // Allow REAPER to finish loading the empty RPP tabs.
    std::thread::sleep(Duration::from_secs(1));

    // Attach to both PIDs directly without `host prepare`, `--host-kind`, or manual ReaScript invocation.
    let attached_a = call_reaper(
        &app,
        &py,
        "attach",
        &["--pid", &pid_a.to_string(), "--name", "Reaper A"],
        0,
        Duration::from_secs(30),
    )?;
    let attached_b = call_reaper(
        &app,
        &py,
        "attach",
        &["--pid", &pid_b.to_string(), "--name", "Reaper B"],
        0,
        Duration::from_secs(30),
    )?;
    assert_eq!(attached_a["host"], "reaper");
    assert_eq!(attached_a["host_display_name"], "REAPER");
    assert_eq!(attached_b["host"], "reaper");
    let rt_a = attached_a["registration"]["runtime_version"]
        .as_str()
        .unwrap_or_default();
    let rt_b = attached_b["registration"]["runtime_version"]
        .as_str()
        .unwrap_or_default();
    assert!(
        rt_a.contains("Lua 5.4") && rt_a.contains("REAPER"),
        "unexpected runtime_version A: {rt_a}"
    );
    assert!(
        rt_b.contains("Lua 5.4") && rt_b.contains("REAPER"),
        "unexpected runtime_version B: {rt_b}"
    );
    let id_a = attached_a["instance_id"].as_str().unwrap().to_owned();
    let id_b = attached_b["instance_id"].as_str().unwrap().to_owned();
    assert_ne!(id_a, id_b);

    let wf = app.workflow("ReaperVerify")?;

    // 1. Read project name & track count on both A and B (also checks `print` + `reaper.ShowConsoleMsg`).
    let inspect_lua = r#"
local _, proj_path = reaper.EnumProjects(-1)
local name = reaper.GetProjectName(0)
local tracks = reaper.CountTracks(0)
print("PROJECT", name, tracks)
reaper.ShowConsoleMsg("PATH=" .. tostring(proj_path) .. "\n")
"#;
    let exec_a0 = app.execute(&id_a, &wf, inspect_lua, 0)?;
    let det_a0 = app.details(&wf, &exec_a0, 0)?;
    let out_a0 = det_a0["stdout"].as_str().unwrap_or_default();
    assert!(out_a0.contains("ProjectA.RPP") && out_a0.contains("\t0\n"), "{out_a0}");

    let exec_b0 = app.execute(&id_b, &wf, inspect_lua, 0)?;
    let det_b0 = app.details(&wf, &exec_b0, 0)?;
    let out_b0 = det_b0["stdout"].as_str().unwrap_or_default();
    assert!(out_b0.contains("ProjectB.RPP") && out_b0.contains("\t0\n"), "{out_b0}");

    // 2. Create a temp track on B in an explicit Undo block, read back GUID, confirm A is untouched, then undo on B.
    let create_track_lua = r#"
flint_counter = 41
local before = reaper.CountTracks(0)
reaper.Undo_BeginBlock()
reaper.InsertTrackInProject(0, before, 0)
local tr = reaper.GetTrack(0, before)
local guid = reaper.GetTrackGUID(tr)
reaper.Undo_EndBlock("FlintTempTrack", -1)
local after = reaper.CountTracks(0)
print("CREATED", before, after, guid)
"#;
    let exec_b_create = app.execute(&id_b, &wf, create_track_lua, 0)?;
    let det_b_create = app.details(&wf, &exec_b_create, 0)?;
    let out_b_create = det_b_create["stdout"].as_str().unwrap_or_default();
    assert!(
        out_b_create.contains("CREATED\t0\t1\t{"),
        "expected track 0->1 with GUID on B: {out_b_create}"
    );

    // Confirm instance A is completely untouched and isolated.
    let exec_a_check = app.execute(&id_a, &wf, "print(reaper.CountTracks(0), tostring(flint_counter))", 0)?;
    let det_a_check = app.details(&wf, &exec_a_check, 0)?;
    assert_eq!(det_a_check["stdout"].as_str().unwrap_or_default().trim(), "0\tnil");

    // Undo on B and verify track count returns 1 -> 0.
    let undo_lua = r#"
local label = reaper.Undo_CanUndo2(0)
assert(label == "FlintTempTrack", "unexpected undo label: " .. tostring(label))
local ok = reaper.Undo_DoUndo2(0)
print("UNDONE", ok, reaper.CountTracks(0))
"#;
    let exec_b_undo = app.execute(&id_b, &wf, undo_lua, 0)?;
    let det_b_undo = app.details(&wf, &exec_b_undo, 0)?;
    let out_b_undo = det_b_undo["stdout"].as_str().unwrap_or_default();
    assert!(
        out_b_undo.contains("UNDONE\t1\t0"),
        "expected undo 1->0 on B: {out_b_undo}"
    );

    // 3. Verify Lua syntax error, runtime error with Lua stack traceback, and continued execution preserving state.
    let exec_syntax = app.execute(&id_b, &wf, "local x = {", 1)?;
    let det_syntax = app.details(&wf, &exec_syntax, 1)?;
    assert_eq!(det_syntax["status"], "failed", "{det_syntax}");
    assert_eq!(det_syntax["error"]["code"], "lua_syntax", "{det_syntax}");

    let exec_runtime = app.execute(
        &id_b,
        &wf,
        "print('before-err')\nlocal function inner() error('boom_lua') end\ninner()",
        1,
    )?;
    let det_runtime = app.details(&wf, &exec_runtime, 1)?;
    assert_eq!(det_runtime["status"], "failed", "{det_runtime}");
    assert_eq!(det_runtime["error"]["code"], "lua_runtime", "{det_runtime}");
    assert!(
        det_runtime["stdout"]
            .as_str()
            .unwrap_or_default()
            .contains("before-err"),
        "stdout before runtime error lost: {det_runtime}"
    );
    let trace = det_runtime["traceback"].as_str().unwrap_or_default();
    assert!(
        trace.contains("boom_lua") && trace.contains("stack traceback:"),
        "expected Lua stack traceback: {trace}"
    );
    assert!(
        !trace.contains("Traceback (most recent call last)"),
        "Python traceback leaked: {trace}"
    );

    // 4. Re-attach in place with new name and verify consecutive execution preserves Lua state.
    let renamed_b = call_reaper(
        &app,
        &py,
        "attach",
        &["--pid", &pid_b.to_string(), "--name", "Reaper B Renamed"],
        0,
        Duration::from_secs(30),
    )?;
    assert_eq!(renamed_b["instance_id"], id_b);
    assert_eq!(renamed_b["registration"]["name"], "Reaper B Renamed");

    let exec_after_err = app.execute(&id_b, &wf, "print(flint_counter + 1, reaper.CountTracks(0))", 0)?;
    let det_after_err = app.details(&wf, &exec_after_err, 0)?;
    assert_eq!(det_after_err["stdout"].as_str().unwrap_or_default().trim(), "42\t0");

    // 4b. Long script (> 6s) stays connected without triggering heartbeat timeout.
    let long_lua = r#"
local start = reaper.time_precise()
while (reaper.time_precise() - start) < 7.0 do end
print("LONG_OK", math.floor(reaper.time_precise() - start))
"#;
    let exec_long = app.execute(&id_b, &wf, long_lua, 0)?;
    let det_long = app.details(&wf, &exec_long, 0)?;
    assert_eq!(det_long["status"], "succeeded", "{det_long}");
    assert!(
        det_long["stdout"].as_str().unwrap_or_default().contains("LONG_OK"),
        "{det_long}"
    );

    // 4c. High-frequency concurrent heartbeat replacement stays connected, and stopped.flag triggers Lost + attach recovery.
    let session_prefix = format!("flint-reaper-{pid_b}-");
    let mut temp_candidates = Vec::new();
    if let Some(tmpdir) = std::env::var_os("TMPDIR") {
        temp_candidates.push(std::path::PathBuf::from(tmpdir));
    }
    temp_candidates.push(std::env::temp_dir());
    let session_dir = temp_candidates
        .into_iter()
        .filter_map(|dir| fs::read_dir(dir).ok())
        .flatten()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| {
            p.is_dir()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(&session_prefix))
        })
        .context("could not locate active REAPER session directory")?;

    let stop_hammer = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let hammer_flag = stop_hammer.clone();
    let hammer_dir = session_dir.clone();
    let hammer = std::thread::spawn(move || {
        let mut i = 0u64;
        while !hammer_flag.load(std::sync::atomic::Ordering::Relaxed) {
            let tmp = hammer_dir.join("heartbeat.stress.tmp");
            let dst = hammer_dir.join("heartbeat.txt");
            if fs::write(&tmp, format!("{i}.000\n")).is_ok() {
                let _ = fs::rename(&tmp, &dst);
            }
            i += 1;
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    std::thread::sleep(Duration::from_secs(2));
    stop_hammer.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = hammer.join();

    let exec_after_stress = app.execute(&id_b, &wf, "print('STRESS_OK')", 0)?;
    let det_after_stress = app.details(&wf, &exec_after_stress, 0)?;
    assert_eq!(
        det_after_stress["stdout"].as_str().unwrap_or_default().trim(),
        "STRESS_OK"
    );

    // Trigger stop.flag so bootstrap.lua writes stopped.flag and exits its defer loop.
    fs::write(session_dir.join("stop.flag"), b"stop\n")?;
    wait_until(Duration::from_secs(10), || {
        let apps = call_reaper(&app, &py, "apps", &["--host", "reaper"], 0, Duration::from_secs(15))?;
        let Some(entry) = apps["apps"]
            .as_array()
            .and_then(|arr| arr.iter().find(|e| e["instance_id"] == id_b))
        else {
            return Ok(false);
        };
        Ok(entry["registration"]["session_state"] == "lost" && entry["registration"]["execution_ready"] == false)
    })?;

    let exec_while_lost = app.call(
        "exec",
        &["--instance-id", &id_b, "--workflow-id", &wf, "--code", "print('no')"],
        1,
    )?;
    assert_eq!(
        exec_while_lost["error"]["code"], "host_session_lost",
        "{exec_while_lost}"
    );

    // `flint attach` recovers the Lost REAPER session via restart_session.
    let recovered_b = call_reaper(
        &app,
        &py,
        "attach",
        &["--pid", &pid_b.to_string()],
        0,
        Duration::from_secs(30),
    )?;
    assert_eq!(recovered_b["registration"]["execution_ready"], true);
    assert_eq!(recovered_b["registration"]["session_state"], "ready");
    let exec_recovered = app.execute(&id_b, &wf, "print('RECOVERED_OK', reaper.CountTracks(0))", 0)?;
    let det_recovered = app.details(&wf, &exec_recovered, 0)?;
    assert_eq!(
        det_recovered["stdout"].as_str().unwrap_or_default().trim(),
        "RECOVERED_OK\t0"
    );

    // 4d. `flint detach` disconnects without killing REAPER B, then `flint attach` reattaches cleanly.
    let detached_b = call_reaper(
        &app,
        &py,
        "detach",
        &["--instance-id", &id_b],
        0,
        Duration::from_secs(15),
    )?;
    assert_eq!(detached_b["detached"], true);
    assert!(proc_b.0.try_wait()?.is_none(), "detach must leave REAPER B running");
    let reattached_after_detach = call_reaper(
        &app,
        &py,
        "attach",
        &["--pid", &pid_b.to_string(), "--name", "Reaper B After Detach"],
        0,
        Duration::from_secs(30),
    )?;
    assert_eq!(reattached_after_detach["registration"]["execution_ready"], true);

    // 5. Exiting REAPER A disconnects A automatically while B stays connected and usable.
    let _ = proc_a.0.kill();
    let _ = proc_a.0.wait();
    wait_until(Duration::from_secs(15), || {
        let connected = app.connected("reaper")?;
        Ok(connected.len() == 1 && connected[0]["instance_id"] == id_b)
    })?;

    // 6. Stopping Flint cleans up Companion without killing REAPER B, and reconnecting to B works cleanly.
    call_reaper(&app, &py, "stop", &[], 0, Duration::from_secs(30))?;
    assert!(proc_b.0.try_wait()?.is_none(), "flint stop must leave REAPER B running");

    let reattached_b = call_reaper(
        &app,
        &py,
        "attach",
        &["--pid", &pid_b.to_string(), "--name", "Reaper B Reconnected"],
        0,
        Duration::from_secs(30),
    )?;
    assert_eq!(reattached_b["instance_id"], id_b);
    let exec_reconn = app.execute(&id_b, &wf, "print('reconnected', reaper.CountTracks(0))", 0)?;
    let det_reconn = app.details(&wf, &exec_reconn, 0)?;
    assert_eq!(
        det_reconn["stdout"].as_str().unwrap_or_default().trim(),
        "reconnected\t0"
    );

    call_reaper(&app, &py, "stop", &[], 0, Duration::from_secs(30))?;
    Ok(())
}
